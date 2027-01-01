//! A picture's colours brought down to a palette, for GIF, XPM and the like.
//!
//! In three steps, so that several pictures can share one palette (F15):
//! `Counted::add` each picture, `choose` the colours, then `Palette::draw`
//! each picture. `to_palette` does all three for one.
//!
//! - **Counting.** Up to `MANY` different colours are counted exactly, on all
//!   cores; a picture that fits the palette as it is is then drawn exactly. A
//!   picture with more is sampled (`SAMPLES`) into a grid of 64 steps a
//!   channel, finer where the picture has its colours: a night sky fills it
//!   as well as a day does.
//! - **Choosing.** The set is split in two along its longest axis, where that
//!   lowers the error most, until there are enough parts; `ROUNDS` rounds of
//!   k-means then settle the colours. Distances are weighted (`WEIGHTS`):
//!   green, which carries most of the brightness, counts more.
//! - **Drawing.** Floyd and Steinberg's error diffusion, as Pillow's, with
//!   `STRENGTH` of the error passed on. A row may follow the one above as
//!   soon as that is two pixels ahead, so the rows are drawn by all cores in
//!   a staircase: no bands, no seams, and the same bytes for every number of
//!   threads.
//!
//! Everything is whole numbers or sums in a fixed order: the result never
//! depends on the threads.

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use super::Pixels;
use crate::error::{Error, ErrorKind};
use crate::export::Refusal;
use crate::rich::Samples;
use crate::room;
use crate::work::run_tasks;

/// Different colours that are counted exactly.
const MANY: usize = 1 << 14;
/// Pixels looked at, about, of a picture with more colours.
const SAMPLES: usize = 4 << 20;
/// Steps a channel in the grids.
const STEPS: usize = 64;
/// How much an error in red, green and blue counts.
const WEIGHTS: [i32; 3] = [2, 3, 2];
const ROUNDS: usize = 8;
/// How far the counted colours of a photo are spread, in mean errors (`spread`).
const SPREAD: f32 = 4.8;
/// The part of a pixel's error its neighbours get, of 256. With all of it, a
/// colour the palette can't mix piles up error until a far colour is drawn:
/// bright specks in dark places. This much lowers the plain error by 3 to 25
/// percent, and the error seen from afar grows by less than 0.05 steps.
pub(super) const STRENGTH: i32 = 230;
/// A pixel less opaque than this is not drawn.
const OPAQUE: u8 = 128;

/// The pixels to draw, read in place.
#[derive(Clone, Copy)]
pub struct Image<'a> {
    data: &'a [u8],
    stride: usize,
    pub w: usize,
    pub h: usize,
    /// Bytes a pixel: 3, or 4 with its opacity.
    pub step: usize,
    /// The bits to set in a pixel's last byte to have its opacity: all where that is blue.
    solid: u8,
}

impl<'a> Image<'a> {
    pub fn of(pixels: Pixels<'a>) -> Result<Image<'a>, Refusal> {
        let image = match pixels {
            Pixels::Plain(v) => Image { data: v.data, stride: v.stride, w: v.w as usize, h: v.h as usize, step: 3, solid: 255 },
            Pixels::Rich(p) => {
                let Samples::U8(data) = &p.samples else {
                    return Err(Refusal::Words(Error::internal("this format takes 8-bit samples only")));
                };
                let (w, h, step) = (p.width as usize, p.height as usize, p.channels());
                Image { data, stride: w * step, w, h, step, solid: if step == 3 { 255 } else { 0 } }
            }
        };
        if image.w == 0 || image.h == 0 {
            return Err(Refusal::Words(Error::internal("the picture has no pixels")));
        }
        Ok(image)
    }

    pub fn row(&self, y: usize) -> &'a [u8] {
        &self.data[y * self.stride..][..self.w * self.step]
    }

    #[inline]
    pub fn opacity(&self, p: &[u8]) -> u8 {
        p[self.step - 1] | self.solid
    }

    /// The colours of row `y` as numbers, from pixel `from` on every `apart`th.
    #[inline]
    fn numbers(self, y: usize, from: usize, apart: usize) -> impl Iterator<Item = u32> + 'a {
        let row = self.row(y);
        (from..self.w).step_by(apart).map(move |x| {
            let p = &row[x * self.step..][..self.step];
            if self.opacity(p) < OPAQUE { NOTHING } else { number([p[0], p[1], p[2]]) }
        })
    }

    /// Of those that are drawn one in `apart`. Each row begins elsewhere, so
    /// that no column is left out.
    fn some(&self, y: usize, apart: usize) -> impl Iterator<Item = [u8; 3]> + 'a {
        let from = (y as u32).wrapping_mul(0x9E37_79B1) as usize % apart;
        self.numbers(y, from, apart).filter(|&c| c != NOTHING).map(colour)
    }
}

/// A picture of at most 256 colours.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Indexed {
    pub palette: Vec<[u8; 3]>,
    /// The number that stands for "nothing drawn here", one past the
    /// palette's last. None: every pixel is drawn.
    pub clear: Option<u8>,
    /// One number a pixel, rows packed.
    pub pixels: Vec<u8>,
}

/// `image` with at most `colours` colours (2 to 256), "nothing drawn"
/// included. `cancel` other than 0: stop, with `Refusal::Cancelled`.
pub fn to_palette(image: &Image, colours: usize, threads: usize, cancel: &AtomicI32) -> Result<Indexed, Refusal> {
    let mut counted = Counted::default();
    counted.add(image, threads, cancel)?;
    let palette = counted.choose(colours, threads, cancel)?;
    let pixels = palette.draw(image, threads, cancel, &|_| ())?;
    Ok(Indexed { palette: palette.colours, clear: palette.clear, pixels })
}

/// `run_tasks`, compiled once for all.
pub fn each(n: usize, threads: usize, cancel: &AtomicI32, task: &(dyn Fn(usize) -> Result<(), Error> + Sync)) -> Result<(), Refusal> {
    run_tasks(n, threads, cancel, task).map_err(|e| match e.kind {
        ErrorKind::Cancelled => Refusal::Cancelled,
        _ => Refusal::Words(e),
    })
}

/// `n` bytes. Asked for first, so that too little memory is a message and not
/// the end of the program.
fn room(n: usize) -> Result<Vec<u8>, Refusal> {
    room::filled(n).map_err(Refusal::Words)
}

pub fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// The number of a pixel that isn't drawn: it comes after every colour's.
const NOTHING: u32 = 1 << 24;

/// A colour as a number, and back.
#[inline]
fn number(c: [u8; 3]) -> u32 {
    u32::from_be_bytes([0, c[0], c[1], c[2]])
}

fn colour(n: u32) -> [u8; 3] {
    let [_, r, g, b] = n.to_be_bytes();
    [r, g, b]
}

// -- Counting ----------------------------------------------------------------------

/// A table of colours, each with a number beside it.
struct Table {
    /// (colour + 1, value); 0: free. Never more than half full.
    slots: Vec<(u32, u32)>,
    len: usize,
}

impl Table {
    /// Room for `most` colours.
    fn new(most: usize) -> Table {
        Table { slots: vec![(0, 0); (2 * most).next_power_of_two()], len: 0 }
    }

    /// Add `n` to the number beside a colour.
    #[inline]
    fn count(&mut self, colour: u32, n: u32) {
        let i = self.place(colour);
        self.len += (self.slots[i].0 == 0) as usize;
        self.slots[i] = (colour + 1, self.slots[i].1 + n);
    }

    /// Where a colour is, or the free place it would go to.
    #[inline]
    fn place(&self, colour: u32) -> usize {
        let last = self.slots.len() - 1;
        let mut i = (colour.wrapping_mul(0x9E37_79B1) >> 15) as usize & last;
        while self.slots[i].0 != 0 && self.slots[i].0 != colour + 1 {
            i = (i + 1) & last;
        }
        i
    }
}

/// Which step of the grid each value of a channel falls in.
type Steps = [[u8; 256]; 3];

/// The grid for colours seen this often: half of the steps lie evenly, the
/// others where the colours are.
fn steps(seen: &[[f32; 256]; 3]) -> Steps {
    let mut steps = [[0; 256]; 3];
    for (steps, seen) in steps.iter_mut().zip(seen) {
        // (The cube root: the density of steps that errs least in squares.)
        let all: f32 = seen.iter().map(|n| n.cbrt()).sum::<f32>().max(1.0);
        let mut at = 0f32;
        for (step, n) in steps.iter_mut().zip(seen) {
            *step = ((at * STEPS as f32) as usize).min(STEPS - 1) as u8;
            at += 0.5 / 256.0 + 0.5 * n.cbrt() / all;
        }
    }
    steps
}

/// The cell of the grid that a colour falls in.
#[inline]
fn cell(steps: &Steps, c: [u8; 3]) -> usize {
    let at = |i: usize| steps[i][c[i] as usize] as usize;
    (at(0) * STEPS + at(1)) * STEPS + at(2)
}

/// Pixels, and the sums of their samples.
type Cell<T> = [T; 4];

struct Grid {
    steps: Box<Steps>,
    cells: Vec<Cell<u64>>,
}

/// (The 25 bits of a colour's number, `NOTHING`'s too, are left above it.)
const PIXELS: u32 = 39;

/// The colour of an entry of `Counted::exact`, and its pixels.
fn entry(e: u64) -> (u32, u64) {
    ((e >> PIXELS) as u32, e & ((1 << PIXELS) - 1))
}

/// The colours of the pictures to draw.
#[derive(Default)]
pub struct Counted {
    /// Every colour (from bit `PIXELS` on; `NOTHING` too) with its pixels
    /// (below it), in order, while there are at most `MANY`.
    exact: Vec<u64>,
    /// From then on.
    grid: Option<Grid>,
    /// Some pixels are not drawn.
    clear: bool,
}

impl Counted {
    /// Count a picture's colours in.
    pub fn add(&mut self, image: &Image, threads: usize, cancel: &AtomicI32) -> Result<(), Refusal> {
        if self.grid.is_none() {
            let before = self.exact.clone();
            if self.exactly(image, threads, cancel)? {
                return Ok(());
            }
            self.exact = before;
        }
        self.sampled(image, threads, cancel)
    }

    /// Put the picture's colours and their pixels in `exact`; false: with
    /// those that are there it has too many.
    fn exactly(&mut self, image: &Image, threads: usize, cancel: &AtomicI32) -> Result<bool, Refusal> {
        let rows = (262_144 / image.w).max(1);
        let many = AtomicBool::new(false);
        let found = Mutex::new(&mut self.exact);
        each(image.h.div_ceil(rows), threads, cancel, &|band| {
            let mut mine = Table::new(MANY + 1);
            for y in band * rows..((band + 1) * rows).min(image.h) {
                if many.load(Ordering::Relaxed) {
                    return Ok(());
                }
                for c in image.numbers(y, 0, 1) {
                    mine.count(c, 1);
                    if mine.len > MANY {
                        many.store(true, Ordering::Relaxed);
                        return Ok(());
                    }
                }
            }
            let mut found = lock(&found);
            room::more(&mut found, mine.len)?;
            for (c, n) in mine.slots {
                if c != 0 {
                    found.push((c as u64 - 1) << PIXELS | n as u64);
                }
            }
            Ok(())
        })?;
        if many.into_inner() {
            return Ok(false);
        }
        self.add_up();
        Ok(self.exact.len() <= MANY)
    }

    /// Of one colour in `exact`, the pixels are added up.
    fn add_up(&mut self) {
        self.exact.sort_unstable();
        self.exact.dedup_by(|b, a| {
            let same = *a >> PIXELS == *b >> PIXELS;
            if same {
                *a += entry(*b).1;
            }
            same
        });
        self.clear = self.exact.last().is_some_and(|&e| entry(e).0 == NOTHING);
    }

    /// Count a sample of the picture into the grid.
    fn sampled(&mut self, image: &Image, threads: usize, cancel: &AtomicI32) -> Result<(), Refusal> {
        let apart = (image.w * image.h / SAMPLES).max(1);
        if self.grid.is_none() {
            let mut seen = [[0f32; 256]; 3];
            for y in (0..image.h).step_by(4) {
                for c in image.some(y, 4 * apart) {
                    note(&mut seen, c, 1.0);
                }
            }
            let mut grid = Grid { steps: Box::new(steps(&seen)), cells: room::filled(STEPS.pow(3)).map_err(Refusal::Words)? };
            // What was counted exactly, as if it had been sampled too.
            for (c, n) in self.exact.iter().map(|&e| entry(e)).filter(|e| e.0 != NOTHING) {
                let (c, n) = (colour(c), n.div_ceil(apart as u64));
                let [r, g, b] = c.map(|v| n * v as u64);
                add(&mut grid.cells[cell(&grid.steps, c)], [n, r, g, b]);
            }
            self.grid = Some(grid);
        }
        let grid = self.grid.as_mut().expect("made just now");
        self.exact = Vec::new();
        // A table of its own (4 MB) for each of a few threads.
        let parts = (image.w * image.h / apart >> 20).clamp(1, threads.clamp(1, 3));
        let (steps, cells) = (&grid.steps, Mutex::new(&mut grid.cells));
        let clear = AtomicBool::new(self.clear);
        each(parts, parts, cancel, &|i| {
            let mut mine = room::filled::<[u32; 4]>(STEPS.pow(3))?;
            for y in image.h * i / parts..image.h * (i + 1) / parts {
                if cancel.load(Ordering::Relaxed) != 0 {
                    return Err(Error::cancelled());
                }
                // (At most 2 x SAMPLES in all: the sums fit.)
                for c in image.some(y, apart) {
                    let [r, g, b] = c.map(u32::from);
                    add(&mut mine[cell(steps, c)], [1, r, g, b]);
                }
                // (One pixel that isn't drawn could be missed by the sample.)
                if image.step == 4 && !clear.load(Ordering::Relaxed) && image.numbers(y, 0, 1).any(|c| c == NOTHING) {
                    clear.store(true, Ordering::Relaxed);
                }
            }
            for (all, one) in lock(&cells).iter_mut().zip(mine) {
                add(all, one.map(u64::from));
            }
            Ok(())
        })?;
        self.clear = clear.into_inner();
        Ok(())
    }

    /// How many colours there are, "nothing drawn" included, while they are few
    /// enough to be counted exactly.
    pub fn colours(&self) -> Option<usize> {
        self.grid.is_none().then_some(self.exact.len())
    }

    /// `other`'s colours too, if there are at most 256 in all then; else nothing changes.
    pub fn joined(&mut self, other: &Counted) -> bool {
        if other.colours().is_none_or(|n| n > 256) || self.grid.is_some() {
            return false;
        }
        let before = self.exact.clone();
        self.exact.extend(&other.exact);
        self.add_up();
        let few = self.exact.len() <= 256;
        if !few {
            self.exact = before;
            self.add_up();
        }
        few
    }

    /// Whether `all` has every colour.
    pub fn within(&self, all: &Counted) -> bool {
        let has = |&e: &u64| all.exact.binary_search_by_key(&entry(e).0, |&e| entry(e).0).is_ok();
        self.grid.is_none() && all.grid.is_none() && self.exact.iter().all(has)
    }

    /// The palette is to have "nothing drawn" also when no pixel is that.
    pub fn with_nothing(&mut self) {
        if !self.clear && self.colours() != Some(256) {
            self.exact.extend(self.grid.is_none().then_some((NOTHING as u64) << PIXELS | 1));
            self.clear = true;
        }
    }

    /// The palette: at most `colours` (2 to 256), "nothing drawn" included.
    pub fn choose(&self, colours: usize, threads: usize, cancel: &AtomicI32) -> Result<Palette, Refusal> {
        let colours = colours.clamp(2, 256);
        let mut found = Vec::new();
        let near = if self.grid.is_none() && self.exact.len() <= colours {
            let mut table = Table::new(256);
            for &e in &self.exact {
                let c = entry(e).0;
                // (`NOTHING` is the last. Alone it still gets a palette, of a colour no pixel uses.)
                if c != NOTHING || found.is_empty() {
                    found.push(colour(c));
                }
                table.count(c, found.len() as u32 - (c != NOTHING) as u32);
            }
            Near::Exact(table)
        } else {
            // Their number and the mean colour, from whichever count there is.
            let exact = self.exact.iter().map(|&e| entry(e)).filter(|e| e.0 != NOTHING).map(|(c, n)| (n, colour(c).map(f32::from)));
            let grid = self.grid.iter().flat_map(|g| &g.cells).filter(|c| c[0] > 0);
            let all: &mut dyn Iterator<Item = (u64, [f32; 3])> =
                &mut exact.chain(grid.map(|&[n, r, g, b]| (n, [r, g, b].map(|s| s as f32 / n as f32))));
            // (Up to 10 MB: 20 bytes for each cell that has a colour.)
            let mut points = Vec::new();
            let cells = self.grid.iter().flat_map(|g| &g.cells).filter(|c| c[0] > 0).count();
            room::more(&mut points, self.exact.len() + cells).map_err(Refusal::Words)?;
            let mut seen = [[0f32; 256]; 3];
            for (n, c) in all {
                note(&mut seen, c.map(|v| (v + 0.5) as u8), n as f32);
                points.push(Point { c, n: n as f32, of: 0 });
            }
            found = pick(points, colours - self.clear as usize, self.grid.is_some(), threads, cancel)?;
            Near::Grid(Box::new(Nearest::new(steps(&seen), &found).map_err(Refusal::Words)?))
        };
        let clear = self.clear.then_some(found.len() as u8);
        Ok(Palette { colours: found, clear, near })
    }
}

/// Count `n` pixels of a colour in, channel by channel.
fn note(seen: &mut [[f32; 256]; 3], c: [u8; 3], n: f32) {
    for (seen, v) in seen.iter_mut().zip(c) {
        seen[v as usize] += n;
    }
}

#[inline]
fn add<T: std::ops::AddAssign + Copy>(to: &mut Cell<T>, more: Cell<T>) {
    for (a, b) in to.iter_mut().zip(more) {
        *a += b;
    }
}

// -- Choosing ----------------------------------------------------------------------

/// A colour (each channel times the root of its weight), how many pixels have
/// it, and the palette's colour it belongs to.
#[derive(Clone, Copy)]
struct Point {
    c: [f32; 3],
    n: f32,
    of: u16,
}

/// A part of the points while they are split.
struct Part {
    from: usize,
    len: usize,
    mean: [f64; 3],
    /// How the points lie about the mean: the sums of the products of two channels.
    about: [[f64; 3]; 3],
    error: f64,
}

impl Part {
    fn new(points: &[Point], from: usize, len: usize) -> Part {
        let (mut n, mut sum, mut about) = (0f64, [0f64; 3], [[0f64; 3]; 3]);
        for p in &points[from..from + len] {
            let (m, c) = (p.n as f64, p.c.map(f64::from));
            n += m;
            for i in 0..3 {
                sum[i] += m * c[i];
                for j in 0..3 {
                    about[i][j] += m * c[i] * c[j];
                }
            }
        }
        for i in 0..3 {
            for j in 0..3 {
                about[i][j] -= sum[i] * sum[j] / n;
            }
        }
        let error = if len > 1 { (about[0][0] + about[1][1] + about[2][2]).max(0.0) } else { 0.0 };
        Part { from, len, mean: sum.map(|s| s / n), about, error }
    }

    /// The direction the points lie along (by repeated multiplication).
    fn axis(&self) -> [f32; 3] {
        let m = &self.about;
        let most = (0..3).fold(0, |a, b| if m[b][b] > m[a][a] { b } else { a });
        let (mut v, mut before) = (m[most], 0.0);
        loop {
            let mut u = [0f64; 3];
            for i in 0..3 {
                for j in 0..3 {
                    u[i] += m[i][j] * v[j];
                }
            }
            // (It only ever grows, up to the spread along the axis.)
            let long = (u[0] * u[0] + u[1] * u[1] + u[2] * u[2]).sqrt();
            if !(long > before * 1.001) {
                break;
            }
            v = u.map(|x| x / long);
            before = long;
        }
        v.map(|x| x as f32)
    }

    /// Put its points in two halves, cut across the axis where that takes the
    /// most error away. The first half's length.
    fn split(&self, points: &mut [Point]) -> usize {
        const CUTS: usize = 64;
        let axis = self.axis();
        let along = |p: &Point| p.c[0] * axis[0] + p.c[1] * axis[1] + p.c[2] * axis[2];
        let (lo, hi) = points.iter().map(along).fold((f32::MAX, f32::MIN), |(lo, hi), t| (lo.min(t), hi.max(t)));
        if hi <= lo {
            return 0;
        }
        let scale = CUTS as f32 * 0.9999 / (hi - lo);
        let slot = |p: &Point| ((along(p) - lo) * scale) as usize;
        let mut slots = [(0f64, 0f64); CUTS];
        for p in points.iter() {
            let s = &mut slots[slot(p)];
            s.0 += p.n as f64;
            s.1 += p.n as f64 * along(p) as f64;
        }
        let (n, sum) = slots.iter().fold((0.0, 0.0), |a, s| (a.0 + s.0, a.1 + s.1));
        let (mut best, mut cut, mut left, mut part) = (f64::MIN, 0, 0.0, 0.0);
        for (i, s) in slots[..CUTS - 1].iter().enumerate() {
            left += s.0;
            part += s.1;
            if left > 0.0 && left < n {
                let gain = part * part / left + (sum - part) * (sum - part) / (n - left);
                if gain > best {
                    (best, cut) = (gain, i + 1);
                }
            }
        }
        let (mut a, mut b) = (0, points.len());
        while a < b {
            if slot(&points[a]) < cut {
                a += 1;
            } else {
                b -= 1;
                points.swap(a, b);
            }
        }
        a
    }
}

/// `want` colours for the points (more of them than that), or fewer where
/// that is as good.
fn pick(mut points: Vec<Point>, want: usize, photo: bool, threads: usize, cancel: &AtomicI32) -> Result<Vec<[u8; 3]>, Refusal> {
    let roots = WEIGHTS.map(|w| (w as f32).sqrt());
    for p in &mut points {
        for (c, r) in p.c.iter_mut().zip(roots) {
            *c *= r;
        }
    }
    let mut parts = vec![Part::new(&points, 0, points.len())];
    while parts.len() < want {
        // (Of equal errors the first: the same choice every time.)
        let worst = (0..parts.len()).reduce(|a, b| if parts[b].error > parts[a].error { b } else { a }).unwrap_or(0);
        let part = &parts[worst];
        if part.error <= 0.0 {
            break;
        }
        let (from, len) = (part.from, part.len);
        let left = part.split(&mut points[from..from + len]);
        if left == 0 || left == len {
            parts[worst].error = 0.0;
            continue;
        }
        parts[worst] = Part::new(&points, from, left);
        parts.push(Part::new(&points, from + left, len - left));
    }
    for (i, part) in parts.iter().enumerate() {
        points[part.from..part.from + part.len].iter_mut().for_each(|p| p.of = i as u16);
    }
    let mut centres: Vec<[f32; 3]> = parts.iter().map(|p| p.mean.map(|v| v as f32)).collect();
    let all: f64 = points.iter().map(|p| p.n as f64).sum();
    // (The centres move little: their neighbours stay the same.)
    let lists = neighbours(&centres);
    for round in 0..ROUNDS {
        let error = settle(&mut points, &centres, &lists, threads, cancel)?;
        if round == 0 && photo {
            spread(&mut points, SPREAD * (error / all) as f32, all as f32 / 1024.0, roots)?;
            continue;
        }
        let mut sums = vec![[0f64; 4]; centres.len()];
        for p in &points {
            let n = p.n as f64;
            add(&mut sums[p.of as usize], [n, n * p.c[0] as f64, n * p.c[1] as f64, n * p.c[2] as f64]);
        }
        for (c, [n, x, y, z]) in centres.iter_mut().zip(sums) {
            if n > 0.0 {
                *c = [x, y, z].map(|s| (s / n) as f32);
            }
        }
    }
    // Where most of a part is one colour, a flat background say, it is drawn
    // with that very colour: one step beside it and the dither fills it with specks.
    let mut most = vec![(0f32, 0f32, [0f32; 3]); centres.len()];
    for p in &points {
        let m = &mut most[p.of as usize];
        m.0 += p.n;
        if p.n > m.1 {
            (m.1, m.2) = (p.n, p.c);
        }
    }
    for (c, (all, n, one)) in centres.iter_mut().zip(most) {
        if n > all / 2.0 {
            *c = one;
        }
    }
    let mut palette: Vec<u64> =
        centres.iter().map(|c| number([0, 1, 2].map(|i| (c[i] / roots[i] + 0.5) as u8)) as u64).collect();
    palette.sort_unstable();
    palette.dedup();
    Ok(palette.into_iter().map(|c| colour(c as u32)).collect())
}

/// Centres that are looked at for a point: the nearest to the one it has.
const LOOK: usize = 24;

/// Those of each centre, one list after the other, each from the nearest on.
fn neighbours(centres: &[[f32; 3]]) -> Vec<u16> {
    let (mut order, mut lists) = (Vec::new(), Vec::new());
    for a in centres {
        order.clear();
        for (i, b) in centres.iter().enumerate() {
            let d: f32 = (0..3).map(|c| (a[c] - b[c]) * (a[c] - b[c])).sum();
            order.push((d.to_bits() as u64) << 16 | i as u64);
        }
        order.sort_unstable();
        // (Fewer centres than that: again from the start.)
        lists.extend(order.iter().cycle().take(LOOK).map(|&o| o as u16));
    }
    lists
}

/// Give every point to its nearest centre. The sum of the distances, a
/// channel's worth of each.
fn settle(points: &mut [Point], centres: &[[f32; 3]], lists: &[u16], threads: usize, cancel: &AtomicI32) -> Result<f64, Refusal> {
    let mut near = vec![[[0f32; LOOK]; 3]; centres.len()];
    for (at, &i) in lists.iter().enumerate() {
        for c in 0..3 {
            near[at / LOOK][c][at % LOOK] = centres[i as usize][c];
        }
    }
    let chunks: Vec<Mutex<(&mut [Point], f64)>> = points.chunks_mut(4096).map(|c| Mutex::new((c, 0.0))).collect();
    each(chunks.len(), threads, cancel, &|i| {
        let mut chunk = lock(&chunks[i]);
        let mut sum = 0.0;
        for p in chunk.0.iter_mut() {
            let [x, y, z] = &near[p.of as usize];
            let mut d = [0f32; LOOK];
            for k in 0..LOOK {
                let (a, b, c) = (x[k] - p.c[0], y[k] - p.c[1], z[k] - p.c[2]);
                d[k] = a * a + b * b + c * c;
            }
            let best = d.iter().enumerate().fold(0, |best, (k, v)| if *v < d[best] { k } else { best });
            p.of = lists[p.of as usize * LOOK + best];
            sum += p.n as f64 * (d[best] as f64 / WEIGHTS.iter().sum::<i32>() as f64).sqrt();
        }
        chunk.1 = sum;
        Ok(())
    })?;
    Ok(chunks.iter().map(|c| lock(c).1).sum())
}

/// Make two of each point, on either side of it, up to `by` steps away in each
/// channel; not of one with more than `heavy` pixels, a flat colour. Neither
/// goes beyond 0 or 255, and then the other doesn't go that far either: their
/// mean stays the colour. (With only the one held back, the strongest colours
/// moved inwards, the palette with them, and pictures full of them turned pale.)
///
/// The colours of a photo lie on a thin sheet (dark to bright, blue to yellow),
/// and k-means puts the palette into it. A colour just beside the sheet can
/// then not be mixed, and its tint is lost: greens turn grey. Points spread by
/// about the distance between the palette's colours put some of these on
/// either side of the sheet.
fn spread(points: &mut Vec<Point>, by: f32, heavy: f32, roots: [f32; 3]) -> Result<(), Refusal> {
    room::more(points, points.len()).map_err(Refusal::Words)?;
    let mut bits = 0x9E37_79B1u32;
    for i in 0..points.len() {
        let p = points[i];
        if p.n > heavy {
            continue;
        }
        let mut pair = [Point { n: p.n / 2.0, ..p }; 2];
        for (c, root) in roots.into_iter().enumerate() {
            bits ^= bits << 13;
            bits ^= bits >> 17;
            bits ^= bits << 5;
            let most = (by * root).min(p.c[c]).min(255.0 * root - p.c[c]);
            let away = ((bits >> 8) as f32 / (1 << 23) as f32 - 1.0) * most;
            pair[0].c[c] += away;
            pair[1].c[c] -= away;
        }
        points[i] = pair[0];
        points.push(pair[1]);
    }
    Ok(())
}

// -- Drawing -----------------------------------------------------------------------

/// The palette for the pictures that were counted.
pub struct Palette {
    pub colours: Vec<[u8; 3]>,
    /// The number of "nothing drawn", as in `Indexed`.
    pub clear: Option<u8>,
    near: Near,
}

enum Near {
    /// Every colour is in the palette.
    Exact(Table),
    Grid(Box<Nearest>),
}

/// Rows that one task draws, and columns it draws of them at a time.
const ROWS: usize = 16;
const TILE: usize = 64;

impl Palette {
    /// Every picture is drawn: only the colours stay. (What finds them takes 2 MB.)
    pub fn drawn(self) -> Palette {
        Palette { near: Near::Exact(Table::new(0)), ..self }
    }

    /// The picture's pixels as numbers into the palette. `rows_done` is told
    /// how many rows are drawn: each time more, all of them at the end.
    pub fn draw(&self, image: &Image, threads: usize, cancel: &AtomicI32, rows_done: &(dyn Fn(u32) + Sync)) -> Result<Vec<u8>, Refusal> {
        let mut out = room(image.w * image.h)?;
        let tasks: Vec<Mutex<&mut [u8]>> = out.chunks_mut(image.w * ROWS).map(Mutex::new).collect();
        // (The tasks don't end in order: they count together, and one at a time tells.)
        let drawn = Mutex::new(0);
        let done = |task: usize| {
            let mut drawn = lock(&drawn);
            *drawn += ROWS.min(image.h - task * ROWS) as u32;
            rows_done(*drawn);
        };
        match &self.near {
            Near::Exact(table) => each(tasks.len(), threads, cancel, &|t| {
                for (y, out) in lock(&tasks[t]).chunks_exact_mut(image.w).enumerate() {
                    for (c, out) in image.numbers(t * ROWS + y, 0, 1).zip(out) {
                        // (A colour that wasn't counted gets the first.)
                        *out = table.slots[table.place(c)].1 as u8;
                    }
                }
                done(t);
                Ok(())
            }),
            Near::Grid(near) => {
                // The errors of the last row drawn, at each column.
                let above: Vec<AtomicU64> = (0..=image.w).map(|_| AtomicU64::new(0)).collect();
                let far: Vec<Progress> = tasks.iter().map(|_| Progress::default()).collect();
                each(tasks.len(), threads, cancel, &|t| {
                    let ahead = t.checked_sub(1).map(|t| &far[t]);
                    self.diffuse(near, image, t * ROWS, &mut lock(&tasks[t]), &above, ahead, &far[t], cancel)?;
                    done(t);
                    Ok(())
                })
            }
        }?;
        drop(tasks);
        Ok(out)
    }

    /// Draw the rows of one task from row `from`, a tile at a time, each row a
    /// pixel behind the one above it; a tile once the task above (`ahead`) has
    /// drawn the two that lie over it.
    #[allow(clippy::too_many_arguments)]
    fn diffuse(
        &self,
        near: &Nearest,
        image: &Image,
        from: usize,
        out: &mut [u8],
        above: &[AtomicU64],
        ahead: Option<&Progress>,
        own: &Progress,
        cancel: &AtomicI32,
    ) -> Result<(), Error> {
        let ended = Ended(own);
        let (step, clear) = (image.step, self.clear.unwrap_or(0));
        // For each row the errors to the left and above to the left of its next pixel.
        let mut beside = [([0i32; 3], [0i32; 3]); ROWS];
        let tiles = (image.w + ROWS - 1).div_ceil(TILE);
        for tile in 0..tiles {
            if cancel.load(Ordering::Relaxed) != 0 {
                return Err(Error::cancelled());
            }
            if let Some(ahead) = ahead {
                ahead.wait((tile + 2).min(tiles), cancel)?;
            }
            for (r, (out, beside)) in out.chunks_exact_mut(image.w).zip(&mut beside).enumerate() {
                let (a, b) = ((tile * TILE).saturating_sub(r), ((tile + 1) * TILE - r).min(image.w));
                if a >= b {
                    continue;
                }
                let (mut left, mut before) = *beside;
                let mut over = unpack(above[a].load(Ordering::Relaxed));
                let src = image.row(from + r)[a * step..b * step].chunks_exact(step);
                for ((src, out), above) in src.zip(&mut out[a..b]).zip(above[a..=b].windows(2)) {
                    let after = unpack(above[1].load(Ordering::Relaxed));
                    let mut error = [0; 3];
                    if image.opacity(src) >= OPAQUE {
                        // In sixteenths of a step.
                        let want: [i32; 3] = std::array::from_fn(|c| {
                            let more = 7 * left[c] + before[c] + 5 * over[c] + 3 * after[c];
                            (src[c] as i32 * 16 + ((more + 8) >> 4)).clamp(0, 255 * 16)
                        });
                        let index = near.find(want.map(|v| (v + 8) >> 4));
                        let got = &near.palette[index as usize];
                        error = std::array::from_fn(|c| ((want[c] - got[c] * 16) * STRENGTH + 128) >> 8);
                        *out = index;
                    } else {
                        *out = clear;
                    }
                    above[0].store(pack(error), Ordering::Relaxed);
                    (before, over, left) = (over, after, error);
                }
                *beside = (left, before);
            }
            own.set(tile + 1);
        }
        drop(ended);
        Ok(())
    }
}

/// Whatever ends a task, the one below doesn't wait for it.
pub(super) struct Ended<'a>(pub &'a Progress);

impl Drop for Ended<'_> {
    fn drop(&mut self) {
        self.0.set(usize::MAX);
    }
}

/// How far a task is, for the one below it.
#[derive(Default)]
pub(super) struct Progress {
    /// The tiles it has drawn; the highest number once it ended, however it did.
    drawn: AtomicUsize,
    /// The tiles that the one below sleeps for; 0: it doesn't.
    wanted: AtomicUsize,
    sleep: Mutex<()>,
    wake: Condvar,
}

impl Progress {
    pub(super) fn set(&self, drawn: usize) {
        self.drawn.store(drawn, Ordering::SeqCst);
        let wanted = self.wanted.load(Ordering::SeqCst);
        if wanted != 0 && drawn >= wanted {
            drop(lock(&self.sleep));
            self.wake.notify_all();
        }
    }

    /// Wait until `tiles` are drawn. Mostly this is a few millionths of a
    /// second. When the task above has lost its core to another program it is
    /// much longer: this thread then gives up its own.
    pub(super) fn wait(&self, tiles: usize, cancel: &AtomicI32) -> Result<(), Error> {
        let there = || self.drawn.load(Ordering::SeqCst) >= tiles;
        for _ in 0..200 {
            if there() {
                return Ok(());
            }
            std::hint::spin_loop();
        }
        let since = Instant::now();
        while since.elapsed() < Duration::from_micros(100) {
            if there() {
                return Ok(());
            }
            std::thread::yield_now();
        }
        let mut asleep = lock(&self.sleep);
        self.wanted.store(tiles, Ordering::SeqCst);
        while !there() {
            if cancel.load(Ordering::Relaxed) != 0 {
                return Err(Error::cancelled());
            }
            asleep = self.wake.wait_timeout(asleep, Duration::from_millis(10)).unwrap_or_else(|p| p.into_inner()).0;
        }
        self.wanted.store(0, Ordering::SeqCst);
        Ok(())
    }
}

/// A pixel's error (each at most 255 x 16) as one number, and back.
#[inline]
fn pack(e: [i32; 3]) -> u64 {
    e[0] as u16 as u64 | (e[1] as u16 as u64) << 16 | (e[2] as u16 as u64) << 32
}

#[inline]
fn unpack(v: u64) -> [i32; 3] {
    [v as i16 as i32, (v >> 16) as i16 as i32, (v >> 32) as i16 as i32]
}

/// The palette's nearest colour to any colour. For each cell of a grid it
/// keeps which colours are the nearest to some place in it: mostly one to four.
/// A cell is worked out when it is first needed, by whichever thread needs it:
/// all would write the same.
struct Nearest {
    steps: Steps,
    /// The least and the largest value in each step of a channel.
    ends: [[[u8; 2]; STEPS]; 3],
    /// The colours; what is beyond the last is far from everything.
    palette: [[i32; 4]; 256],
    /// The same by channel, and the weighted sum of the squares.
    by: [[f32; 256]; 4],
    len: usize,
    /// How many there are (`CROWD`: more than fit here; 0: not known yet),
    /// then up to seven colours, the first four always filled.
    cells: Vec<AtomicU64>,
}

const CROWD: u8 = 8;
/// A channel of the places in the palette that hold no colour.
const AFAR: i32 = 1 << 12;

impl Nearest {
    fn new(steps: Steps, palette: &[[u8; 3]]) -> Result<Nearest, Error> {
        let mut near = Nearest {
            steps,
            ends: [[[0; 2]; STEPS]; 3],
            palette: [[0; 4]; 256],
            by: [[0.0; 256]; 4],
            len: palette.len(),
            cells: room::collected(STEPS.pow(3), (0..STEPS.pow(3)).map(|_| AtomicU64::new(0)))?,
        };
        for i in 0..256 {
            for k in 0..3 {
                let v = palette.get(i).map_or(AFAR, |c| c[k] as i32);
                near.palette[i][k] = v;
                near.by[k][i] = v as f32;
                near.by[3][i] += (v * v * WEIGHTS[k]) as f32;
            }
        }
        for (ends, steps) in near.ends.iter_mut().zip(&near.steps) {
            for v in 0..=255 {
                ends[steps[v as usize] as usize][1] = v;
                ends[steps[255 - v as usize] as usize][0] = 255 - v;
            }
        }
        Ok(near)
    }

    #[inline]
    fn find(&self, c: [i32; 3]) -> u8 {
        let at = cell(&self.steps, c.map(|v| v as u8));
        let mut kept = self.cells[at].load(Ordering::Relaxed);
        if kept == 0 {
            kept = self.fill(at);
            self.cells[at].store(kept, Ordering::Relaxed);
        }
        let list = kept.to_le_bytes();
        if list[0] <= 4 {
            // (All four, though most are the same: no branch to guess wrong.)
            let [a, b, c, d] = [1, 2, 3, 4].map(|i| self.far(c, list[i]));
            return a.min(b).min(c.min(d)) as u8;
        }
        self.crowded(c, &list)
    }

    /// The distance from `c` to a colour, with the colour in the lowest 8 bits.
    #[inline]
    fn far(&self, c: [i32; 3], i: u8) -> u32 {
        let p = &self.palette[i as usize];
        let d: i32 = (0..3).map(|k| (c[k] - p[k]) * (c[k] - p[k]) * WEIGHTS[k]).sum();
        (d as u32) << 8 | i as u32
    }

    #[inline(never)]
    fn crowded(&self, c: [i32; 3], list: &[u8; 8]) -> u8 {
        let least = if list[0] == CROWD {
            (0..self.len).map(|i| self.far(c, i as u8)).min()
        } else {
            list[1..=list[0] as usize].iter().map(|&i| self.far(c, i)).min()
        };
        least.unwrap_or(0) as u8
    }

    /// The colours that are nearest to some place in a cell.
    #[inline(never)]
    fn fill(&self, at: usize) -> u64 {
        const OUT: f32 = 1e9;
        let ends = [at / STEPS / STEPS, at / STEPS % STEPS, at % STEPS];
        let ends: [[f32; 2]; 3] = std::array::from_fn(|c| self.ends[c][ends[c]].map(f32::from));
        let (by, w) = (&self.by, WEIGHTS.map(|w| w as f32));
        let mid = ends.map(|e| (e[0] + e[1]) / 2.0);
        // How far each colour is from the middle; those ruled out are put far away.
        let mut far = [0f32; 256];
        for i in 0..256 {
            let d = [by[0][i] - mid[0], by[1][i] - mid[1], by[2][i] - mid[2]];
            far[i] = d[0] * d[0] * w[0] + d[1] * d[1] * w[1] + d[2] * d[2] * w[2];
        }
        let mut list = [0u8; 8];
        loop {
            let best = (0..self.len).fold(0, |a, b| if far[b] < far[a] { b } else { a });
            if far[best] >= OUT {
                break;
            }
            if list[0] == 7 {
                list[0] = CROWD;
                break;
            }
            list[0] += 1;
            list[list[0] as usize] = best as u8;
            // Out goes every colour further than this one from every place in
            // the cell, this one itself included. (The difference of the two
            // distances is even across the cell: it is least in a corner.)
            for i in 0..256 {
                let mut least = by[3][i] - by[3][best];
                for c in 0..3 {
                    let slope = 2.0 * w[c] * (by[c][best] - by[c][i]);
                    let (a, b) = (slope * ends[c][0], slope * ends[c][1]);
                    least += if a < b { a } else { b };
                }
                far[i] += if least >= 0.0 { OUT } else { 0.0 };
            }
        }
        for i in list[0] as usize + 1..5 {
            list[i] = list[1];
        }
        u64::from_le_bytes(list)
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::export::geometry::View;
    use crate::rich::Picture;

    static GO: AtomicI32 = AtomicI32::new(0);

    pub fn plain(data: &[u8], w: usize) -> Pixels<'_> {
        Pixels::Plain(View { data, stride: w * 3, w: w as u32, h: (data.len() / 3 / w) as u32 })
    }

    /// A picture with soft colours, some noise and a flat part: thousands of
    /// colours when it is large.
    pub fn photo(w: usize, h: usize) -> Vec<u8> {
        let mut bits = 1u32;
        let mut out = Vec::with_capacity(w * h * 3);
        for y in 0..h {
            for x in 0..w {
                bits ^= bits << 13;
                bits ^= bits >> 17;
                bits ^= bits << 5;
                let (fx, fy) = (x as f32 / 97.0, y as f32 / 61.0);
                let light = 110.0 + 70.0 * (fx + fy).sin() + 30.0 * (fx * 2.3).cos();
                let c = if x > w * 3 / 4 && y < h / 4 {
                    [200, 40, 30]
                } else {
                    [0, 8, 16].map(|s| (light + [18.0, 0.0, -25.0][s / 8] * fy.cos() + (bits >> s & 7) as f32) as u8)
                };
                out.extend(c);
            }
        }
        out
    }

    fn palette(image: &Image, threads: usize) -> Indexed {
        to_palette(image, 256, threads, &GO).unwrap()
    }

    /// The mean error, plain and of the means of 8 x 8 pixels.
    fn errors(src: &[u8], got: &Indexed, w: usize) -> (f64, f64) {
        let h = src.len() / 3 / w;
        let (mut plain, mut blocks) = (0f64, vec![0i64; w.div_ceil(8) * h.div_ceil(8) * 3]);
        for (i, (p, &q)) in src.chunks_exact(3).zip(&got.pixels).enumerate() {
            for c in 0..3 {
                let d = got.palette[q as usize][c] as i64 - p[c] as i64;
                plain += d.abs() as f64;
                blocks[(i / w / 8 * w.div_ceil(8) + i % w / 8) * 3 + c] += d;
            }
        }
        let n = src.len() as f64;
        (plain / n, blocks.iter().map(|d| d.abs() as f64).sum::<f64>() / n)
    }

    #[test]
    fn up_to_256_colours_stay_as_they_are() {
        // Each colour once and more, in an order of its own.
        let all: Vec<[u8; 3]> = (0..256u32).map(|i| [(i * 37) as u8, (i * 91 >> 3) as u8, (i ^ 85) as u8]).collect();
        for n in [1, 2, 3, 17, 255, 256] {
            let data: Vec<u8> = (0..4096).flat_map(|i| all[i * i % 8191 % n]).chain(all[..n].iter().flatten().copied()).collect();
            let image = Image::of(plain(&data, 1)).unwrap();
            let got = palette(&image, 3);
            assert_eq!((got.palette.len(), got.clear), (n, None));
            assert!(got.pixels.iter().zip(data.chunks(3)).all(|(&i, p)| got.palette[i as usize] == p));
        }
        // One more, and it is no longer exact, but never more than 256.
        let data: Vec<u8> = (0..=256u32).flat_map(|i| [i as u8, (i >> 4) as u8, (i >> 8) as u8 * 9]).collect();
        let got = palette(&Image::of(plain(&data, 257)).unwrap(), 1);
        assert!(got.palette.len() <= 256);
        assert!(errors(&data, &got, 257).0 < 0.5);
    }

    #[test]
    fn the_same_for_every_number_of_threads() {
        for (w, h) in [(701, 503), (1, 900), (900, 1), (63, 65), (64, 16), (2000, 1100)] {
            let data = photo(w, h);
            let image = Image::of(plain(&data, w)).unwrap();
            let one = palette(&image, 1);
            for threads in [2, 7, 32] {
                assert!(one == palette(&image, threads), "{w} x {h}, {threads} threads");
            }
            let (plain, far) = errors(&data, &one, w);
            assert!(plain < 4.0 && far < 1.0, "{w} x {h}: {plain} {far}");
        }
    }

    /// Every hue, from white to pure in the upper half and from there to black.
    /// The strongest colours lie on the edges of what there is.
    #[test]
    fn strong_colours_stay_strong() {
        let (w, h) = (600, 400);
        let mut data = Vec::with_capacity(w * h * 3);
        for y in 0..h {
            let (tint, light) = ((y as f32 / 200.0).min(1.0), (2.0 - y as f32 / 200.0).min(1.0));
            for x in 0..w {
                let hue = x as f32 / 100.0;
                data.extend([5.0, 3.0, 1.0].map(|c| {
                    let k = (c + hue) % 6.0;
                    (255.0 * light * (1.0 - tint * k.min(4.0 - k).clamp(0.0, 1.0)) + 0.5) as u8
                }));
            }
        }
        let got = palette(&Image::of(plain(&data, w)).unwrap(), 4);
        let (plain, far) = errors(&data, &got, w);
        assert!(plain < 9.0 && far < 1.5, "{plain} {far}");
        // The spread colours still have the mean they had, and are still colours.
        let roots = WEIGHTS.map(|w| (w as f32).sqrt());
        let before: Vec<Point> = data.chunks_exact(300).map(|p| Point { c: [0, 1, 2].map(|c| p[c] as f32 * roots[c]), n: 1.0, of: 0 }).collect();
        let mut after = before.clone();
        spread(&mut after, 20.0, 2.0, roots).ok().unwrap();
        let (one, other) = after.split_at(before.len());
        for ((p, a), b) in before.iter().zip(one).zip(other) {
            for c in 0..3 {
                assert!((a.c[c] + b.c[c] - 2.0 * p.c[c]).abs() < 0.01, "{:?} {:?} {:?}", p.c, a.c, b.c);
                assert!(a.c[c].min(b.c[c]) > -0.01 && a.c[c].max(b.c[c]) < 255.0 * roots[c] + 0.01, "{:?} {:?}", a.c, b.c);
            }
        }
        assert!(one.iter().zip(&before).any(|(a, p)| a.c != p.c));
    }

    /// The tasks end in any order, the more so when the one that is told takes
    /// its time; each time it is told more, and all at the end.
    #[test]
    fn the_rows_done_only_rise() {
        let ramp: Vec<u8> = (0..256 * 1001).flat_map(|i| [i as u8; 3]).collect();
        for (data, w) in [(ramp, 256), (photo(300, 1001), 300)] {
            let image = Image::of(plain(&data, w)).unwrap();
            let mut counted = Counted::default();
            counted.add(&image, 4, &GO).unwrap();
            let palette = counted.choose(256, 4, &GO).unwrap();
            let told = Mutex::new(Vec::new());
            let tell = |rows: u32| {
                if rows / 16 % 2 == 1 {
                    std::thread::sleep(Duration::from_millis(1));
                }
                lock(&told).push(rows);
            };
            palette.draw(&image, 8, &GO, &tell).unwrap();
            let told = told.into_inner().unwrap();
            assert!(told.windows(2).all(|t| t[0] < t[1]) && told.last() == Some(&1001) && told.len() == 63, "{told:?}");
        }
    }

    #[test]
    fn a_flat_part_keeps_its_colour() {
        let data = photo(800, 600);
        let got = palette(&Image::of(plain(&data, 800)).unwrap(), 4);
        // (Not the edge, where the neighbours' errors arrive.)
        for y in 0..140 {
            for x in 620..800 {
                assert_eq!(got.palette[got.pixels[y * 800 + x] as usize], [200, 40, 30], "{x}, {y}");
            }
        }
    }

    #[test]
    fn the_nearest_colour_is_the_nearest() {
        let data = photo(400, 300);
        let mut counted = Counted::default();
        counted.add(&Image::of(plain(&data, 400)).unwrap(), 2, &GO).unwrap();
        let palette = counted.choose(256, 2, &GO).unwrap();
        let Near::Grid(near) = &palette.near else { panic!("a picture of many colours") };
        let far = |c: [i32; 3], p: [u8; 3]| (0..3).map(|k| (c[k] - p[k] as i32).pow(2) * WEIGHTS[k]).sum::<i32>();
        for i in 0..60_000u32 {
            let c = colour(i.wrapping_mul(0x9E37_79B1) >> 8).map(i32::from);
            let least = palette.colours.iter().map(|&p| far(c, p)).min().unwrap();
            assert_eq!(far(c, palette.colours[near.find(c) as usize]), least, "{c:?}");
        }
    }

    /// `photo` with holes, and values in them that must not count.
    pub fn holes(w: usize, h: usize, few: bool) -> Picture {
        let mut samples = Vec::new();
        for (i, p) in photo(w, h).chunks_exact(3).enumerate() {
            let a = [255, 128, 127, 0][(i / 5 + i / w / 7) % 4];
            let c = if few { [p[0] & 0xC0, p[1] & 0xC0, 7] } else { [p[0], p[1], p[2]] };
            samples.extend(if a < 128 { [255, 0, i as u8, a] } else { [c[0], c[1], c[2], a] });
        }
        Picture { width: w as u32, height: h as u32, alpha: true, samples: Samples::U8(samples) }
    }

    #[test]
    fn nothing_drawn_has_a_number_of_its_own() {
        for few in [true, false] {
            let p = holes(501, 303, few);
            let Samples::U8(samples) = &p.samples else { unreachable!() };
            let image = Image::of(Pixels::Rich(&p)).unwrap();
            let got = palette(&image, 1);
            assert!(got == palette(&image, 7));
            let clear = got.clear.unwrap();
            assert!(got.palette.len() == clear as usize && few == (clear < 17), "{clear}");
            for (&i, p) in got.pixels.iter().zip(samples.chunks_exact(4)) {
                assert_eq!(i == clear, p[3] < 128);
                assert!(!few || i == clear || got.palette[i as usize] == p[..3]);
            }
            // What isn't drawn leaves no trace in the palette.
            assert!(got.palette.iter().all(|c| c[0] < 240 || c[1] > 0));
        }
        let nothing = Picture { width: 3, height: 2, alpha: true, samples: Samples::U8(vec![0; 24]) };
        let got = palette(&Image::of(Pixels::Rich(&nothing)).unwrap(), 2);
        assert_eq!((got.palette.len(), got.clear, got.pixels), (1, Some(1), vec![1; 6]));
    }

    #[test]
    fn several_pictures_share_one_palette() {
        // Few colours each, then too many together, then many in one.
        let red: Vec<u8> = (0..30_000u32).flat_map(|i| [(i % 200) as u8 + 50, (i / 200) as u8, 0]).collect();
        let blue: Vec<u8> = (0..30_000u32).flat_map(|i| [0, (i / 200) as u8, (i % 200) as u8 + 50]).collect();
        let many = photo(300, 100);
        let images = [&red, &blue, &many].map(|d| Image::of(plain(d, 300)).unwrap());
        let all = |threads| {
            let mut counted = Counted::default();
            for image in &images {
                counted.add(image, threads, &GO).unwrap();
            }
            let palette = counted.choose(256, threads, &GO).unwrap();
            let drawn: Vec<Vec<u8>> = images.iter().map(|i| palette.draw(i, threads, &GO, &|_| ()).unwrap()).collect();
            (palette.colours, drawn)
        };
        let (colours, drawn) = all(1);
        assert!((colours.clone(), drawn.clone()) == all(5));
        for (src, pixels) in [&red, &blue, &many].into_iter().zip(drawn) {
            let (plain, far) = errors(src, &Indexed { palette: colours.clone(), clear: None, pixels }, 300);
            assert!(plain < 9.0 && far < 2.5, "{plain} {far}");
        }
    }

    #[test]
    fn cancel_stops_it() {
        let data = photo(600, 400);
        let image = Image::of(plain(&data, 600)).unwrap();
        for threads in [1, 6] {
            assert!(matches!(to_palette(&image, 256, threads, &AtomicI32::new(1)), Err(Refusal::Cancelled)));
        }
    }
}
