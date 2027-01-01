//! Some rows of a picture at a time, for one that is too big for the memory (P6-F20b,
//! `big::jp2`).
//!
//! OpenJPEG reads all packets once, as ever. The lists of code blocks stay, and the
//! blocks' bytes are read from the file: of a tile every few rows are decoded from
//! what they are made of (`Work::part`), be it one tile for all of the picture.

use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};

use super::boxes::Said;
use super::codestream::{Reader, Tile};
use super::look::{self, Look};
use super::tile::{decode_blocks, raise, Work, REACH};
use super::{blank, lists, needs, no_memory, paint, trouble, wave, Canvas, Lists, NoRows, HOW, LOOK_LESS};
use crate::error::Error;
use crate::mapped::Mapped;
use crate::messages;
use crate::{BAND, RAM_SHARE};

/// Rows that are decoded together, at most and at least.
const MOST: usize = 1024;
/// Rows whose transparency is looked at together.
const LOOK_ROWS: i64 = 4096;

pub(crate) struct ByRows {
    data: Arc<Mapped>,
    said: Said,
    look: Look,
    /// Of every tile the runs of its bytes in the file.
    runs: Vec<Vec<Range<usize>>>,
    main: Main,
    /// Bytes that OpenJPEG takes for the largest tile's lists, and for its data.
    largest: u128,
    share: u128,
    tiles: Mutex<Option<Arc<Ready>>>,
    damaged: AtomicBool,
}

/// What the main header says of the code blocks.
struct Main {
    /// Steps down of a component's wavelets, at most.
    levels: u32,
    /// The samples of a block, at least, as an exponent, and the bytes of its lists.
    area: u32,
    a_block: u128,
}

/// The tiles' lists.
struct Ready {
    lists: Lists,
    look: Look,
}

impl ByRows {
    /// The picture in `data`, if its size is one that is `wanted`. (None for one that has
    /// pixels whose colour another tile holds, `Look::astride`.)
    pub fn open(data: &Arc<Mapped>, ram: u64, wanted: impl Fn(usize, usize) -> bool) -> Option<ByRows> {
        let said = Said::read(data)?;
        let look = Look::new(&said, false);
        let (w, h) = (look.width as usize, look.height as usize);
        if w == 0 || h == 0 || !wanted(w, h) || !look.astride(&said.size).is_empty() {
            return None;
        }
        let stream = data.get(said.boxes.stream.clone())?;
        // (`planned` says why not.)
        if w * h > 1 << 26 && w * h >> 20 > stream.len() && !stream.ends_with(&[0xFF, 0xD9]) {
            return None;
        }
        let share = (ram as f64 * RAM_SHARE) as u128;
        let tables = needs::tables(&said, stream, share).ok()?;
        let size = said.size.tiles();
        let largest = Reader::open(stream, said.size.comps.len(), share, 1, &AtomicI32::new(0)).and_then(|r| r.largest(size)).ok()?;
        let (runs, main) = parts(stream, said.boxes.stream.start, (size.0 * size.1) as usize)?;
        let most = runs.iter().map(|r| r.iter().map(ExactSizeIterator::len).sum::<usize>()).max().unwrap_or(0);
        let largest = tables + largest + most as u128;
        let (tiles, damaged) = (Mutex::new(None), AtomicBool::new(false));
        Some(ByRows { data: data.clone(), said, look, runs, main, largest, share, tiles, damaged })
    }

    pub fn look(&self) -> &Look {
        &self.look
    }

    pub fn how(&self) -> &'static str {
        HOW
    }

    pub fn icc_and_ppi(&self) -> (Option<Vec<u8>>, Option<f64>) {
        (super::profile(&self.said, &self.look, &self.data), self.said.boxes.ppi)
    }

    /// The rows that are best decoded together by `cpus` threads that take some each,
    /// and what that takes for a thread, with the `room` there is. None: there isn't.
    pub fn unit(&self, room: u128, cpus: usize) -> Option<(usize, u128)> {
        let size = &self.said.size;
        let kept = self.keeps();
        let left = room.checked_sub(kept).filter(|_| kept + self.largest <= room)?;
        let rows = |n: usize| {
            // Whole tiles, where the bands begin with them.
            if size.y0 == size.tile_y0 && n % size.tile_h as usize == 0 {
                return n;
            }
            let reach = 2 * REACH as usize + 3 << self.main.levels.min(24);
            let tiles = (n as u64).div_ceil(size.tile_h as u64) + 1;
            (n + reach).min((tiles * size.tile_h as u64).min(1 << 31) as usize)
        };
        let takes = |n: usize| {
            let rows = rows(n).min(self.look.height as usize) as u128;
            // (As `coefficients` counts, and the rows themselves.)
            rows * self.width() / 8 * 13 + n as u128 * self.look.width as u128 * 3 + (1 << 20)
        };
        // As many rows for the threads' time as there are.
        let worth = |n: usize| {
            let threads = (left / takes(n)).min(cpus as u128) as f64;
            let height = self.look.height as f64;
            threads * (n as f64).min(height) / (rows(n) as f64).min(height)
        };
        // (`big`'s band of RGB comes on top, and its count of whole bytes a pixel.)
        let fits = |n: usize| takes(n) + n as u128 * self.look.width as u128 * 4 <= left;
        let units = (0..4).map(|k| MOST >> k).filter(|&n| fits(n));
        let best = units.max_by(|&a, &b| worth(a).total_cmp(&worth(b)).then(a.cmp(&b)))?;
        Some((best, takes(best)))
    }

    /// Bytes for a row's coefficients of all components shown.
    fn width(&self) -> u128 {
        let size = &self.said.size;
        let shown = size.comps.iter().zip(&self.look.needed).filter(|c| *c.1);
        let bytes = |precision: u32| if precision > 10 { 4 } else { 2 };
        shown.map(|(c, _)| c.grid(size)[2] as u128 * bytes(c.precision) * self.look.on_grid(0, 1) as u128 / c.dy as u128).sum::<u128>()
    }

    /// Bytes of the lists that are kept.
    pub fn keeps(&self) -> u128 {
        let pixels = |c: &super::boxes::Sampling| {
            let [_, _, w, h] = c.grid(&self.said.size);
            w as u128 * h as u128
        };
        self.said.size.comps.iter().map(pixels).sum::<u128>() * 4 / 3 * self.main.a_block >> self.main.area
    }

    fn ready(&self, cancel: &AtomicI32) -> Result<Arc<Ready>, Error> {
        let mut tiles = self.tiles.lock().unwrap_or_else(|p| p.into_inner());
        if cancel.load(Ordering::Relaxed) != 0 {
            return Err(Error::cancelled());
        }
        if let Some(ready) = &*tiles {
            return Ok(ready.clone());
        }
        if !crate::sys::room_for(0, wave::SPARE) {
            return Err(no_memory());
        }
        let stream = &self.data[self.said.boxes.stream.clone()];
        // (On this thread alone: with others it might take up one of the tasks that wait
        // here, and wait for itself.)
        let reader = Reader::open(stream, self.said.size.comps.len(), self.share, 1, cancel).map_err(trouble)?;
        let leave = |tile: &mut Tile| tile.leave(&self.data, self.runs[tile.counts.index as usize].clone());
        let lists = lists(reader, &self.said, &self.look, cancel, &leave)?;
        let mut look = Look::new(&self.said, false);
        if let Some(a) = look.maybe_alpha {
            if !self.any(&lists.works, a, cancel)? {
                look.no_alpha();
            }
        }
        let ready = Arc::new(Ready { lists, look });
        *tiles = Some(ready.clone());
        Ok(ready)
    }

    /// Whether component `a` is more than a plane of zeros.
    fn any(&self, works: &[Work], a: usize, cancel: &AtomicI32) -> Result<bool, Error> {
        let sampling = self.said.size.comps[a];
        for work in works {
            let less = LOOK_LESS.min(work.comps[a].resolutions() - 1);
            if work.comps[a].has_detail(work.comps[a].resolutions() - less) {
                return Ok(true);
            }
            let [_, y0, _, y1] = work.corners().map(i64::from);
            for y in (y0..y1).step_by(LOOK_ROWS as usize) {
                let mut part = [work.part(&(y..y1.min(y + LOOK_ROWS)), &self.steps(), &|i| i == a)?];
                decode_blocks(&mut part, &|n| 0..n - less, 1, cancel)?;
                raise(&mut part, &|n| n - 1 - less, 1, cancel)?;
                if look::any(&part[0], a, sampling, less)? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Of the components' rows on the reference grid.
    fn steps(&self) -> Vec<u32> {
        self.said.size.comps.iter().map(|c| c.dy).collect()
    }

    /// Rows from `y` on as 8-bit RGB, as many as there is room for in `out`.
    pub fn rows(&self, y: usize, out: &mut [u8], cancel: &AtomicI32) -> Result<(), Error> {
        let ready = self.ready(cancel)?;
        let no_alpha = self.look.maybe_alpha.filter(|_| ready.look.maybe_alpha.is_none());
        let (look, size) = (&ready.look, &self.said.size);
        let (width, from) = (look.width as usize, (size.x0, size.y0));
        let height = out.len() / (width * 3);
        let canvas = Canvas { top: y, left: Vec::new(), ..Canvas::new(out, width, height, 3, false, &NoRows) };
        for (i, _) in ready.lists.seen.iter().enumerate().filter(|s| *s.1 == 0) {
            blank(&canvas, look, from, size.tile(i as u64));
        }
        // (On the reference grid.)
        let grid = look.on_grid(from.1, y)..look.on_grid(from.1, y + height);
        let here = |w: &&Work| {
            let [_, y0, _, y1] = look.place(w.corners(), from, 0);
            y0 < y + height && y1 > y
        };
        for work in ready.lists.works.iter().filter(here) {
            let mut part = [work.part(&grid, &self.steps(), &|i| !work.comps[i].idle && no_alpha != Some(i))?];
            if decode_blocks(&mut part, &|n| 0..n, 1, cancel)? {
                self.damaged.store(true, Ordering::Relaxed);
            }
            raise(&mut part, &|n| n.saturating_sub(2), 1, cancel)?;
            paint(&part, look, &[], from, 0, &canvas, 1, cancel)?;
        }
        Ok(())
    }

    pub fn warning(&self) -> Option<String> {
        let tiles = self.tiles.lock().unwrap_or_else(|p| p.into_inner());
        let lists = &tiles.as_ref()?.lists;
        if lists.short {
            Some(messages::INCOMPLETE.to_string())
        } else if lists.damaged || self.damaged.load(Ordering::Relaxed) {
            Some(messages::DAMAGED_PART.to_string())
        } else {
            None
        }
    }
}

/// Where the bytes of every tile's parts lie in the file, whose codestream begins at
/// `start`, and the resolutions of its components, at most. (What can't be followed
/// is left out: `Tile::leave` finds that and keeps the bytes. Of the headers of tiles
/// only what is said of all counts here.)
fn parts(stream: &[u8], start: usize, tiles: usize) -> Option<(Vec<Vec<Range<usize>>>, Main)> {
    let be = |at: usize, n: usize| Some(stream.get(at..at.checked_add(n)?)?.iter().fold(0usize, |v, &b| v << 8 | b as usize));
    let mut runs: Vec<Vec<Range<usize>>> = Vec::new();
    runs.try_reserve_exact(tiles).ok()?;
    runs.resize(tiles, Vec::new());
    let (mut at, mut main) = (2, Main { levels: 0, area: 20, a_block: 0 });
    let mut blocks = |at: usize| {
        main.levels = main.levels.max(be(at, 1)? as u32);
        main.area = main.area.min((be(at + 1, 1)? + be(at + 2, 1)?) as u32 + 4);
        Some(())
    };
    let mut layers = 1;
    // The main header.
    loop {
        match be(at, 2)? {
            0xFF90 => break,
            0xFF52 => {
                layers = be(at + 6, 2)?;
                blocks(at + 9)?;
            }
            0xFF53 => {
                // (SIZ, the first marker, has the number of components there.)
                let wide = (be(40, 2)? > 256) as usize;
                blocks(at + 6 + wide)?;
            }
            0xFF00.. => {}
            _ => return None,
        }
        at = at.checked_add(2 + be(at + 2, 2)?)?;
    }
    main.a_block = 64 + 8 * layers.min(8) as u128;
    // The tiles' parts.
    while be(at, 2) == Some(0xFF90) {
        let (Some(tile), Some(len)) = (be(at + 4, 2), be(at + 6, 4)) else { break };
        let end = if len == 0 { stream.len() - 2 } else { at.saturating_add(len) };
        let mut body = at + 12;
        while be(body, 2).is_some_and(|m| m != 0xFF93) && body < end {
            body += 2 + be(body + 2, 2).unwrap_or(end);
        }
        let Some(run) = runs.get_mut(tile) else { break };
        if body + 2 > end || end > stream.len() {
            break;
        }
        run.push(start + body + 2..start + end);
        at = end;
    }
    Some((runs, main))
}

const _: () = assert!(MOST >> 3 == BAND as usize);

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::budget::Budget;
    use crate::sniff::Kind;
    use crate::store::Plan;

    /// Every fixture in parts of few rows, against the picture decoded whole. (Most are
    /// a tile; `big::tests` has them in larger ones.)
    #[test]
    fn a_few_rows_are_those_of_the_whole_picture() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../target/fixtures");
        let (mut read, mut left, mut wrong) = (0, Vec::new(), Vec::new());
        let never = AtomicI32::new(0);
        for entry in std::fs::read_dir(dir).expect("the fixtures").flatten() {
            let (path, name) = (entry.path(), entry.file_name().to_string_lossy().into_owned());
            if crate::sniff::identify(&path).ok().flatten() != Some(Kind::Jpeg2k) {
                continue;
            }
            let budget = Budget { ram: 8 << 30, workers: 2 };
            let Ok((header, Plan::Whole { decode, .. })) = crate::planner::plan(&path, Some(Kind::Jpeg2k), budget) else { continue };
            let (w, h) = (header.width as usize, header.height as usize);
            let mut want = vec![0; w * h * 3];
            let Ok(warning) = decode.decode(&mut want, &never, 2) else { continue };
            let data = Arc::new(Mapped::open(&path, budget.ram, "picture").unwrap());
            let Some(rows) = ByRows::open(&data, budget.ram, |_, _| true) else {
                left.push(name);
                continue;
            };
            read += 1;
            for some in [5, 23, 64] {
                let mut got = vec![0; want.len()];
                for (i, part) in got.chunks_mut(some * w * 3).enumerate() {
                    if let Err(e) = rows.rows(i * some, part, &never) {
                        wrong.push(format!("{name}: {}", e.reason));
                        break;
                    }
                }
                if got != want {
                    let at = got.iter().zip(&want).position(|(a, b)| a != b).unwrap();
                    wrong.push(format!("{name} by {some}: row {} column {} of {w} x {h}", at / 3 / w, at / 3 % w));
                }
            }
            if rows.warning() != warning {
                wrong.push(format!("{name}: says {:?}, not {warning:?}", rows.warning()));
            }
            let ready = rows.ready(&never).unwrap();
            if warning.is_none() && ready.lists.works.iter().any(|w| !w.reads_the_file()) {
                wrong.push(format!("{name}: a tile keeps its bytes"));
            }
        }
        println!("{read} read, left: {}", left.join(" "));
        assert!(wrong.is_empty(), "{}:\n{}", wrong.len(), wrong.join("\n"));
        assert!(read > 0);
    }
}
