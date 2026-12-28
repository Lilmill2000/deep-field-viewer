//! DFV CHANGE (P6-F18b, 2026-12-25), a file of its own: what is plain on a page, letters,
//! rectangles and lines along its sides in one colour, is written down here and put on the page
//! by itself. vello took each letter for a picture of its own, sorted it into rows of tiles once
//! for every part of the page and laid it on four channels: two thirds of the time of a page of
//! text.
//!
//! The pixels are vello's: the same coverage at the edges and the same rounding, by its tiles of
//! 4 x 4 pixels (`Plain::draw`, against `Plain::flush`). All of it lies on top of what vello has
//! drawn. When vello is to draw something over it, it is given what lies there first. (Where a
//! letter lies on the edge of something vello drew, or on the edge of a clip, a value can be one
//! off: vello rounds four channels before they are on the paper, this the paper itself.)

use crate::Renderer;
use crate::glyph_cache::{Cover, STEP};
use crate::path::single_segment_outline;
use hayro_interpret::hayro_syntax::dfv;
use hayro_interpret::{BlendMode, ClipPath, DrawProps, FillRule, Paint, StrokeProps};
use kurbo::{Affine, BezPath, Join, PathEl, Rect, Shape};
use std::ops::Range;
use std::sync::Arc;
use vello_cpu::color::palette::css::BLACK;
use vello_cpu::color::{AlphaColor, Srgb};
use vello_cpu::peniko::{Compose, Fill, Mix};
use vello_cpu::{RenderContext, peniko};

/// The sides of a tile of vello's.
const TILE: usize = 4;
/// Pixels a side of the squares by which it is known where something lies.
const CELL: f64 = 32.0;
const ALL: Rect = Rect::new(0.0, 0.0, f64::MAX, f64::MAX);

/// The plain things on a page, or on some rows of it.
pub struct Plain {
    width: u16,
    height: u16,
    things: Vec<Thing>,
    /// The rows that are drawn; none: all. Of what lies elsewhere it is only known where.
    pub(crate) rows: Option<Range<u16>>,
    /// How many things there have been, with those; and with `rows` which of them `things` are.
    count: u32,
    which: Vec<u32>,
    /// For each square of `CELL` pixels how many of the things have been given to vello there,
    /// and where in `near` the last begins that hasn't (0: there is none).
    cells: Vec<(u32, u32)>,
    /// The things in the squares.
    near: Vec<Near>,
    /// The squares in which there is something that vello hasn't.
    full: usize,
    /// Whether vello has been given any.
    given: bool,
    /// What may still be spent on finding out what lies over what and on giving vello what it
    /// needs, in looks at one thing (2 to 10 ns). Each thing and each shape of vello's adds some
    /// (`THING`, `SHAPE`), so it is never more than a part of what the page takes anyway. When
    /// it is used up, vello is given all there is, and all that follows.
    tries: i64,
    /// The pixels that may still be drawn here, 64 times the page: more than that, one large
    /// shape over the other, is vello's, which leaves out what isn't seen, and is timed.
    pixels: f64,
    /// For each `CELL` rows from which column to which vello has something to draw.
    vello: Vec<[f64; 2]>,
}

/// `Plain::tries` at first; what a thing written down and what a shape of vello's add to it; and
/// what it costs to give vello something in between: the state of its context, and each clip and
/// each piece of its path and each tile its edges go through, which are taken off for it and put
/// on again.
const TRIES: i64 = 1 << 16;
const THING: i64 = 4;
const SHAPE: i64 = 4;
const TURN: i64 = 256;
const CLIP: i64 = 512;
const PIECE: i64 = 64;
const EDGE: i64 = 1;
/// In more clips than this, one in the other, nothing is plain: to find out where they leave
/// room takes longer than vello does.
const DEEP: usize = 64;

/// A thing in a square, and where in `Plain::near` the one before it in the same square is.
struct Near {
    thing: u32,
    before: u32,
    /// The pixels it touches there.
    at: [u8; 4],
}

struct Thing {
    /// Where it is, cut by the page and the clip.
    at: [f32; 4],
    /// At the edge of a clip that is laid over it: `Clip::Soft`.
    soft: Option<Box<[f32; 4]>>,
    what: What,
}

#[derive(Clone)]
enum What {
    Fill(AlphaColor<Srgb>),
    /// The same with a hole in it, a rectangle drawn in lines, and half their widths. (Inside of
    /// its corners the ends of the lines lie over each other, and vello counts what they cover
    /// of a pixel twice.)
    Frame(AlphaColor<Srgb>, [f32; 4], [f32; 2]),
    /// A letter's coverage, and where that begins.
    Letter(Arc<Cover>, i32, i32, AlphaColor<Srgb>),
}

impl Plain {
    /// Of a scene of that size.
    pub fn new(width: u16, height: u16) -> Self {
        let cells = (f64::from(width) / CELL) as usize + 1;
        let rows = (f64::from(height) / CELL) as usize + 1;
        Self {
            width,
            height,
            things: Vec::new(),
            rows: None,
            count: 0,
            which: Vec::new(),
            cells: vec![(0, 0); cells * rows],
            near: Vec::new(),
            full: 0,
            given: false,
            tries: TRIES,
            pixels: 64.0 * f64::from(width) * f64::from(height),
            vello: vec![[f64::MAX, 0.0]; rows],
        }
    }

    /// Vello is to draw something in `r`.
    fn mark(&mut self, r: Rect) {
        let r = r.intersect(Rect::new(0.0, 0.0, self.width.into(), self.height.into()));
        if !r.is_zero_area() {
            for row in &mut self.vello[(r.y0 / CELL) as usize..=(r.y1 / CELL) as usize] {
                *row = [row[0].min(r.x0), row[1].max(r.x1)];
            }
        }
    }

    /// From row `from` on the next rows, at most so many, in which vello has something to
    /// draw before row `end`, and the columns: `[left, top, right, bottom]`. All others are white
    /// below this.
    pub fn below(&self, from: u32, most: u32, end: u32) -> Option<[u32; 4]> {
        let cell = CELL as u32;
        let one = |row: u32| self.vello.get((row / cell) as usize).filter(|[left, right]| left < right);
        let height = end.min(self.height.into());
        let top = (from.next_multiple_of(cell)..height).step_by(cell as usize).find(|y| one(*y).is_some())?;
        let (mut left, mut right, mut bottom) = (f64::MAX, 0.0_f64, top);
        while bottom < height && bottom < top + most.max(1) {
            let Some([l, r]) = one(bottom) else { break };
            (left, right, bottom) = (left.min(*l), right.max(*r), bottom + cell);
        }
        let right = (right.ceil() as u32).next_multiple_of(cell).min(self.width.into());
        Some([left as u32 / cell * cell, top, right, bottom.min(height)])
    }

    /// The squares that `r` touches: their columns, and their rows.
    fn squares(&self, r: Rect) -> [Range<usize>; 2] {
        let to = |a: f64, b: f64, most: u16| {
            let [a, b] = [a, b].map(|v| v.clamp(0.0, f64::from(most)) / CELL);
            a as usize..(b.ceil() as usize).max(a as usize + 1)
        };
        [to(r.x0, r.x1, self.width), to(r.y0, r.y1, self.height)]
    }

    /// The places in `cells` of those.
    fn places(&self, r: Rect) -> impl Iterator<Item = usize> + use<> {
        let across = (f64::from(self.width) / CELL) as usize + 1;
        let [x, y] = self.squares(r);
        y.flat_map(move |y| x.clone().map(move |x| y * across + x))
    }

    /// The pixels that `r` touches in a square, left, top, right and bottom from its corner.
    fn within(&self, r: Rect, cell: usize) -> [u8; 4] {
        let across = (f64::from(self.width) / CELL) as usize + 1;
        let [x, y] = [cell % across, cell / across].map(|v| v as f64 * CELL);
        [(r.x0 - x).floor(), (r.y0 - y).floor(), (r.x1 - x).ceil(), (r.y1 - y).ceil()].map(|v| v.clamp(0.0, CELL) as u8)
    }

    /// The scene is whole: what is only for making it goes.
    pub(crate) fn made(&mut self) {
        self.near = Vec::new();
    }

    /// Has `take` get what of `at`, the place of thing `i`, vello hasn't been given.
    fn parts(&self, i: usize, at: [f32; 4], take: &mut dyn FnMut([f32; 4])) {
        let across = (f64::from(self.width) / CELL) as usize + 1;
        if !self.given {
            return take(at);
        }
        let [x, y] = self.squares(rect(at));
        let row = |y: usize| &self.cells[y * across..][x.clone()];
        let ours = |cell: &(u32, u32)| cell.0 as usize <= i;
        if y.clone().all(|y| row(y).iter().all(ours)) {
            return take(at);
        }
        for y in y {
            let mut from = x.start;
            for some in row(y).chunk_by(|a, b| ours(a) == ours(b)) {
                let to = from + some.len();
                if ours(&some[0]) {
                    let [x0, y0, x1, y1] = [from, y, to, y + 1].map(|v| (v * CELL as usize) as f32);
                    take([at[0].max(x0), at[1].max(y0), at[2].min(x1), at[3].min(y1)]);
                }
                from = to;
            }
        }
    }

    /// Whether something lies in `r` that vello hasn't; also when there is no more to be spent
    /// on finding out: a large box has many squares, though nothing may lie in them. (Eight
    /// empty ones take as long as one thing.)
    fn is_in(&mut self, r: Rect) -> bool {
        if self.full == 0 {
            return false;
        }
        for (i, cell) in self.places(r).enumerate() {
            self.tries -= i64::from(i % 8 == 0);
            if self.tries <= 0 {
                return true;
            }
            let mut next = self.cells[cell].1;
            if next == 0 {
                continue;
            }
            let [x0, y0, x1, y1] = self.within(r, cell);
            while next != 0 && self.tries > 0 {
                self.tries -= 1;
                let near = &self.near[next as usize - 1];
                let [a, b, c, d] = near.at;
                if a < x1 && x0 < c && b < y1 && y0 < d {
                    return true;
                }
                next = near.before;
            }
            if self.tries <= 0 {
                return true;
            }
        }
        false
    }

    /// Writes down what is in `r`.
    fn put(&mut self, r: Rect, room: &Room, what: What) {
        let r = r.intersect(room.page);
        let Some(soft) = room.soft.filter(|soft| !is_within(r, soft.trunc())) else {
            return self.put_part(r, None, what);
        };
        // What lies in the pixels at its sides, and what within.
        let (all, within) = (soft.expand(), soft.trunc());
        let sides = Some([soft.x0, soft.y0, soft.x1, soft.y1].map(|v| v as f32));
        if within.x0 >= within.x1 || within.y0 >= within.y1 {
            return self.put_part(r.intersect(all), sides, what);
        }
        for (part, sides) in [
            (within, None),
            (Rect::new(all.x0, all.y0, all.x1, within.y0), sides),
            (Rect::new(all.x0, within.y1, all.x1, all.y1), sides),
            (Rect::new(all.x0, within.y0, within.x0, within.y1), sides),
            (Rect::new(within.x1, within.y0, all.x1, within.y1), sides),
        ] {
            self.put_part(r.intersect(part), sides, what.clone());
        }
    }

    fn put_part(&mut self, r: Rect, soft: Option<[f32; 4]>, what: What) {
        if r.is_zero_area() {
            return;
        }
        self.pixels -= r.area();
        self.tries += THING;
        let (thing, had) = (self.count, self.near.len());
        for cell in self.places(r) {
            let at = self.within(r, cell);
            let last = &mut self.cells[cell].1;
            self.full += usize::from(*last == 0);
            dfv::put(&mut self.near, Near { thing, before: *last, at });
            *last = self.near.len() as u32;
        }
        dfv::keep(size_of_val(&self.near[had..]) as u64);
        self.count += 1;
        if let Some(rows) = &self.rows {
            if r.y1 <= rows.start.into() || r.y0 >= rows.end.into() {
                return;
            }
            dfv::put(&mut self.which, thing);
        }
        let at = [r.x0, r.y0, r.x1, r.y1].map(|v| v as f32);
        dfv::put(&mut self.things, Thing { at, soft: soft.map(Box::new), what });
    }

    /// Gives vello all of it that lies in the squares of `r`, in the order it came.
    #[cold]
    fn flush(&mut self, ctx: &mut RenderContext, r: Rect) {
        // Those in its squares, each once: a square is only gone through once with what is in it.
        let mut which = Vec::new();
        if r == ALL {
            dfv::all(&mut which, self.count as usize);
            which.extend(0..self.count);
            self.full = 0;
        } else {
            for cell in self.places(r) {
                let last = &mut self.cells[cell].1;
                self.full -= usize::from(*last != 0);
                let mut next = std::mem::take(last);
                while next != 0 {
                    let near = &self.near[next as usize - 1];
                    dfv::put(&mut which, near.thing);
                    next = near.before;
                }
            }
            which.sort_unstable();
            which.dedup();
        }
        self.tries -= which.len() as i64;
        let [x, y] = self.squares(r);
        let r = [x.start, y.start, x.end, y.end].map(|v| (v * CELL as usize) as f32);
        ctx.set_fill_rule(Fill::NonZero);
        ctx.set_blend_mode(peniko::BlendMode::new(Mix::Normal, Compose::SrcOver));
        ctx.reset_mask();
        let mut places = Vec::new();
        for i in which {
            let i = i as usize;
            let place = if self.rows.is_some() { self.which.binary_search(&(i as u32)).ok() } else { Some(i) };
            let Some(Thing { at, soft, what }) = place.map(|i| &self.things[i]) else { continue };
            let at = [at[0].max(r[0]), at[1].max(r[1]), at[2].min(r[2]), at[3].min(r[3])];
            if at[0] >= at[2] || at[1] >= at[3] {
                continue;
            }
            self.parts(i, at, &mut |at| {
                let at = rect(at);
                dfv::put(&mut places, at);
                if let Some(soft) = soft {
                    ctx.set_transform(Affine::IDENTITY);
                    ctx.push_clip_path(&rect(**soft).to_path(0.1));
                }
                match what {
                    What::Fill(color) => {
                        ctx.set_transform(Affine::IDENTITY);
                        ctx.set_paint(*color);
                        ctx.fill_rect(&at);
                    }
                    What::Frame(color, hole, wide) => {
                        let hole = rect(*hole);
                        let mid = hole.inflate(wide[0].into(), wide[1].into());
                        let mut path = at.to_path(0.1);
                        let cut = hole.intersect(at);
                        path.extend(Rect::new(cut.x1, cut.y0, cut.x0, cut.y1).to_path(0.1));
                        // (`Frame`: the corners.)
                        for (x, hx) in [(mid.x0, hole.x0), (mid.x1, hole.x1)] {
                            for (y, hy) in [(mid.y0, hole.y0), (mid.y1, hole.y1)] {
                                path.extend(Rect::new(x, y, hx, hy).abs().intersect(at).to_path(0.1));
                            }
                        }
                        ctx.set_transform(Affine::IDENTITY);
                        ctx.set_paint(*color);
                        ctx.fill_path(&path);
                    }
                    What::Letter(cover, x, y, color) => cover.fill(ctx, at, (*x, *y), *color),
                }
                if soft.is_some() {
                    ctx.pop_clip();
                }
            });
        }
        places.into_iter().for_each(|at| self.mark(at));
        let all = self.count;
        for cell in self.places(rect(r)) {
            self.cells[cell].0 = all;
        }
        self.given = true;
        // (None is left to be looked at again.)
        if self.full == 0 {
            self.things.clear();
            self.which.clear();
            self.count = 0;
            self.near.clear();
            self.cells.fill((0, 0));
            self.given = false;
        }
    }

    /// Puts it on the rows from `top` on, `rgb`, pixels that nothing shines through.
    #[inline(never)]
    pub fn draw(&self, top: usize, rgb: &mut [u8]) {
        let row = usize::from(self.width) * 3;
        let end = top + rgb.len() / row;
        for (i, thing) in self.things.iter().enumerate() {
            let at = &thing.at;
            if (at[1].floor() as usize) < end && at[3].ceil() as usize > top {
                let i = self.which.get(i).map_or(i, |i| *i as usize);
                self.parts(i, *at, &mut |part| self.draw_one(thing, part, top, rgb));
            }
        }
    }

    /// Draws a part of a thing.
    fn draw_one(&self, Thing { soft, what, .. }: &Thing, [x0, y0, x1, y1]: [f32; 4], top: usize, rgb: &mut [u8]) {
        let row = usize::from(self.width) * 3;
        let (from, to) = ((y0.floor() as usize).max(top), (y1.ceil() as usize).min(top + rgb.len() / row));
        if from >= to {
            return;
        }
        let (left, stop) = (x0.floor() as usize, x1.ceil() as usize);
        let tint = |color: &AlphaColor<Srgb>| {
            (*color != BLACK).then(|| color.premultiply().components.map(|v| (v * 255.0 + 0.5) as u8))
        };
        if let What::Letter(cover, x, y, color) = what
            && cover.at(*x, *y) == rect([x0, y0, x1, y1])
            && soft.is_none()
            && left + cover.steps() * STEP / 3 <= usize::from(self.width)
        {
            let rows = &mut rgb[(from - top) * row..(to - top) * row];
            letter(rows, row, cover, (left, *y as usize), from, tint(color));
            return;
        }
        // The first and the last tile of a row, between which it is covered whole.
        let tiles = [left / TILE, x1 as usize / TILE].map(|t| t * TILE);
        let covered = |at: usize, lo: f32, hi: f32| (hi.min(at as f32 + 1.0) - lo.max(at as f32)).clamp(0.0, 1.0);
        let inside = (tiles[0] + TILE).min(stop)..tiles[1].clamp((tiles[0] + TILE).min(stop), stop);
        let ink = match what {
            What::Fill(color) | What::Frame(color, ..) => Ink::Fill(color.premultiply().to_rgba8().to_u8_array()),
            What::Letter(cover, x, y, color) => Ink::Letter {
                cover,
                x: *x,
                y: *y,
                tint: tint(color),
            },
        };
        for y in from..to {
            let dst = &mut rgb[(y - top) * row..][..row];
            let side = |x| soft.as_ref().map(|s| covered(x, s[0], s[2]) * covered(y, s[1], s[3]) * 255.0 + 0.5);
            let masked = |dst: &mut [u8], x, mask: f32| {
                let mask = (mask.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                ink.masked(dst, x, y, side(x).map_or(mask, |side| times(mask, side as u8)));
            };
            if let What::Frame(_, hole, [wide, high]) = what {
                let cut = |lo: f32, hi: f32| covered(y, lo.max(y0), hi.min(y1));
                let row = [covered(y, y0, y1), cut(hole[1], hole[3]), cut(hole[1] - high, hole[1]) + cut(hole[3], hole[3] + high)];
                let cut = |x, lo: f32, hi: f32| covered(x, lo.max(x0), hi.min(x1));
                let (a, b) = (hole[0].max(x0).ceil() as usize, hole[2].min(x1).floor() as usize);
                let (a, b) = if row[1] < 1.0 || a >= b { (stop, stop) } else { (a, b) };
                for x in (left..a.min(stop)).chain(b..stop) {
                    let ends = cut(x, hole[0] - wide, hole[0]) + cut(x, hole[2], hole[2] + wide);
                    masked(dst, x, covered(x, x0, x1) * row[0] - cut(x, hole[0], hole[2]) * row[1] + ends * row[2]);
                }
                continue;
            }
            if soft.is_some() {
                (left..stop).for_each(|x| masked(dst, x, covered(x, x0, x1) * covered(y, y0, y1)));
                continue;
            }
            let tile = (y / TILE * TILE) as f32;
            let cut = |edge: f32| tile < edge && edge < tile + TILE as f32;
            if cut(y0) || cut(y1) {
                let high = covered(y, y0, y1);
                for x in left..stop {
                    let wide = if inside.contains(&x) { 1.0 } else { covered(x, x0, x1) };
                    ink.masked(dst, x, y, (wide * high * 255.0 + 0.5) as u8);
                }
            } else {
                for x in (left..inside.start).chain(inside.end..stop) {
                    ink.masked(dst, x, y, (covered(x, x0, x1) * 255.0 + 0.5) as u8);
                }
                ink.whole(&mut dst[inside.start * 3..inside.end * 3], inside.start, y);
            }
        }
    }
}

/// Whether all pixels that `r` touches lie in `all`.
fn is_within(r: Rect, all: Rect) -> bool {
    let r = r.expand();
    r.intersect(all) == r
}

fn rect(at: [f32; 4]) -> Rect {
    let [x0, y0, x1, y1] = at.map(f64::from);
    Rect::new(x0, y0, x1, y1)
}

/// Draws the rows of a letter from row `from` of the page on that `rows` begins with. Nothing
/// of it is cut, and there is room for its last step.
#[inline(never)]
fn letter(rows: &mut [u8], row: usize, cover: &Cover, (x, y): (usize, usize), from: usize, tint: Option<[u8; 4]>) {
    let steps = cover.steps();
    let covers = cover.data[(from - y) * steps..].chunks_exact(steps);
    let rows = rows.chunks_exact_mut(row).map(|row| row[x * 3..].as_chunks_mut::<STEP>().0);
    let Some(tint) = tint else {
        for (dst, cover) in rows.zip(covers) {
            for (dst, cover) in dst.iter_mut().zip(cover) {
                for i in 0..STEP {
                    dst[i] = times(dst[i], 255 - cover[i]);
                }
            }
        }
        return;
    };
    // `d * (255 - a) + c` as `Ink` has it, rounded once where vello's tiles have a mask, 255, and
    // before `c` is added in those that are covered whole: 256 times `c` in the same sum is that.
    let ink: [u8; STEP] = std::array::from_fn(|i| tint[i % 3]);
    let (end, last) = (x + usize::from(cover.width), y + usize::from(cover.height));
    let tiles = [x / TILE, end / TILE];
    let masked = |x: usize| tiles.contains(&(x / TILE));
    let mut wide = [[255u16; STEP]; 9];
    for (step, weights) in wide[..steps].iter_mut().enumerate() {
        for (i, w) in weights.iter_mut().enumerate() {
            *w += u16::from(!masked(x + (step * STEP + i) / 3));
        }
    }
    let cut = |edge: usize, y: usize| edge % TILE != 0 && edge / TILE == y / TILE;
    for (at, (dst, cover)) in rows.zip(covers).enumerate() {
        let edge = cut(y, from + at) || cut(last, from + at);
        for ((dst, cover), wide) in dst.iter_mut().zip(cover).zip(&wide) {
            for i in 0..STEP {
                let rest = u16::from(255 - times(tint[3], cover[i]));
                let c = u16::from(times(ink[i], cover[i]));
                let once = if edge { 255 } else { wide[i] };
                dst[i] = ((u16::from(dst[i]) * rest + c * once + 255) >> 8) as u8;
            }
        }
    }
}

/// What a thing is drawn with: colours times their opacity.
enum Ink<'a> {
    Fill([u8; 4]),
    /// `tint`: none for black, which vello draws without.
    Letter { cover: &'a Cover, x: i32, y: i32, tint: Option<[u8; 4]> },
}

// (vello's rounding, `vello_cpu::util::scalar`: up, and down for the coverage.)
fn times(a: u8, b: u8) -> u8 {
    ((u16::from(a) * u16::from(b) + 255) >> 8) as u8
}

fn times_down(a: u8, b: u8) -> u8 {
    let v = u16::from(a) * u16::from(b);
    ((v + (v >> 8) + 1) >> 8) as u8
}

impl Ink<'_> {
    /// The coverage of a letter from column `x` of the page on.
    fn row(cover: &Cover, at: (i32, i32), x: usize, y: usize) -> &[u8] {
        &cover.row((y as i32 - at.1) as usize)[(x as i32 - at.0) as usize * 3..]
    }

    /// One pixel, of which `mask` is covered.
    fn masked(&self, dst: &mut [u8], x: usize, y: usize, mask: u8) {
        let [r, g, b, a] = match self {
            Self::Fill(color) => *color,
            Self::Letter { cover, x: left, y: top, tint } => {
                let a = Self::row(cover, (*left, *top), x, y)[0];
                tint.map_or([0, 0, 0, a], |tint| tint.map(|c| times(c, a)))
            }
        };
        let rest = u16::from(255 - times_down(a, mask));
        for (d, c) in dst[x * 3..x * 3 + 3].iter_mut().zip([r, g, b]) {
            *d = ((u16::from(*d) * rest + u16::from(c) * u16::from(mask) + 255) >> 8) as u8;
        }
    }

    /// Pixels that are covered whole, the first in column `x`.
    #[inline(never)]
    fn whole(&self, dst: &mut [u8], x: usize, y: usize) {
        let dst = dst.as_chunks_mut::<3>().0;
        let lay = |dst: &mut [u8; 3], [r, g, b, a]: [u8; 4]| {
            for (d, c) in dst.iter_mut().zip([r, g, b]) {
                *d = times(*d, 255 - a) + c;
            }
        };
        match self {
            Self::Fill([r, g, b, 255]) => dst.fill([*r, *g, *b]),
            Self::Fill(color) => dst.iter_mut().for_each(|d| lay(d, *color)),
            Self::Letter { cover, x: left, y: top, tint } if !dst.is_empty() => {
                let row = dst.iter_mut().zip(Self::row(cover, (*left, *top), x, y).iter().step_by(3)).filter(|(_, a)| **a != 0);
                match tint {
                    None => row.for_each(|(d, a)| *d = d.map(|v| times(v, 255 - a))),
                    Some(tint) => row.for_each(|(d, a)| lay(d, tint.map(|c| times(c, *a)))),
                }
            }
            Self::Letter { .. } => {}
        }
    }
}

/// A clip of the page as vello was given it.
pub(crate) enum Clip {
    /// What is cut to it is smaller.
    Rect(Rect),
    /// A path that is a rectangle (the box of every form): it covers a part of the pixels at its
    /// sides, and what is cut to it covers as much less of them.
    Soft(Rect),
    /// With the tiles its edges go through.
    Path(BezPath, FillRule, i64),
}

/// Where on the page plain things may be, by its clips.
pub(crate) struct Room {
    page: Rect,
    soft: Option<Rect>,
}

/// The colour of what is drawn in one, if its sides stay along the page's, as vello has it.
fn straight(props: &DrawProps<'_>) -> Option<AlphaColor<Srgb>> {
    let [_, b, c, ..] = props.transform.as_coeffs();
    match &props.paint {
        Paint::Color(color) if b.abs().max(c.abs()) <= 1.0 / 4096.0 => {
            let [r, g, b, a] = color.to_rgba().to_rgba8();
            Some(AlphaColor::from_rgba8(r, g, b, a))
        }
        _ => None,
    }
}

impl Renderer<'_> {
    /// Where plain things may be: all of the page that isn't clipped away; none if what is
    /// drawn now isn't for them.
    pub(crate) fn room(&mut self, props: &DrawProps<'_>) -> Option<Room> {
        let plain = self.plain.as_mut().filter(|plain| plain.pixels > 0.0)?;
        plain.tries -= self.clips.len() as i64;
        let simple = plain.tries > 0
            && self.clips.len() <= DEEP
            && self.groups == 0
            && props.soft_mask.is_none()
            && matches!(props.blend_mode, BlendMode::Normal);
        if !simple {
            return None;
        }
        let page = Rect::new(0.0, 0.0, f64::from(self.ctx.width()), f64::from(self.ctx.height()));
        let mut room = Room { page, soft: None };
        for clip in &self.clips {
            match clip {
                Clip::Rect(r) => room.page = room.page.intersect(r.abs()),
                // (One that does nothing, or one in the other. Two at the same pixels: vello.)
                Clip::Soft(r) => match room.soft {
                    _ if is_within(page, r.trunc()) => {}
                    None => room.soft = Some(*r),
                    Some(soft) if is_within(*r, soft.trunc()) => room.soft = Some(*r),
                    Some(soft) if is_within(soft, r.trunc()) => {}
                    Some(_) => return None,
                },
                Clip::Path(..) => return None,
            }
        }
        // (Both at the same pixels.)
        let whole = room.page.trunc();
        let apart = room.page == whole || room.soft.is_none_or(|soft| is_within(soft, whole));
        apart.then_some(room)
    }

    /// Writes down a letter that covers `cover` from `x` and `y` on; false if vello is to draw it.
    pub(crate) fn plain_letter(
        &mut self,
        cover: &Arc<Cover>,
        (x, y): (i32, i32),
        color: AlphaColor<Srgb>,
        room: Option<&Room>,
    ) -> bool {
        let (Some(plain), Some(room)) = (&mut self.plain, room) else {
            return false;
        };
        if plain.pixels <= 0.0 {
            return false;
        }
        plain.put(cover.at(x, y), room, What::Letter(cover.clone(), x, y, color));
        true
    }

    /// The same of a rectangle.
    pub(crate) fn plain_rect(&mut self, rect: &Rect, props: &DrawProps<'_>) -> bool {
        let (Some(room), Some(color)) = (self.room(props), straight(props)) else {
            return false;
        };
        if let Some(plain) = &mut self.plain {
            plain.put(props.transform.transform_rect_bbox(*rect).abs(), &room, What::Fill(color));
        }
        true
    }

    /// The same of a line along a side of the page, or of one around a rectangle, `path`.
    pub(crate) fn plain_line(&mut self, path: &BezPath, around: bool, props: &DrawProps<'_>, stroke: &StrokeProps) -> bool {
        let (Some(room), Some(color)) = (self.room(props), straight(props)) else {
            return false;
        };
        self.apply_draw_props(props);
        self.set_stroke_properties(stroke, false);
        let stroke = self.ctx.stroke();
        let (all, hole) = if around {
            let (r, wide) = (path.bounding_box(), stroke.width / 2.0);
            let sharp = stroke.join == Join::Miter && stroke.miter_limit > 1.5 && stroke.dash_pattern.is_empty();
            if !sharp || r.width().min(r.height()) <= stroke.width {
                return false;
            }
            (r.inflate(wide, wide), Some(r.inflate(-wide, -wide)))
        } else {
            match (path.elements(), single_segment_outline(path, stroke)) {
                ([PathEl::MoveTo(a), PathEl::LineTo(b)], Some(line)) if a.x == b.x || a.y == b.y => (line.bounding_box(), None),
                _ => return false,
            }
        };
        let [all, hole] = [Some(all), hole].map(|r| r.map(|r| props.transform.transform_rect_bbox(r)));
        let Some(all) = all.filter(|all| is_within(*all, room.page.trunc())) else {
            return false;
        };
        let what = hole.map_or(What::Fill(color), |r| {
            let wide = [(r.x0 - all.x0) / 2.0, (r.y0 - all.y0) / 2.0].map(|v| v as f32);
            What::Frame(color, [r.x0, r.y0, r.x1, r.y1].map(|v| v as f32), wide)
        });
        if let Some(plain) = &mut self.plain {
            plain.put(all, &room, what);
        }
        true
    }

    /// Before vello draws into `bbox` (none: anywhere): what lies there is under it. True if
    /// that was given to vello now: the state of its context is another then.
    pub(crate) fn before_vello(&mut self, bbox: Option<Rect>) -> bool {
        if let Some(plain) = &mut self.plain {
            plain.mark(bbox.unwrap_or(ALL));
        }
        self.before_group(bbox)
    }

    /// The same before a group in `bbox`: what is drawn in that is told by itself.
    pub(crate) fn before_group(&mut self, bbox: Option<Rect>) -> bool {
        let Some(plain) = &mut self.plain else {
            return false;
        };
        plain.tries += SHAPE;
        let under = plain.count > 0 && bbox.is_none_or(|bbox| plain.is_in(bbox));
        if under {
            let each = |clip: &Clip| match clip {
                Clip::Path(path, _, tiles) => CLIP + PIECE * path.elements().len() as i64 + EDGE * tiles,
                _ => CLIP,
            };
            plain.tries -= TURN + self.clips.iter().map(each).sum::<i64>() + (plain.cells.len() / 32) as i64;
            if plain.tries <= 0 {
                // (A page of one over the other, or of too much: all is vello's from here on.)
                plain.pixels = 0.0;
            }
            // (It has been cut by the clips already.)
            self.clips.iter().for_each(|_| self.ctx.pop_clip());
            plain.flush(self.ctx, bbox.filter(|_| plain.pixels > 0.0).unwrap_or(ALL));
            for clip in std::mem::take(&mut self.clips) {
                match clip {
                    Clip::Rect(rect) => self.push_clip_rect(&rect),
                    Clip::Soft(rect) => self.push_clip_path(&ClipPath { path: rect.to_path(0.1), fill: FillRule::NonZero }),
                    Clip::Path(path, fill, _) => self.push_clip_path(&ClipPath { path, fill }),
                }
            }
        }
        under
    }
}
