//! The crop box on the picture: drawn over it, moved, resized and turned
//! (`Canvas`, deep_field_viewer.py 682-930). `cropbox` does the geometry; here
//! are the pointer, the wheel, the keys and the pixels.
//!
//! The functions want to know only where the picture is (`Place`) and what the
//! pointer did; `impl Tool` at the end puts them into the window. What the box
//! doesn't take is the viewer's: moving the picture, zooming, a double click.
//! Lengths are 1.1.0's, for 96 dpi, and grow with the dpi.
//!
//! Not 1.1.0's (2026-12-22): a touchpad's small steps with Shift or Ctrl count
//! as the part of a notch that they are (there each was a whole one), and the
//! second press of a double click on the box takes hold of it like the first.

use dfv_engine::export::geometry::is_level;
use dfv_engine::text::round_half_even;

use super::cropbox::{CropBox, Grip, CORNERS, EDGES};
use super::slot::{Desk, News, Shown, Took, Tool};
use crate::viewer::chrome::clip;
use crate::viewer::os::{Cursor, Key, Mods, Pointer};
use crate::viewer::render::{BackBuffer, Rect};
use crate::viewer::view::View;

/// So near the turn handle, a corner or a free box's edge is on it.
const NEAR_HANDLE: f64 = 12.0;
const NEAR_CORNER: f64 = 10.0;
const NEAR_EDGE: f64 = 6.0;
/// The turn handle's stalk, out from the middle of the top edge, and the
/// radius of the disc at its end.
const STALK: f64 = 28.0;
const DISC: f64 = 7.0;
/// Half the side of the squares on the corners, and on a free box's edges.
const CORNER: f64 = 4.0;
const EDGE: f64 = 3.5;
/// Half the width of the outline, and of the thin lines, which are also those
/// around the disc and the squares.
const OUTLINE: f64 = 0.75;
const THIN: f64 = 0.5;
/// A dash of the trim line; the gap after it is half as long.
const DASH: f64 = 4.0;

const BLACK: [u8; 3] = [0; 3];
const WHITE: [u8; 3] = [255; 3];
const AMBER: [u8; 3] = [0xff, 0xd1, 0x66];
/// How strong the shade around the box is, of 255, and the lines at the thirds.
const SHADE: f64 = 170.0;
const THIRDS: f64 = 110.0;

/// Where the picture is in the window: all that a place on it depends on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    /// In client pixels, as the pointer's positions are.
    pub canvas: Rect,
    pub view: View,
    pub dpi: u32,
}

impl Place {
    /// A pixel at 96 dpi.
    fn px(&self) -> f64 {
        self.dpi.max(1) as f64 / 96.0
    }

    fn to_picture(self, x: f64, y: f64) -> (f64, f64) {
        let c = self.canvas;
        self.view.to_image(x - c.x as f64, y - c.y as f64, c.w as f64, c.h as f64)
    }

    fn to_window(self, x: f64, y: f64) -> (f64, f64) {
        let c = self.canvas;
        let (x, y) = self.view.to_widget(x, y, c.w as f64, c.h as f64);
        (c.x as f64 + x, c.y as f64 + y)
    }
}

/// What of the box is under the pointer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Part {
    Handle,
    /// A corner, or an edge of a free box.
    Side(Grip),
    Inside,
}

/// What the pointer does with the box while the button is held.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Drag {
    /// The box's middle is so far from the pointer, in the picture's pixels.
    Move(f64, f64),
    /// The middle and the width it had before.
    Turn((f64, f64, f64)),
    /// The place across from the grip, which stays where it is.
    Size((f64, f64), Grip),
}

#[derive(Default)]
pub struct Overlay {
    /// None: there is no crop. Whoever puts another one here while it is dragged
    /// calls `release`: else the drag goes on from where the old one stood.
    pub crop: Option<CropBox>,
    /// Lines at the thirds.
    pub thirds: bool,
    /// The trim line's place, as shares of the box's width and height
    /// (`Model::trim_line`).
    pub safe: Option<(f64, f64)>,
    /// A save is running: the box stays as it is.
    pub locked: bool,
    /// The pointer keeps the shape it had when it took hold.
    drag: Option<(Drag, Cursor)>,
    /// What the wheel has turned since the last whole notch.
    rolled: i32,
}

/// Python's `round(x, digits)` (see `text::round4`).
fn rounded(x: f64, digits: usize) -> f64 {
    format!("{x:.digits$}").parse().unwrap_or(x)
}

impl Overlay {
    /// What of the box is at (x, y); None: nothing, or it can't be changed now.
    pub fn hit(&self, at: &Place, x: f64, y: f64) -> Option<Part> {
        let look = self.look(at).filter(|_| !self.locked)?;
        let (u, v) = look.own(x, y);
        let (w, h) = look.half;
        let near = |(pu, pv): (f64, f64), far: f64| {
            let (du, dv, far) = (u - pu, v - pv, far * look.px);
            du * du + dv * dv <= far * far
        };
        if near((0.0, look.handle), NEAR_HANDLE) {
            return Some(Part::Handle);
        }
        let corner = CORNERS.iter().find(|(fu, fv)| near((fu * w, fv * h), NEAR_CORNER));
        let edge = EDGES.iter().filter(|_| look.free).find(|&&(fu, fv)| {
            let (off, along, length) = if fu == 0.0 { (v - fv * h, u, w) } else { (u - fu * w, v, h) };
            off.abs() <= NEAR_EDGE * look.px && along.abs() <= length
        });
        match corner.or(edge) {
            Some(&grip) => Some(Part::Side(grip)),
            None => (u.abs() <= w && v.abs() <= h).then_some(Part::Inside),
        }
    }

    /// The pointer's shape at (x, y); None: the viewer's.
    pub fn cursor(&self, at: &Place, x: f64, y: f64) -> Option<Cursor> {
        if let Some((_, cursor)) = self.drag {
            return Some(cursor);
        }
        let part = self.hit(at, x, y)?;
        let level = self.crop.as_ref().is_some_and(|b| is_level(b.angle));
        Some(match part {
            Part::Handle => Cursor::Hand,
            Part::Inside => Cursor::Move,
            Part::Side(_) if !level => Cursor::Cross,
            Part::Side((fu, fv)) if fu * fv > 0.0 => Cursor::SizeNwSe,
            Part::Side((fu, fv)) if fu * fv < 0.0 => Cursor::SizeNeSw,
            Part::Side((fu, _)) if fu == 0.0 => Cursor::SizeVertical,
            Part::Side(_) => Cursor::SizeHorizontal,
        })
    }

    /// The button goes down at (x, y). False: not on the box.
    pub fn press(&mut self, at: &Place, x: f64, y: f64) -> bool {
        self.drag = None;
        let (part, cursor) = (self.hit(at, x, y), self.cursor(at, x, y));
        let (Some(b), Some(part), Some(cursor)) = (&self.crop, part, cursor) else { return false };
        let (ix, iy) = at.to_picture(x, y);
        let drag = match part {
            Part::Inside => Drag::Move(ix - b.cx, iy - b.cy),
            Part::Handle => Drag::Turn((b.cx, b.cy, b.w)),
            Part::Side(grip) => Drag::Size(b.point((-grip.0, -grip.1)), grip),
        };
        self.drag = Some((drag, cursor));
        true
    }

    /// The box is held.
    pub fn held(&self) -> bool {
        self.drag.is_some()
    }

    /// The pointer moved to (x, y) with the button held. When there is no box
    /// any more, or a save has locked it, that ends it.
    pub fn drag(&mut self, at: &Place, x: f64, y: f64, shift: bool) {
        let drag = self.drag.filter(|_| !self.locked);
        let (Some(b), Some((drag, _))) = (&mut self.crop, drag) else { return self.release() };
        let (ix, iy) = at.to_picture(x, y);
        match drag {
            Drag::Move(dx, dy) => b.place(ix - dx, iy - dy, b.w),
            Drag::Turn(keep) => {
                let angle = (iy - keep.1).atan2(ix - keep.0).to_degrees() + 90.0;
                let angle = if shift { round_half_even(angle / 15.0) * 15.0 } else { rounded(angle, 1) };
                b.set_angle(angle, Some(keep));
            }
            Drag::Size(anchor, grip) if b.free => b.drag_free(anchor, grip, ix, iy),
            Drag::Size(anchor, grip) if grip.0 * grip.1 != 0.0 => b.drag_corner(anchor, grip, ix, iy),
            // The edge of a box that isn't free any more.
            Drag::Size(..) => self.release(),
        }
    }

    pub fn release(&mut self) {
        self.drag = None;
    }

    /// Shift makes the box larger or smaller, Ctrl turns it. `delta`: 120 for a
    /// notch, away from the user. False: not the box's.
    pub fn wheel(&mut self, delta: i32, mods: Mods) -> bool {
        let mine = !self.locked && (mods.shift || mods.ctrl);
        let Some(b) = self.crop.as_mut().filter(|_| mine) else { return false };
        if delta.signum() != self.rolled.signum() {
            self.rolled = 0;
        }
        self.rolled += delta.clamp(-1200, 1200);
        while self.rolled.abs() >= 120 {
            let up = self.rolled > 0;
            self.rolled -= if up { 120 } else { -120 };
            if mods.ctrl {
                b.set_angle(rounded(b.angle + if up { 0.5 } else { -0.5 }, 2), None);
            } else {
                b.place(b.cx, b.cy, b.w * if up { 0.95 } else { 1.0 / 0.95 });
            }
        }
        true
    }

    /// The arrows move it by a pixel of the screen or ten, the brackets turn it.
    /// False: not the box's.
    pub fn key(&mut self, at: &Place, key: Key, shift: bool) -> bool {
        let Some(b) = self.crop.as_mut().filter(|_| !self.locked) else { return false };
        let step = if shift { 10.0 } else { 1.0 } * at.px() / at.view.zoom;
        let turned = |by: f64| rounded(b.angle + by, 2);
        match key {
            Key::Left => b.place(b.cx - step, b.cy, b.w),
            Key::Right => b.place(b.cx + step, b.cy, b.w),
            Key::Up => b.place(b.cx, b.cy - step, b.w),
            Key::Down => b.place(b.cx, b.cy + step, b.w),
            Key::Char('[') => b.set_angle(turned(-0.1), None),
            Key::Char(']') => b.set_angle(turned(0.1), None),
            Key::Char('{') => b.set_angle(turned(-1.0), None),
            Key::Char('}') => b.set_angle(turned(1.0), None),
            _ => return false,
        }
        true
    }

    /// How it is drawn there now; None: there is none.
    pub fn look(&self, at: &Place) -> Option<Look> {
        let b = self.crop.as_ref()?;
        let (zoom, px, canvas) = (at.view.zoom, at.px(), at.canvas);
        let half = (b.w * zoom / 2.0, b.h * zoom / 2.0);
        let mut look = Look {
            middle: at.to_window(b.cx, b.cy),
            right: b.axes().0,
            half,
            px,
            handle: -half.1 - STALK * px,
            free: b.free,
            thirds: self.thirds,
            trim: self.safe.filter(|&(fu, fv)| fu > 0.0 && fv > 0.0 && half.0 * (1.0 - fu) >= 2.0 * px).map(|(fu, fv)| (half.0 * fu, half.1 * fv)),
        };
        // No room for the handle out there: just inside then.
        let (x, y) = look.point(0.0, look.handle);
        let fits = |from: f64, size: i32| from >= DISC * px && from <= size as f64 - DISC * px;
        if !(fits(x - canvas.x as f64, canvas.w) && fits(y - canvas.y as f64, canvas.h)) {
            look.handle = -half.1 + (STALK * px).min(half.1 * 0.6);
        }
        Some(look)
    }

    /// Do `change` to it. Gives what came of that, and what is to be drawn again.
    pub fn change<R>(&mut self, at: &Place, change: impl FnOnce(&mut Overlay) -> R) -> (R, Vec<Rect>) {
        let before = self.look(at);
        let got = change(self);
        (got, changed(before, self.look(at), at.canvas))
    }

    /// Draw `part` of it over the picture.
    pub fn draw_part(&self, at: &Place, buf: &mut BackBuffer, part: Rect) {
        if let Some(look) = self.look(at) {
            look.draw(buf, clip(part, at.canvas));
        }
    }
}

// ------------------------------------------------------------------ the pixels

/// The box as it is drawn, in pixels of the window. Its own places are (u, v):
/// from its middle, u to its right and v down, however it is turned.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    middle: (f64, f64),
    /// Its own right; its own down is (-y, x).
    right: (f64, f64),
    /// Half its width and height.
    half: (f64, f64),
    /// A pixel at 96 dpi.
    px: f64,
    /// The turn handle is at (0, handle).
    handle: f64,
    free: bool,
    thirds: bool,
    /// Half the trim line's width and height.
    trim: Option<(f64, f64)>,
}

impl Look {
    fn point(&self, u: f64, v: f64) -> (f64, f64) {
        let ((x, y), (c, s)) = (self.middle, self.right);
        (x + u * c - v * s, y + u * s + v * c)
    }

    fn own(&self, x: f64, y: f64) -> (f64, f64) {
        let ((dx, dy), (c, s)) = ((x - self.middle.0, y - self.middle.1), self.right);
        (dx * c + dy * s, dy * c - dx * s)
    }

    fn line(&self, y: i32) -> Line {
        // (Of pixel 0; each is meant by its middle.)
        let (u, v) = self.own(0.5, y as f64 + 0.5);
        Line { u, v, right: self.right }
    }

    /// Draw `part` of it, as it is when all of it is drawn: a pixel depends on
    /// its place alone. (Only +, -, *, /, floor and sqrt, which give the same bits on
    /// every system.)
    fn draw(&self, buf: &mut BackBuffer, part: Rect) {
        let part = clip(part, Rect { x: 0, y: 0, w: buf.w, h: buf.h });
        if part.w == 0 {
            return;
        }
        // The squares: their middles and half their sides.
        let (w, h) = self.half;
        let squares = CORNERS.map(|g| (g, CORNER)).into_iter().chain(EDGES.map(|g| (g, EDGE)).into_iter().filter(|_| self.free));
        let squares: Vec<_> = squares.map(|((fu, fv), side)| (self.point(fu * w, fv * h), side)).collect();
        let handle = self.point(0.0, self.handle);
        let stride = buf.stride();
        let pixels = buf.pixels();
        for y in part.y..part.y + part.h {
            let from = y as usize * stride + part.x as usize * 4;
            let mut row = Row { line: self.line(y), x: part.x, pixels: &mut pixels[from..from + part.w as usize * 4] };
            self.draw_lines(&mut row);
            let y = y as f64 + 0.5;
            // A black edge around white, each smooth to the outside.
            for (r, colour) in [((DISC + THIN) * self.px, BLACK), ((DISC - THIN) * self.px, WHITE)] {
                let dy = y - handle.1;
                if dy.abs() < r + 0.5 {
                    row.paint(row.pixels_in((handle.0 - r - 1.0, handle.0 + r)), colour, 255.0, |x| {
                        let dx = x + 0.5 - handle.0;
                        r + 0.5 - (dx * dx + dy * dy).sqrt()
                    });
                }
            }
            for &((cx, cy), side) in &squares {
                for (r, colour) in [((side + THIN) * self.px, BLACK), ((side - THIN) * self.px, WHITE)] {
                    let high = (r + 0.5 - (y - cy).abs()).min(1.0);
                    if high > 0.0 {
                        row.paint(row.pixels_in((cx - r - 1.0, cx + r)), colour, 255.0, |x| high * (r + 0.5 - (x + 0.5 - cx).abs()).clamp(0.0, 1.0));
                    }
                }
            }
        }
    }

    /// The shade and the lines in one row.
    fn draw_lines(&self, row: &mut Row) {
        let line = row.line;
        let (half, px) = (self.half, self.px);
        let [left, right] = row.along(half, 0.5);
        shade(&mut row.pixels[..left.start * 4]);
        shade(&mut row.pixels[right.end * 4..]);
        for part in [left, right] {
            row.paint(part, BLACK, SHADE, |x| 0.5 + line.outside(x, half));
        }

        let thin = THIN * px + 0.5;
        if self.thirds {
            let inside = line.within((half.0 + 0.5, half.1 + 0.5));
            for third in [-1.0 / 3.0, 1.0 / 3.0] {
                let (u, v) = (third * half.0, third * half.1);
                let part = both(line.between_u(u - thin, u + thin), inside);
                row.paint(row.pixels_in(part), WHITE, THIRDS, |x| (thin - (line.at(x).0 - u).abs()).min(0.5 - line.outside(x, half)));
                let part = both(line.between_v(v - thin, v + thin), inside);
                row.paint(row.pixels_in(part), WHITE, THIRDS, |x| (thin - (line.at(x).1 - v).abs()).min(0.5 - line.outside(x, half)));
            }
        }

        if let Some(trim) = self.trim {
            for part in row.along(trim, thin) {
                row.paint(part, AMBER, 255.0, |x| {
                    let ((u, v), (w, h)) = (line.at(x), trim);
                    // How far along the line, clockwise from its top left corner.
                    let along = match v.abs() - h > u.abs() - w {
                        true if v < 0.0 => w + u,
                        true => 3.0 * w + 2.0 * h - u,
                        false if u > 0.0 => 2.0 * w + h + v,
                        false => 4.0 * w + 3.0 * h - v,
                    };
                    let (dash, period) = (DASH * px, 1.5 * DASH * px);
                    // From the middle of the nearest dash.
                    let off = along - dash / 2.0;
                    let off = off - (off / period + 0.5).floor() * period;
                    (thin - line.outside(x, trim).abs()).min(dash / 2.0 + 0.5 - off.abs())
                });
            }
        }

        let thick = OUTLINE * px + 0.5;
        for part in row.along(half, thick) {
            row.paint(part, WHITE, 255.0, |x| thick - line.outside(x, half).abs());
        }
        let (from, to) = (self.handle.min(-half.1), self.handle.max(-half.1));
        let part = both(line.between_u(-thick, thick), line.between_v(from - 0.5, to + 0.5));
        row.paint(row.pixels_in(part), WHITE, 255.0, |x| {
            let (u, v) = line.at(x);
            (thick - u.abs()).min(v - from + 0.5).min(to + 0.5 - v)
        });
    }
}

/// From where to where along a row, in pixels.
type Span = (f64, f64);
const NOTHING: Span = (f64::MAX, f64::MIN);

fn both(a: Span, b: Span) -> Span {
    let (from, to) = (a.0.max(b.0), a.1.min(b.1));
    if from > to { NOTHING } else { (from, to) }
}

/// A row of the window in the box's own places: pixel x is at
/// (u + x * right.0, v - x * right.1).
#[derive(Clone, Copy)]
struct Line {
    u: f64,
    v: f64,
    right: (f64, f64),
}

impl Line {
    fn at(&self, x: f64) -> (f64, f64) {
        (self.u + x * self.right.0, self.v - x * self.right.1)
    }

    /// How far pixel x is outside a rectangle with these halves; below 0: inside.
    fn outside(&self, x: f64, (w, h): (f64, f64)) -> f64 {
        let (u, v) = self.at(x);
        (u.abs() - w).max(v.abs() - h)
    }

    fn between_u(&self, from: f64, to: f64) -> Span {
        between(self.u, self.right.0, from, to)
    }

    fn between_v(&self, from: f64, to: f64) -> Span {
        between(self.v, -self.right.1, from, to)
    }

    /// Inside a rectangle with these halves.
    fn within(&self, (w, h): (f64, f64)) -> Span {
        both(self.between_u(-w, w), self.between_v(-h, h))
    }
}

/// Where `start + x * step` is between `from` and `to`.
fn between(start: f64, step: f64, from: f64, to: f64) -> Span {
    if from > to {
        return NOTHING;
    }
    if step == 0.0 {
        return if (from..=to).contains(&start) { (f64::MIN, f64::MAX) } else { NOTHING };
    }
    let (a, b) = ((from - start) / step, (to - start) / step);
    (a.min(b), a.max(b))
}

/// The pixels of a row that are to be drawn, the first of them pixel `x`.
struct Row<'a> {
    line: Line,
    x: i32,
    pixels: &'a mut [u8],
}

impl Row<'_> {
    fn index(&self, x: f64) -> usize {
        (x - self.x as f64).clamp(0.0, (self.pixels.len() / 4) as f64) as usize
    }

    /// All its pixels in a span; one more at an end does no harm, one less would.
    fn pixels_in(&self, span: Span) -> std::ops::Range<usize> {
        let start = self.index(span.0.floor());
        start..self.index(span.1.floor() + 1.0).max(start)
    }

    /// What lies less than `r` from the sides of a rectangle with these halves:
    /// left and right of its inside, or all in the first if there is none here.
    fn along(&self, (w, h): (f64, f64), r: f64) -> [std::ops::Range<usize>; 2] {
        let outer = self.pixels_in(self.line.within((w + r, h + r)));
        let inner = self.line.within((w - r, h - r));
        let (from, to) = (self.index(inner.0.floor() + 1.0), self.index(inner.1.floor()));
        if from >= to {
            return [outer.clone(), outer.end..outer.end];
        }
        [outer.start..from.max(outer.start), to.min(outer.end)..outer.end]
    }

    /// `colour` over some pixels: `strength` of 255 where `cover` gives 1 or
    /// more, less where it gives less, for each pixel's x.
    fn paint(&mut self, part: std::ops::Range<usize>, colour: [u8; 3], strength: f64, cover: impl Fn(f64) -> f64) {
        let first = self.x as f64 + part.start as f64;
        for (i, p) in self.pixels[part.start * 4..part.end * 4].chunks_exact_mut(4).enumerate() {
            let a = (cover(first + i as f64).clamp(0.0, 1.0) * strength + 0.5) as u32;
            for (p, c) in p.iter_mut().zip([colour[2], colour[1], colour[0]]) {
                *p = ((*p as u32 * (255 - a) + c as u32 * a + 127) / 255) as u8;
            }
        }
    }
}

/// `paint` with black, `SHADE` strong, for whole stretches: a third of each byte.
fn shade(pixels: &mut [u8]) {
    for p in pixels {
        *p = ((*p as u16 + 1) * 171 >> 9) as u8;
    }
}

// ------------------------------------------------------------------ what changed

/// Rows next to each other that need about the same pixels drawn again: from
/// where to where left of the box's inside and right of it.
struct Band {
    y: i32,
    h: i32,
    sides: [(i32, i32); 2],
    /// How many pixels they need, each row its own.
    need: i64,
}

/// What of the canvas is to be drawn again when the box looked like `before`
/// and now like `after`: at most some twenty pieces along its sides, or with
/// lines in the box all of it. No pixel outside them is another than before.
pub fn changed(before: Option<Look>, after: Option<Look>, canvas: Rect) -> Vec<Rect> {
    // (In a very low window it has less than no height.)
    let canvas = Rect { w: canvas.w.max(0), h: canvas.h.max(0), ..canvas };
    let looks = match (before, after) {
        _ if before == after => return Vec::new(),
        (Some(a), Some(b)) => [a, b],
        _ => return vec![canvas],
    };
    let column = |x: f64| x.clamp(canvas.x as f64, (canvas.x + canvas.w) as f64) as i32;
    let width = |sides: &[(i32, i32); 2]| sides.iter().map(|s| (s.1 - s.0) as i64).sum::<i64>();
    let mut bands: Vec<Band> = Vec::new();
    for y in canvas.y..canvas.y + canvas.h {
        let [a, b] = looks.map(|look| {
            // (The squares stand out over the line, at most by their diagonal.)
            let r = (CORNER + THIN) * 1.5 * look.px + 1.0;
            let (line, (w, h)) = (look.line(y), look.half);
            let hollow = !look.thirds && look.trim.is_none();
            (line.within((w + r, h + r)), if hollow { line.within((w - r, h - r)) } else { NOTHING })
        });
        let (from, to) = (column(a.0 .0.min(b.0 .0).floor()), column(a.0 .1.max(b.0 .1).floor() + 1.0));
        let inside = both(a.1, b.1);
        let sides = if inside.1 > inside.0 {
            [(from, column(inside.0.ceil())), (column(inside.1.floor() + 1.0), to)]
        } else {
            [(from, to), (0, 0)]
        };
        let sides = sides.map(|s| if s.0 < s.1 { s } else { (0, 0) });
        let need = width(&sides);
        if let Some(band) = bands.last_mut() {
            let joined = [0, 1].map(|i| (sides[i].0.min(band.sides[i].0), sides[i].1.max(band.sides[i].1)));
            let alike = sides.iter().zip(&band.sides).all(|(a, b)| (a.0 < a.1) == (b.0 < b.1));
            if alike && (band.h < canvas.h / 6 || 2 * width(&joined) * (band.h as i64 + 1) <= 3 * (band.need + need)) {
                *band = Band { h: band.h + 1, sides: joined, need: band.need + need, ..*band };
                continue;
            }
        }
        bands.push(Band { y, h: 1, sides, need });
    }
    // The turn handle with its stalk.
    let ends = looks.map(|look| [look.point(0.0, look.handle), look.point(0.0, -look.half.1)]);
    let r = (DISC + THIN) * looks[0].px.max(looks[1].px) + 1.0;
    let least = |of: fn(&(f64, f64)) -> f64| ends.iter().flatten().map(of).fold(f64::MAX, f64::min) - r;
    let most = |of: fn(&(f64, f64)) -> f64| ends.iter().flatten().map(of).fold(f64::MIN, f64::max) + r;
    let (x, y) = (least(|p| p.0).floor() as i32, least(|p| p.1).floor() as i32);
    let handle = Rect { x, y, w: (most(|p| p.0).ceil() as i32).saturating_sub(x), h: (most(|p| p.1).ceil() as i32).saturating_sub(y) };

    let pieces = bands.iter().flat_map(|b| b.sides.map(|(x, to)| Rect { x, y: b.y, w: to - x, h: b.h }));
    pieces.chain([clip(handle, canvas)]).filter(|r| r.w > 0 && r.h > 0).collect()
}

// ------------------------------------------------------------------ in the window

impl From<&Shown> for Place {
    fn from(shown: &Shown) -> Place {
        Place { canvas: shown.canvas, view: shown.view, dpi: shown.dpi }
    }
}

/// Taken if it was the box's, with these pieces to be drawn again.
fn took(mine: bool, pieces: Vec<Rect>, desk: &mut Desk) -> Took {
    pieces.into_iter().for_each(|r| desk.redraw(r));
    if mine { Took::Yes } else { Took::No }
}

impl Tool for Overlay {
    fn draw(&mut self, buf: &mut BackBuffer, part: Rect, shown: &Shown) {
        self.draw_part(&shown.into(), buf, part);
    }

    /// (The box's handles are wanted at the edges.)
    fn hides_arrows(&self) -> bool {
        self.crop.is_some()
    }

    fn pointer(&mut self, what: Pointer, x: i32, y: i32, mods: Mods, desk: &mut Desk) -> Took {
        let (at, x, y) = (Place::from(&desk.shown), x as f64, y as f64);
        match what {
            Pointer::Press | Pointer::DoubleClick if self.press(&at, x, y) => Took::Yes,
            Pointer::Move if self.held() => {
                let ((), pieces) = self.change(&at, |o| o.drag(&at, x, y, mods.shift));
                took(true, pieces, desk)
            }
            Pointer::Release if self.held() => {
                self.release();
                Took::Yes
            }
            _ => Took::No,
        }
    }

    fn cursor(&self, x: i32, y: i32, shown: &Shown) -> Option<Cursor> {
        Overlay::cursor(self, &shown.into(), x as f64, y as f64)
    }

    fn wheel(&mut self, _: i32, _: i32, delta: i32, mods: Mods, desk: &mut Desk) -> Took {
        let (mine, pieces) = self.change(&Place::from(&desk.shown), |o| o.wheel(delta, mods));
        took(mine, pieces, desk)
    }

    fn key(&mut self, key: Key, mods: Mods, _: bool, desk: &mut Desk) -> Took {
        let at = Place::from(&desk.shown);
        let (mine, pieces) = self.change(&at, |o| o.key(&at, key, mods.shift));
        took(mine, pieces, desk)
    }

    fn news(&mut self, news: News, _: &mut Desk) {
        if matches!(news, News::Lost | News::Picture) {
            self.release();
        }
    }
}

#[cfg(test)]
mod tests;
