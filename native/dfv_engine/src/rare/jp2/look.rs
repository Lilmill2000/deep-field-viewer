//! From the rows of a tile's components to the frame's 8-bit RGB: the colour
//! transform undone (T.800, annex G), then palette, luminance and inks,
//! transparency, in one go for a row, so that nothing but the frame holds a
//! whole picture. Or to the rows of a rich picture: with the transparency, and
//! 16 bits a sample where the file has more than 8.
//!
//! The rules are Python's (`_codec_jp2`, formats.py:599-624, and `to_rgb8`)
//! where imagecodecs reads the file: colour differences are known by their
//! being subsampled, whatever the file says of its colours. It refuses other
//! subsamplings than 4:2:0 and 4:2:2 (Pillow reads those then), channels that
//! differ in depth, and signs in less than 8 or 16 bits; such a file is shown
//! as it is meant.

use std::sync::{LazyLock, OnceLock};

use super::boxes::{Sampling, Said, Size, Source, Space};
use super::tile::{Component, Line, Lines, Plane, Work};
use super::wave::zeroes;
use crate::error::Error;
use crate::messages;
use crate::rare::tone::srgb_curve;
use crate::rich::change::{divided, woven};
use crate::PAGE;

/// What a channel's numbers become: 8-bit samples, or, before inks or colour
/// differences are worked out, numbers of the picture's own depth.
enum Ink {
    /// The top bits.
    Shift(u32),
    Table(Vec<u16>),
}

struct Channel {
    comp: usize,
    ink: Ink,
}

/// How a strip or tile of a TIFF is wanted (P6-F6): its components' numbers as
/// they are, together for every pixel.
#[derive(Clone, Copy, Debug)]
pub struct Raw {
    /// Bytes a sample, 1 or 2.
    pub size: usize,
    /// The samples have a sign.
    pub signed: bool,
    /// Three of them are luminance and colour differences, unless the tiles say
    /// that they were transformed; red, green and blue are wanted.
    pub ycc: bool,
}

/// How the picture's components become its colours.
pub struct Look {
    pub width: u32,
    pub height: u32,
    /// The grid of the finest components, and where the picture begins on it.
    step: (u32, u32),
    comps: Vec<Sampling>,
    /// The components that are shown.
    pub needed: Vec<bool>,
    space: Space,
    colours: Vec<Channel>,
    alpha: Option<Channel>,
    premultiplied: bool,
    /// CIELab: of L*, a* and b* the least, and what a step of a sample adds.
    lab: [(f32, f32); 3],
    /// The component that may be transparency: a bare codestream can't say. A
    /// plane of nothing but zeros is not.
    pub maybe_alpha: Option<usize>,
    /// The samples are numbers of a palette's colours.
    pub indexed: bool,
    /// Bits a sample, as the status line shows them.
    pub bits: u8,
    /// Some that are shown have more than 8.
    deep: bool,
    /// Of what it is to become a sample has 16 bits, not 8.
    wide: bool,
    /// No colours are made of the samples.
    pub raw: Option<Raw>,
}

/// `to_rgb8`'s display byte for a number of `bits` bits (at most 16), counted
/// from 0 on: the top bits, but for few bits, and for `signed` ones.
fn display(v: u32, bits: u32, signed: bool) -> u16 {
    let most = (1u32 << bits) - 1;
    if bits < 8 || signed {
        (v.min(most) * 255 / most) as u16
    } else {
        (v.min(most) >> (bits - 8)) as u16
    }
}

/// The same in 16 bits, 0 to 65,535.
fn wide(v: u32, bits: u32) -> u16 {
    let most = (1u32 << bits) - 1;
    ((v.min(most) as u64 * 65535 + most as u64 / 2) / most as u64) as u16
}

/// `wide` or `display`.
#[inline(always)]
fn made(v: u32, bits: u32, signed: bool, in_16: bool) -> u16 {
    if in_16 { wide(v, bits) } else { display(v, bits, signed) }
}

/// Whether three components are luminance and colour differences, by their
/// grids: nobody halves red or blue, and a bare codestream has no place to say so.
fn differences([a, b, c]: [&Sampling; 3]) -> bool {
    [b, c].iter().all(|c| c.dx >= a.dx && c.dy >= a.dy && (c.dx, c.dy) != (a.dx, a.dy))
}

impl Look {
    /// `rich`: for a picture with all it has, not for the frame.
    pub fn new(said: &Said, rich: bool) -> Look {
        let (size, boxes) = (&said.size, &said.boxes);
        // The channels: the components, or what the palette makes of them.
        let mut sources: Vec<Source> = match &boxes.palette {
            Some(p) => boxes.channels.clone().into_iter().filter(|s| s.0 < size.comps.len() && s.1.is_none_or(|c| c < p.columns.len())).collect(),
            None => (0..size.comps.len()).map(|c| (c, None)).collect(),
        };
        if sources.is_empty() {
            sources = vec![(0, None)];
        }
        let count = sources.len();
        let mut space = boxes.space;
        let fits = match space {
            Space::Unsaid => false,
            Space::Grey => true,
            Space::Rgb | Space::Ycc | Space::Lab => count >= 3,
            Space::Cmyk => count >= 4,
        };
        if !fits {
            space = if count < 3 { Space::Grey } else { Space::Rgb };
        }
        let colours = match space {
            Space::Grey => 1,
            Space::Cmyk => 4,
            _ => 3,
        };
        let depth = |s: Source| match (s.1, &boxes.palette) {
            (Some(c), Some(p)) => p.columns[c].0,
            _ => size.comps[s.0],
        };
        // Which channel is which: as they come, or as the file defines them.
        let mut picked: Vec<usize> = (0..colours).collect();
        let (mut alpha, mut premultiplied, mut maybe) = (None, false, false);
        match &boxes.definitions {
            Some(list) => {
                for &[channel, what, whole] in list {
                    match (what, whole as usize) {
                        (0, k) if (1..=colours).contains(&k) && (channel as usize) < count => picked[k - 1] = channel as usize,
                        // (2: the colours are multiplied by it already.)
                        (1 | 2, 0) if alpha.is_none() && (channel as usize) < count => {
                            (alpha, premultiplied) = (Some(channel as usize), what == 2);
                        }
                        _ => {}
                    }
                }
                alpha = alpha.filter(|a| !picked.contains(a));
            }
            None if boxes.stream.start == 0 && count == colours + 1 && space != Space::Cmyk => (alpha, maybe) = (Some(colours), true),
            None => {}
        }
        if space == Space::Rgb && differences([0, 1, 2].map(|i| &size.comps[sources[picked[i]].0])) {
            space = Space::Ycc;
        }
        let plain = matches!(space, Space::Grey | Space::Rgb);
        // Inks and colour differences are worked out in the first channel's depth.
        let bits = depth(sources[picked[0]]).precision.min(16);
        let deep = picked.iter().chain(&alpha).any(|&i| depth(sources[i]).precision > 8);
        let in_16 = rich && deep;
        let channel = |i: usize, plain: bool| {
            let source = sources[i];
            let own = depth(source);
            let own_bits = own.precision.min(16);
            let shown = |v: u32| {
                if plain {
                    made(v, own_bits, own.signed, in_16)
                } else if own_bits == bits {
                    v as u16
                } else {
                    (v as u64 * ((1u64 << bits) - 1) / ((1u64 << own_bits) - 1)) as u16
                }
            };
            let ink = match (source.1, &boxes.palette) {
                (Some(c), Some(p)) => {
                    let flip = if own.signed { 1u32 << (own.precision - 1) } else { 0 };
                    let entry = |v: &u32| shown((v ^ flip) >> (own.precision - own_bits));
                    Ink::Table(p.columns[c].1.iter().map(entry).collect())
                }
                _ if plain && own_bits >= 8 && !own.signed && !in_16 => Ink::Shift(own_bits - 8),
                _ if if plain { own_bits == 16 && in_16 } else { own_bits == bits } => Ink::Shift(0),
                _ => Ink::Table((0..1u32 << own_bits).map(shown).collect()),
            };
            Channel { comp: source.0, ink }
        };
        let mut lab = [(0.0, 0.0); 3];
        if space == Space::Lab {
            // (T.801, M.11.7.4: a sample's range and offset, or the usual ones.)
            let half = |i: usize, down: u32| 2f64.powi(depth(sources[picked[i]]).precision as i32 - down as i32);
            let usual = || [(100.0, 0.0), (170.0, half(1, 1)), (200.0, half(2, 2) + half(2, 3))];
            let ranges = boxes.lab.map_or_else(usual, |v| [0, 2, 4].map(|i| (v[i] as f64, v[i + 1] as f64)));
            for (i, (range, offset)) in ranges.into_iter().enumerate() {
                let most = 2f64.powi(depth(sources[picked[i]]).precision as i32) - 1.0;
                lab[i] = ((-range * offset / most) as f32, (range / ((1u32 << bits) - 1) as f64) as f32);
            }
        }
        let colours: Vec<Channel> = picked.iter().map(|&i| channel(i, plain)).collect();
        let alpha = alpha.map(|i| channel(i, true));
        let mut needed = vec![false; size.comps.len()];
        for c in colours.iter().chain(&alpha) {
            needed[c.comp] = true;
        }
        let finest = |of: fn(&Sampling) -> u32| size.comps.iter().zip(&needed).filter(|n| *n.1).map(|n| of(n.0)).min().unwrap_or(1);
        let step = (finest(|c| c.dx), finest(|c| c.dy));
        let along = |from: u32, to: u32, step: u32| to.div_ceil(step) - from.div_ceil(step);
        Look {
            width: along(size.x0, size.x1, step.0),
            height: along(size.y0, size.y1, step.1),
            step,
            comps: size.comps.clone(),
            needed,
            space,
            maybe_alpha: alpha.as_ref().filter(|_| maybe).map(|a| a.comp),
            colours,
            alpha,
            premultiplied,
            lab,
            indexed: boxes.palette.is_some(),
            bits: bits as u8,
            deep,
            wide: in_16,
            raw: None,
        }
    }

    /// What a picture of it can have beyond the frame's 8-bit RGB: its
    /// transparency, and bits a sample.
    pub fn more(&self) -> Option<(bool, u8)> {
        (self.alpha() || self.deep).then_some((self.alpha(), if self.deep { 16 } else { 8 }))
    }

    /// All the components of a picture as they are.
    pub fn raw(size: &Size, raw: Raw) -> Look {
        let finest = |of: fn(&Sampling) -> u32| size.comps.iter().map(of).min().unwrap_or(1);
        let step = (finest(|c| c.dx), finest(|c| c.dy));
        let along = |from: u32, to: u32, step: u32| to.div_ceil(step) - from.div_ceil(step);
        Look {
            width: along(size.x0, size.x1, step.0),
            height: along(size.y0, size.y1, step.1),
            step,
            comps: size.comps.clone(),
            needed: vec![true; size.comps.len()],
            space: Space::Unsaid,
            maybe_alpha: None,
            colours: Vec::new(),
            alpha: None,
            premultiplied: false,
            lab: [(0.0, 0.0); 3],
            indexed: true, // (No small look at it first.)
            bits: size.comps[0].precision.min(16) as u8,
            deep: false,
            wide: false,
            raw: Some(raw),
        }
    }

    /// Where row `y` of a picture that begins at `from` lies on the reference grid.
    pub fn on_grid(&self, from: u32, y: usize) -> i64 {
        (from.div_ceil(self.step.1) as i64 + y as i64) * self.step.1 as i64
    }

    /// Bytes a pixel of the frame.
    pub fn pixel(&self) -> usize {
        self.raw.map_or(3, |raw| raw.size * self.comps.len())
    }

    pub fn grey(&self) -> bool {
        self.space == Space::Grey
    }

    /// Whether a profile speaks of the frame's numbers: they are red, green
    /// and blue (or grey), or the file's colour differences made into these.
    pub fn profiled(&self) -> bool {
        matches!(self.space, Space::Grey | Space::Rgb | Space::Ycc)
    }

    pub fn precisions(&self) -> Vec<u32> {
        self.comps.iter().map(|c| c.precision).collect()
    }

    /// Whether it says that it can be seen through.
    pub fn alpha(&self) -> bool {
        self.alpha.is_some()
    }

    /// The components with a sample for several pixels where those pixels are
    /// not all in the sample's tile: the tiles don't begin at a sample, or the
    /// picture begins after its tile's last one.
    pub fn astride(&self, size: &Size) -> Vec<usize> {
        // (The ends of tiles inside the picture; they repeat after `step`.)
        let split = |own: u32, tile: u32, from: u32, to: u32, step: u32| {
            let (step, first) = (step as u64, from.div_ceil(step) as u64 * step as u64);
            let ends = (1..=step).map(|k| own as u64 + k * tile as u64);
            ends.take_while(|&end| end < to as u64).any(|end| end % step != 0 || end <= first)
        };
        let across = |c: &Sampling| c.dx != self.step.0 && split(size.tile_x0, size.tile_w, size.x0, size.x1, c.dx);
        let down = |c: &Sampling| c.dy != self.step.1 && split(size.tile_y0, size.tile_h, size.y0, size.y1, c.dy);
        let has_samples = |c: &Sampling| c.grid(size)[2..].iter().all(|&v| v > 0);
        let list = self.comps.iter().enumerate().filter(|(i, c)| self.needed[*i] && (across(c) || down(c)) && has_samples(c));
        list.map(|(i, _)| i).collect()
    }

    /// The transparency is none after all.
    pub fn no_alpha(&mut self) {
        if let Some(a) = self.maybe_alpha {
            self.needed[a] = false;
        }
        (self.alpha, self.maybe_alpha) = (None, None);
    }

    /// The rectangle a tile covers of the picture made `1 / 2^reduce` of its
    /// size: x0, y0, x1, y1.
    pub fn place(&self, tile: [i32; 4], from: (u32, u32), reduce: usize) -> [usize; 4] {
        let at = |v: u32, step: u32| (v.div_ceil(step) as u64).div_ceil(1 << reduce);
        let (left, top) = (at(from.0, self.step.0), at(from.1, self.step.1));
        let x = |v: i32| at(v.max(0) as u32, self.step.0).saturating_sub(left) as usize;
        let y = |v: i32| at(v.max(0) as u32, self.step.1).saturating_sub(top) as usize;
        [x(tile[0]), y(tile[1]), x(tile[2]), y(tile[3])]
    }
}

fn no_memory() -> Error {
    Error::memory(messages::NO_MEMORY_TO_READ)
}

/// A component of the whole picture, brought to whole numbers.
pub struct Far {
    /// On its own grid.
    x0: i64,
    y0: i64,
    w: usize,
    h: usize,
    samples: Vec<u16>,
    offset: i32,
    precision: u32,
}

impl Far {
    pub fn new(sampling: &Sampling, size: &Size) -> Result<Far, Error> {
        let [x0, y0, w, h] = sampling.grid(size);
        let (offset, precision) = offset_and_precision(*sampling);
        let mut samples = zeroes::<u16>(w as usize * h as usize).ok_or_else(no_memory)?;
        // (No colour, where a tile is missing.)
        samples.fill((offset >> precision.saturating_sub(16)) as u16);
        Ok(Far { x0: x0 as i64, y0: y0 as i64, w: w as usize, h: h as usize, samples, offset, precision })
    }

    /// A tile's part of it, which is put together already.
    pub fn take(&mut self, c: &Component) -> Result<(), Error> {
        let resolution = c.resolutions() - 1;
        let ([x0, y0, ..], (w, h)) = (c.corners(resolution), c.size(resolution));
        if w == 0 || h == 0 {
            return Ok(());
        }
        let mut lines = c.lines(resolution, 0)?;
        let (x, y) = ((x0 as i64 - self.x0) as usize, (y0 as i64 - self.y0) as usize);
        for row in self.samples.chunks_exact_mut(self.w).skip(y).take(h) {
            whole(lines.next(), self.offset, self.precision, &mut row[x..x + w]);
        }
        Ok(())
    }
}

/// Where a component's rows come from.
enum Origin<'a> {
    Tile(Lines<'a>),
    /// And the first of its columns that the tile looks at.
    Far(&'a Far, usize),
}

/// A component's rows, brought to whole numbers from 0 on, at most 16 bits.
struct Hand<'a> {
    lines: Origin<'a>,
    /// Its own row that lies in `row`, counted from its top.
    at: usize,
    row: Vec<u16>,
    height: usize,
    /// Of every pixel its sample, when it has less of them than the picture.
    columns: Option<Vec<u32>>,
    /// Of row `y` of its grid, its row counted from its top.
    top: i64,
    wide: Vec<u16>,
    offset: i32,
    precision: u32,
}

/// A component's row for the picture's row `y`: every `from`-th row of the
/// reference grid is one of the picture, every `to`-th one of the component,
/// whose rows begin at `top` and are `height`.
fn row_for(y: i64, from: u32, to: u32, top: i64, height: usize) -> usize {
    ((y * from as i64).div_euclid(to as i64) - top).clamp(0, height as i64 - 1) as usize
}

impl Hand<'_> {
    fn wanted(&self, y: i64, from: u32, to: u32) -> usize {
        row_for(y, from, to, self.top, self.height)
    }

    /// Its row `wanted`, no earlier than the last one.
    #[inline(always)]
    fn go_to(&mut self, wanted: usize) {
        match &mut self.lines {
            Origin::Tile(lines) => {
                while self.at != wanted {
                    whole(lines.next(), self.offset, self.precision, &mut self.row);
                    self.at = self.at.wrapping_add(1);
                }
            }
            Origin::Far(far, x) => {
                if self.at != wanted {
                    let (from, n) = (wanted * far.w + *x, self.row.len());
                    self.row.copy_from_slice(&far.samples[from..from + n]);
                    self.at = wanted;
                }
            }
        }
    }
}

/// A sample of no colour, for a tile that has none of a component.
static NOTHING: LazyLock<Plane> = LazyLock::new(|| Plane::Small(vec![0]));

/// Paints rows of one tile, top to bottom.
pub struct Brush<'a> {
    look: &'a Look,
    hands: Vec<Option<Hand<'a>>>,
    /// The first three components' colour transform is to be undone.
    mixed: bool,
    /// The picture's row that is painted next, on its grid.
    y: i64,
    width: usize,
    inks: [Vec<u16>; 5],
}

impl<'a> Brush<'a> {
    /// `far`: the components that are not the tile's own; `first`: the row to
    /// begin with, counted from the tile's top.
    pub fn new(look: &'a Look, work: &'a Work, far: &'a [Option<Far>], reduce: usize, first: usize) -> Result<Brush<'a>, Error> {
        let tile = work.corners();
        let on_grid = |v: i32, step: u32| ((v.max(0) as u32).div_ceil(step) as u64).div_ceil(1 << reduce) as i64;
        let (x0, x1) = (on_grid(tile[0], look.step.0), on_grid(tile[2], look.step.0));
        let y = on_grid(tile[1], look.step.1) + first as i64;
        let width = (x1 - x0).max(0) as usize;
        let mut hands = Vec::with_capacity(work.comps.len());
        for (i, (c, sampling)) in work.comps.iter().zip(&look.comps).enumerate() {
            // Of column `x` of the picture, the component's own.
            let own = |x: i64| (x * look.step.0 as i64).div_euclid(sampling.dx as i64);
            let (offset, precision) = offset_and_precision(*sampling);
            let hand = |lines: Origin<'a>, w: usize, height: usize, columns: Option<Vec<u32>>, top: i64, at: usize| -> Result<Hand<'a>, Error> {
                let wide = if columns.is_some() { width } else { 0 };
                let (row, wide) = (zeroes(w).ok_or_else(no_memory)?, zeroes(wide).ok_or_else(no_memory)?);
                Ok(Hand { lines, at, row, height, columns, top, wide, offset, precision })
            };
            if let Some(Some(far)) = far.get(i) {
                let of = |x: i64| (own(x) - far.x0).clamp(0, far.w as i64 - 1) as usize;
                let (from, to) = (of(x0), of(x1 - 1) + 1);
                let columns = (x0..x1).map(|x| (of(x) - from) as u32).collect();
                hands.push(Some(hand(Origin::Far(far, from), to - from, far.h, Some(columns), far.y0, usize::MAX)?));
                continue;
            }
            if c.idle {
                hands.push(None);
                continue;
            }
            let resolution = c.resolutions().checked_sub(1 + reduce).ok_or_else(|| Error::internal("a tile has too few resolutions"))?;
            let (w, h) = c.size(resolution);
            if w == 0 || h == 0 {
                let lines = Origin::Tile(Lines::Plain { plane: &NOTHING, w: 1, y: 0 });
                hands.push(Some(hand(lines, 1, 1, Some(vec![0; width]), 0, usize::MAX)?));
                continue;
            }
            let corners = c.corners(resolution);
            let columns = (sampling.dx != look.step.0 || w != width)
                .then(|| (x0..x1).map(|x| (own(x) - corners[0] as i64).clamp(0, w as i64 - 1) as u32).collect());
            let from = row_for(y, look.step.1, sampling.dy, corners[1] as i64, h);
            let lines = Origin::Tile(c.lines(resolution, from)?);
            hands.push(Some(hand(lines, w, h, columns, corners[1] as i64, from.wrapping_sub(1))?));
        }
        let row = |used: bool| zeroes::<u16>(if used { width } else { 0 }).ok_or_else(no_memory);
        let n = if look.raw.is_some_and(|raw| raw.ycc) { 3 } else { look.colours.len() };
        let inks = [row(true)?, row(n > 1)?, row(n > 1)?, row(n > 3)?, row(look.alpha.is_some())?];
        Ok(Brush { look, hands, mixed: work.is_mixed(), y, width, inks })
    }

    /// The next row, into `out` (`Look::pixel` bytes a pixel; `rich`: as many as a
    /// rich picture of it has). Whether something of it can be seen through.
    pub fn paint(&mut self, out: &mut [u8], rich: bool) -> bool {
        #[cfg(target_arch = "x86_64")]
        if dfv_core::api::cpu_level() >= 3 {
            // SAFETY: the CPU has AVX2.
            return unsafe { self.paint_avx2(out, rich) };
        }
        self.paint_any(out, rich)
    }

    /// The same, compiled for AVX2.
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    unsafe fn paint_avx2(&mut self, out: &mut [u8], rich: bool) -> bool {
        self.paint_any(out, rich)
    }

    /// Every component's row for the next row of the picture.
    #[inline(always)]
    fn go_on(&mut self) {
        let y = self.y;
        self.y += 1;
        let step = self.look.step.1;
        if self.mixed {
            if let [Some(a), Some(b), Some(c), ..] = &mut self.hands[..] {
                let wanted = a.wanted(y, step, self.look.comps[0].dy);
                while a.at != wanted {
                    unmix([a, b, c]);
                    a.at = a.at.wrapping_add(1);
                }
                (b.at, c.at) = (wanted, wanted);
            }
        }
        for (i, hand) in self.hands.iter_mut().enumerate() {
            let Some(hand) = hand else { continue };
            hand.go_to(hand.wanted(y, step, self.look.comps[i].dy));
            if let Some(columns) = &hand.columns {
                hand.wide.iter_mut().zip(columns).for_each(|(o, &x)| *o = hand.row[x as usize]);
            }
        }
    }

    /// The next row's samples as they are.
    #[inline(always)]
    fn samples(&mut self, raw: Raw, out: &mut [u8]) {
        self.go_on();
        let (look, w) = (self.look, self.width);
        let n = self.hands.len();
        let differences = raw.ycc && !self.mixed && n >= 3;
        if differences {
            for (ink, hand) in self.inks.iter_mut().zip(self.hands.iter().take(3).flatten()) {
                ink[..w].copy_from_slice(&if hand.columns.is_some() { &hand.wide } else { &hand.row }[..w]);
            }
            let ([a, b, c, ..], most) = (&mut self.inks, ((1u32 << look.bits) - 1) as f32);
            let none = (1u32 << (look.bits - 1)) as f32;
            for ((y, cb), cr) in a.iter_mut().zip(b).zip(c) {
                let (l, u, v) = (*y as f32, *cb as f32 - none, *cr as f32 - none);
                let rgb = [l + 1.402 * v, l - 0.344136 * u - 0.714136 * v, l + 1.772 * u];
                [*y, *cb, *cr] = rgb.map(|v| (v.clamp(0.0, most) + 0.5) as u16);
            }
        }
        for (i, hand) in self.hands.iter().enumerate() {
            let Some(hand) = hand else { continue };
            let row = match &hand.columns {
                _ if differences && i < 3 => &self.inks[i][..w],
                Some(_) => &hand.wide[..w],
                None => &hand.row[..w],
            };
            // (They are counted from 0 on.)
            let least = if raw.signed { 1u16 << (hand.precision.clamp(1, 16) - 1) } else { 0 };
            if raw.size == 1 {
                out[i..].iter_mut().step_by(n).zip(row).for_each(|(o, &v)| *o = v.wrapping_sub(least) as u8);
            } else {
                out.chunks_exact_mut(2 * n).zip(row).for_each(|(o, &v)| o[2 * i..2 * i + 2].copy_from_slice(&v.wrapping_sub(least).to_le_bytes()));
            }
        }
    }

    #[inline(always)]
    fn paint_any(&mut self, out: &mut [u8], rich: bool) -> bool {
        if let Some(raw) = self.look.raw {
            self.samples(raw, out);
            return false;
        }
        self.go_on();
        let (look, hands, w) = (self.look, &self.hands, self.width);
        let row_of = |c: &Channel| match &hands[c.comp] {
            Some(h) if h.columns.is_some() => &h.wide[..w],
            Some(h) => &h.row[..w],
            None => &[],
        };
        // The commonest pictures need no more than their top bits taken.
        if let (Space::Rgb | Space::Grey, None, false) = (look.space, &look.alpha, rich) {
            let shift = |c: &Channel| if let Ink::Shift(s) = c.ink { Some(s) } else { None };
            let shifts: Option<Vec<u32>> = look.colours.iter().map(shift).collect();
            let rows = match (shifts.as_deref(), &look.colours[..]) {
                (Some(&[r, g, b]), [rc, gc, bc]) if r == g && g == b => Some(([row_of(rc), row_of(gc), row_of(bc)], r)),
                (Some(&[s]), [c]) => Some(([row_of(c); 3], s)),
                _ => None,
            };
            if let Some((rows, shift)) = rows {
                pack(rows, shift, out);
                return false;
            }
        }
        for (c, ink) in look.colours.iter().chain(&look.alpha).zip(slots(look.colours.len())) {
            let (from, to) = (row_of(c), &mut self.inks[ink][..w]);
            match &c.ink {
                Ink::Shift(s) => to.iter_mut().zip(from).for_each(|(o, v)| *o = v >> s),
                Ink::Table(t) => to.iter_mut().zip(from).for_each(|(o, &v)| *o = t[(v as usize).min(t.len() - 1)]),
            }
        }
        let [a, b, c, k, cover] = &mut self.inks;
        let bits = look.bits as u32;
        match look.space {
            Space::Ycc => from_ycc([a, b, c], bits, look.wide),
            Space::Cmyk => from_inks([a, b, c], k, bits, look.wide),
            Space::Lab => from_lab([a, b, c], look.lab, look.wide),
            _ => {}
        }
        let whole = if look.wide { u16::MAX } else { 255 };
        let through = cover.iter().fold(false, |any, &a| any | (a < whole));
        if through && (!rich || look.premultiplied) {
            for (ink, page) in [&mut *a, &mut *b, &mut *c].into_iter().zip(PAGE) {
                if rich {
                    divided(ink, cover, whole);
                } else {
                    on_page(ink, cover, page, look.premultiplied);
                }
            }
        }
        let rows = if look.colours.len() == 1 { [&a[..]; 3] } else { [&a[..], &b[..], &c[..]] };
        if rich {
            woven(rows, look.alpha.is_some().then_some(&cover[..]), look.wide, out);
        } else {
            pack(rows, 0, out);
        }
        through
    }
}

/// Whether any sample of a component is not 0, made `1 / 2^reduce` of its
/// size, its colours not transformed.
pub fn any(work: &Work, component: usize, sampling: Sampling, reduce: usize) -> Result<bool, Error> {
    let c = &work.comps[component];
    let resolution = c.resolutions() - 1 - reduce;
    let (w, h) = c.size(resolution);
    if w == 0 || h == 0 {
        return Ok(false);
    }
    let mut row = zeroes::<u16>(w).ok_or_else(no_memory)?;
    let mut lines = c.lines(resolution, 0)?;
    let (offset, precision) = offset_and_precision(sampling);
    Ok((0..h).any(|_| {
        whole(lines.next(), offset, precision, &mut row);
        row.iter().any(|&v| v != 0)
    }))
}

/// What a sample is raised by, to count from 0 on, and its bits.
fn offset_and_precision(sampling: Sampling) -> (i32, u32) {
    (1i32 << (sampling.precision.clamp(1, 31) - 1), sampling.precision.min(31))
}

/// Where the colours' and the transparency's inks go.
fn slots(colours: usize) -> impl Iterator<Item = usize> {
    (0..colours).chain([4])
}

/// 1.5 * 2^23: added to a float well below it, its lowest bits are the float
/// rounded to a whole number, the even one at a half, as `lrintf` does.
const ROUND: f32 = 12_582_912.0;

/// The nearest whole number of a float that is no larger than 2^22.
#[inline(always)]
fn nearest(v: f32) -> i32 {
    (v + ROUND).to_bits() as i32 - ROUND.to_bits() as i32
}

/// A row as numbers from 0 on, the lowest bits dropped beyond 16.
#[inline(always)]
fn whole(line: Line, offset: i32, precision: u32, out: &mut [u16]) {
    let most = ((1u64 << precision) - 1) as i32;
    let drop = precision.saturating_sub(16);
    match line {
        Line::Small(v) => {
            let (offset, most) = (offset as i16, most as i16);
            out.iter_mut().zip(v).for_each(|(o, &v)| *o = v.saturating_add(offset).clamp(0, most) as u16);
        }
        Line::Large(v) => out.iter_mut().zip(v).for_each(|(o, &v)| *o = (v.saturating_add(offset).clamp(0, most) >> drop) as u16),
        Line::Smooth(v) if precision <= 16 => {
            let limit = (2 * offset) as f32;
            out.iter_mut().zip(v).for_each(|(o, &v)| *o = (nearest(v.clamp(-limit, limit)) + offset).clamp(0, most) as u16);
        }
        Line::Smooth(v) => {
            out.iter_mut().zip(v).for_each(|(o, &v)| *o = ((v.round_ties_even() as i64 + offset as i64).clamp(0, most as i64) >> drop) as u16)
        }
    }
}

/// The next row of three components whose colours were transformed.
#[inline(always)]
fn unmix(hands: [&mut Hand; 3]) {
    let [a, b, c] = hands;
    let (offsets, precisions) = ([a.offset, b.offset, c.offset], [a.precision, b.precision, c.precision]);
    let rows = (&mut a.row[..], &mut b.row[..], &mut c.row[..]);
    // (Those that were transformed together are the tile's own.)
    let (Origin::Tile(a), Origin::Tile(b), Origin::Tile(c)) = (&mut a.lines, &mut b.lines, &mut c.lines) else { return };
    match (a.next(), b.next(), c.next()) {
        (Line::Small(y), Line::Small(u), Line::Small(v)) => unmix_small(rows.0, rows.1, rows.2, y, u, v, offsets, precisions),
        (Line::Large(y), Line::Large(u), Line::Large(v)) => unmix_large(rows.0, rows.1, rows.2, y, u, v, offsets, precisions),
        (Line::Smooth(y), Line::Smooth(u), Line::Smooth(v)) => unmix_smooth(rows.0, rows.1, rows.2, y, u, v, offsets, precisions),
        // (`Work::new` sees to it that the three are of a kind.)
        _ => {}
    }
}

// (Rows as arguments: so the compiler knows that they are apart.)

#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn unmix_small(ra: &mut [u16], rb: &mut [u16], rc: &mut [u16], y: &[i16], u: &[i16], v: &[i16], offsets: [i32; 3], precisions: [u32; 3]) {
    let n = ra.len();
    let (rb, rc, y, u, v) = (&mut rb[..n], &mut rc[..n], &y[..n], &u[..n], &v[..n]);
    let most = precisions.map(|p| ((1u32 << p) - 1) as i16);
    let offsets = offsets.map(|o| o as i16);
    for x in 0..n {
        let g = y[x].wrapping_sub(u[x].wrapping_add(v[x]) >> 2);
        ra[x] = v[x].wrapping_add(g).saturating_add(offsets[0]).clamp(0, most[0]) as u16;
        rb[x] = g.saturating_add(offsets[1]).clamp(0, most[1]) as u16;
        rc[x] = u[x].wrapping_add(g).saturating_add(offsets[2]).clamp(0, most[2]) as u16;
    }
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn unmix_large(ra: &mut [u16], rb: &mut [u16], rc: &mut [u16], y: &[i32], u: &[i32], v: &[i32], offsets: [i32; 3], precisions: [u32; 3]) {
    let n = ra.len();
    let (rb, rc, y, u, v) = (&mut rb[..n], &mut rc[..n], &y[..n], &u[..n], &v[..n]);
    let most = precisions.map(|p| ((1u64 << p) - 1) as i32);
    let drop = precisions.map(|p| p.saturating_sub(16));
    for x in 0..n {
        let g = y[x].wrapping_sub(u[x].wrapping_add(v[x]) >> 2);
        ra[x] = (v[x].wrapping_add(g).saturating_add(offsets[0]).clamp(0, most[0]) >> drop[0]) as u16;
        rb[x] = (g.saturating_add(offsets[1]).clamp(0, most[1]) >> drop[1]) as u16;
        rc[x] = (u[x].wrapping_add(g).saturating_add(offsets[2]).clamp(0, most[2]) >> drop[2]) as u16;
    }
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn unmix_smooth(ra: &mut [u16], rb: &mut [u16], rc: &mut [u16], y: &[f32], u: &[f32], v: &[f32], offsets: [i32; 3], precisions: [u32; 3]) {
    let n = ra.len();
    let (rb, rc, y, u, v) = (&mut rb[..n], &mut rc[..n], &y[..n], &u[..n], &v[..n]);
    if precisions.iter().all(|&p| p <= 16) {
        let limit = offsets.map(|o| (2 * o) as f32);
        let most = precisions.map(|p| ((1u32 << p) - 1) as i32);
        let level = |v: f32, i: usize| (nearest(v.clamp(-limit[i], limit[i])) + offsets[i]).clamp(0, most[i]) as u16;
        for x in 0..n {
            let [r, g, b] = irreversible(y[x], u[x], v[x]);
            (ra[x], rb[x], rc[x]) = (level(r, 0), level(g, 1), level(b, 2));
        }
    } else {
        for x in 0..n {
            let rgb = irreversible(y[x], u[x], v[x]);
            for (i, row) in [&mut *ra, &mut *rb, &mut *rc].into_iter().enumerate() {
                whole(Line::Smooth(&rgb[i..=i]), offsets[i], precisions[i], &mut row[x..=x]);
            }
        }
    }
}

/// Equation G.9, as OpenJPEG rounds its numbers.
#[inline(always)]
fn irreversible(y: f32, u: f32, v: f32) -> [f32; 3] {
    [y + v * 1.402, y - u * 0.34413 - v * 0.71414, y + u * 1.772]
}

/// sYCC to red, green and blue as OpenJPEG's color.c has it (which cuts off
/// what lies behind the point), then to 8 bits.
#[inline(always)]
fn from_ycc(rows: [&mut Vec<u16>; 3], bits: u32, in_16: bool) {
    let [a, b, c] = rows;
    let (offset, most) = (1i32 << (bits - 1), (1i32 << bits) - 1);
    for ((y, cb), cr) in a.iter_mut().zip(b).zip(c) {
        let (l, u, v) = (*y as i32, *cb as i32 - offset, *cr as i32 - offset);
        let rgb = [l + (1.402 * v as f64) as i32, l - (0.344 * u as f64 + 0.714 * v as f64) as i32, l + (1.772 * u as f64) as i32];
        [*y, *cb, *cr] = rgb.map(|v| made(v.clamp(0, most) as u32, bits, false, in_16));
    }
}

/// Linear light to a display value of 16 bits, whose top 8 are the byte.
fn light_table() -> &'static [u16] {
    static T: OnceLock<Vec<u16>> = OnceLock::new();
    T.get_or_init(|| (0..=u16::MAX).map(|v| (srgb_curve(v as f64 / 65535.0) * 65535.0).round() as u16).collect())
}

/// CIELab to sRGB's red, green and blue in 8 bits, white to white.
#[inline(always)]
fn from_lab(rows: [&mut Vec<u16>; 3], ranges: [(f32, f32); 3], in_16: bool) {
    // XYZ of white D50, and from there to linear sRGB (IEC 61966-2-1, adapted
    // by Bradford's matrix).
    const WHITE: [f32; 3] = [0.9642, 1.0, 0.8249];
    const TO_RGB: [[f32; 3]; 3] =
        [[3.1338561, -1.6168667, -0.4906146], [-0.9787684, 1.9161415, 0.0334540], [0.0719453, -0.2289914, 1.4052427]];
    let light = light_table();
    let cube = |t: f32| if t <= 24.0 / 116.0 { (108.0 / 841.0) * (t - 16.0 / 116.0) } else { t * t * t };
    let [l, a, b] = rows;
    for ((l, a), b) in l.iter_mut().zip(a).zip(b) {
        let of = |v: u16, (least, step): (f32, f32)| least + v as f32 * step;
        let y = (of(*l, ranges[0]) + 16.0) / 116.0;
        let xyz = [y + of(*a, ranges[1]) / 500.0, y, y - of(*b, ranges[2]) / 200.0];
        let xyz = [0, 1, 2].map(|i| cube(xyz[i]) * WHITE[i]);
        let rgb = TO_RGB.map(|m| m[0] * xyz[0] + m[1] * xyz[1] + m[2] * xyz[2]);
        [*l, *a, *b] = rgb.map(|v| light[(v.clamp(0.0, 1.0) * 65535.0 + 0.5) as usize & 0xFFFF] >> if in_16 { 0 } else { 8 });
    }
}

/// `_inks_to_rgb8`: cyan, magenta, yellow and black, the plain way.
#[inline(always)]
fn from_inks(rows: [&mut Vec<u16>; 3], black: &[u16], bits: u32, in_16: bool) {
    let most = (1u64 << bits) - 1;
    for row in rows {
        for (ink, k) in row.iter_mut().zip(black) {
            let v = ((most - *ink as u64) * (most - *k as u64) + most / 2) / most;
            *ink = if bits < 8 || in_16 { made(v as u32, bits, false, in_16) } else { (v >> (bits - 8)) as u16 };
        }
    }
}

/// 8-bit samples of one colour laid on the page (`to_rgb8`).
#[inline(always)]
fn on_page(ink: &mut [u16], cover: &[u16], page: u8, premultiplied: bool) {
    let page = page as u32;
    for (o, &a) in ink.iter_mut().zip(cover) {
        let (v, a) = (*o as u32, a as u32);
        let v = if premultiplied { v.min(a) * 255 } else { v * a };
        *o = ((v + page * (255 - a) + 127) / 255) as u16;
    }
}

/// Three rows, `shift` bits taken off each sample, as 24-bit pixels.
#[inline(always)]
fn pack(rows: [&[u16]; 3], shift: u32, out: &mut [u8]) {
    let [r, g, b] = rows;
    let n = out.len() / 3;
    let (r, g, b) = (&r[..n], &g[..n], &b[..n]);
    #[allow(unused_mut)]
    let mut x = 0;
    #[cfg(target_arch = "x86_64")]
    // SAFETY: only on a CPU that has the instructions; `x + 8` and `x + 16`
    // samples lie in the rows, and 3 bytes for each of them in `out`.
    unsafe {
        use crate::small::nv12::{pack16, pack8};
        use std::arch::x86_64::*;
        #[target_feature(enable = "avx2")]
        unsafe fn sixteen(rows: [*const u16; 3], shift: u32, to: *mut u8) {
            let s = _mm_cvtsi32_si128(shift as i32);
            let [r, g, b] = rows.map(|p| _mm256_srl_epi16(_mm256_loadu_si256(p as *const __m256i), s));
            pack16(_mm256_packus_epi16(r, g), _mm256_packus_epi16(b, b), to);
        }
        #[target_feature(enable = "ssse3")]
        unsafe fn eight(rows: [*const u16; 3], shift: u32, to: *mut u8) {
            let s = _mm_cvtsi32_si128(shift as i32);
            let [r, g, b] = rows.map(|p| _mm_srl_epi16(_mm_loadu_si128(p as *const __m128i), s));
            pack8(_mm_packus_epi16(r, g), _mm_packus_epi16(b, b), to);
        }
        let level = dfv_core::api::cpu_level();
        while level >= 3 && x + 16 <= n {
            sixteen([r.as_ptr().add(x), g.as_ptr().add(x), b.as_ptr().add(x)], shift, out.as_mut_ptr().add(3 * x));
            x += 16;
        }
        while level >= 2 && x + 8 <= n {
            eight([r.as_ptr().add(x), g.as_ptr().add(x), b.as_ptr().add(x)], shift, out.as_mut_ptr().add(3 * x));
            x += 8;
        }
    }
    for (x, o) in (x..n).zip(out[3 * x..].chunks_exact_mut(3)) {
        (o[0], o[1], o[2]) = ((r[x] >> shift) as u8, (g[x] >> shift) as u8, (b[x] >> shift) as u8);
    }
}
