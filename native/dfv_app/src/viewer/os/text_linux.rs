//! Words on Linux, with the names of `text.rs`: fontconfig, loaded at run time,
//! names the fonts (`find`), HarfBuzz's rules say where the glyphs stand
//! (`shape`) and swash gives their outlines. Without a font, or for a letter
//! that none has: the letters built in (`letters`), then a box. Never nothing.
//!
//! The looks are GTK's and Qt's: grey edges, blended as they blend them; glyphs
//! fitted to the rows of pixels by the font's own instructions, unless
//! fontconfig says otherwise, and not to the columns, where they stand on
//! quarters of a pixel. The line itself is on a whole pixel.
//!
//! A damaged font makes swash panic at worst: it is caught, that font is left
//! out and the words are laid out again. So is one that is cut short while it is
//! in use.

mod emoji;
mod find;
mod letters;
mod shape;
#[cfg(test)]
mod tests;

use std::cell::RefCell;
use std::collections::HashMap;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::rc::Rc;
use std::sync::Arc;

use swash::scale::outline::Outline;
use swash::scale::ScaleContext;
use swash::zeno::{Mask, Origin};

use self::find::{Found, Slot};
use self::shape::{Kept, Placed, Shaper, BOX, BUILT_IN};
use crate::viewer::chrome::clip;
use crate::viewer::render::{BackBuffer, Rect};
use crate::viewer::text::{lf_height, Align};

/// What is kept of drawn glyphs (bytes) and of lines laid out (glyphs) before
/// all of it is made afresh.
const GLYPHS: usize = 512 << 10;
const LINES: usize = 8192;

/// A glyph wider or higher than this many ems is a damaged one.
const VAST: f32 = 8.0;

/// Ask for the fonts now, on a thread of its own: for the program's start, so
/// that the first words needn't wait. `late` is called there, if the answer comes
/// when there are words already that did without it.
pub fn warm(late: fn()) {
    let _ = find::LATE.set(late);
    find::start();
}

/// The window's font at one size.
pub struct Font {
    pub dpi: u32,
    found: Arc<Found>,
    pen: RefCell<Pen>,
}

impl Font {
    /// 9 points at `dpi`. There is always one: the letters built in, at worst.
    pub fn new(dpi: u32) -> Option<Font> {
        #[cfg(test)]
        if let Some(found) = tests::instead() {
            return Some(Font::with(found, dpi));
        }
        Some(Font::with(find::found(), dpi))
    }

    fn with(found: Arc<Found>, dpi: u32) -> Font {
        let pen = RefCell::new(Pen::new(found.clone(), -lf_height(dpi) as f32));
        Font { dpi, found, pen }
    }

    /// False when fontconfig's answer came after this font was made without it.
    pub fn is_current(&self) -> bool {
        #[cfg(test)]
        if let Some(found) = tests::instead() {
            return Arc::ptr_eq(&found, &self.found);
        }
        !find::is_newer(&self.found)
    }

    pub fn width(&self, s: &str) -> i32 {
        if s.is_empty() {
            return 0;
        }
        self.pen.borrow_mut().line(s).width
    }

    /// The height of a line.
    pub fn height(&self) -> i32 {
        let pen = self.pen.borrow();
        pen.up + pen.down
    }
}

/// Words drawn into a back buffer (`BackBuffer::pixels`).
pub struct Painter<'a> {
    buf: &'a mut BackBuffer,
    font: &'a Font,
}

impl<'a> Painter<'a> {
    pub fn new(buf: &'a mut BackBuffer, font: &'a Font) -> Option<Painter<'a>> {
        Some(Painter { buf, font })
    }

    /// Draw `s` in `r` (client pixels), as one line. Too long, it ends with
    /// `…` on the left and is cut on both sides in the middle; the callers have
    /// shortened it before.
    pub fn text(&mut self, r: Rect, s: &str, colour: [u8; 3], align: Align) {
        let all = clip(r, Rect { x: 0, y: 0, w: self.buf.w, h: self.buf.h });
        if s.is_empty() || all.w <= 0 || all.h <= 0 {
            return;
        }
        let mut line = self.font.pen.borrow_mut().ready(s);
        if line.width > r.w && align == Align::Left {
            let short = self.font.elided(s, r.w);
            line = self.font.pen.borrow_mut().ready(&short);
        }
        let pen = &mut *self.font.pen.borrow_mut();
        let x = match align {
            Align::Left => r.x,
            Align::Centre => r.x + (r.w - line.width) / 2,
        };
        let foot = r.y + (r.h - pen.up - pen.down) / 2 + pen.up;
        let to = Canvas { w: self.buf.w, px: self.buf.pixels(), clip: all, colour };
        pen.draw(&line, (x + line.lead, foot), to);
    }
}

/// Where the glyphs go.
struct Canvas<'a> {
    w: i32,
    /// BGRX.
    px: &'a mut [u8],
    clip: Rect,
    colour: [u8; 3],
}

/// A line laid out.
#[derive(Default)]
struct Line {
    glyphs: Vec<Placed>,
    /// How far its first letter reaches to the left of where the line begins,
    /// and how wide it is from there to its end or to its last letter's.
    lead: i32,
    width: i32,
}

/// A drawn glyph: how much it covers (a byte) or its colours (BGRA) at `at` in `Pen::pool`.
#[derive(Clone, Copy, Default)]
struct Glyph {
    /// Its left from its place, and its top from the line, upwards.
    left: i32,
    top: i32,
    w: usize,
    h: usize,
    at: usize,
    coloured: bool,
}

/// Which font, which glyph, and how many quarters of a pixel to the right.
type Key = (u16, u16, u8);

/// What draws in one size.
struct Pen {
    found: Arc<Found>,
    /// Pixels to the em.
    size: f32,
    /// The window's font, a place in `Found::slots` or `BUILT_IN`; its height
    /// over the line and under it.
    first: u16,
    up: i32,
    down: i32,
    /// The font swash is working on, and how many it had to be spared.
    at: u16,
    left_out: u32,
    kept: Kept,
    scaling: ScaleContext,
    outline: Outline,
    lines: HashMap<Box<str>, Rc<Line>>,
    held: usize,
    glyphs: HashMap<Key, Glyph>,
    pool: Vec<u8>,
}

impl Pen {
    fn new(found: Arc<Found>, size: f32) -> Pen {
        let mut pen = Pen {
            found,
            size,
            first: BUILT_IN,
            up: 0,
            down: 0,
            at: BUILT_IN,
            left_out: 0,
            kept: Kept::default(),
            scaling: ScaleContext::with_max_entries(4),
            outline: Outline::new(),
            lines: HashMap::new(),
            held: 0,
            glyphs: HashMap::new(),
            pool: Vec::new(),
        };
        pen.take_first();
        pen
    }

    /// Take the window's font up.
    fn take_first(&mut self) {
        self.first = self.found.first().map_or(BUILT_IN, |i| i as u16);
        let small = self.size / letters::EM;
        let built_in = ((letters::UP + 2.0) * small, (letters::DOWN + 1.0) * small);
        let (up, down) = self.guarded(|pen| {
            let slot = pen.found.slots.get(pen.first as usize);
            let Some(face) = slot.and_then(Slot::face) else { return built_in };
            pen.at = pen.first;
            let m = face.font().metrics(&face.coords).scale(pen.size);
            (m.ascent, m.descent)
        });
        // Some fonts have room for two lines of marks: more than a button has.
        // (Rounded up, as FreeType does: a g reaches into the last row.)
        self.up = up.clamp(0.7 * self.size, 1.2 * self.size).ceil() as i32;
        self.down = down.clamp(0.15 * self.size, 0.45 * self.size).ceil() as i32;
    }

    /// `work`, and again without the font that made it panic.
    fn guarded<T>(&mut self, mut work: impl FnMut(&mut Pen) -> T) -> T {
        loop {
            self.at = BUILT_IN;
            let panic = match catch_unwind(AssertUnwindSafe(|| work(self))) {
                Ok(done) => return done,
                Err(panic) => panic,
            };
            if self.at >= BUILT_IN {
                resume_unwind(panic); // Not a font's fault.
            }
            self.leave_out(self.at);
        }
    }

    /// Without font `bad` from now on, and without all that was made of it.
    fn leave_out(&mut self, bad: u16) {
        self.found.slots[bad as usize].leave_out();
        self.left_out += 1;
        self.scaling = ScaleContext::with_max_entries(4);
        self.outline = Outline::new();
        self.kept = Kept::default();
        self.lines.clear();
        self.held = 0;
        self.glyphs.clear();
        self.pool.clear();
        if bad == self.first {
            self.take_first();
        }
    }

    /// Leave out the fonts of `line`, and the window's, whose files were cut
    /// short: what was read of them is no letters. True if there were any.
    fn cut_short(&mut self, line: &Line) -> bool {
        let mut fonts: Vec<u16> = line.glyphs.iter().map(|g| g.font).chain([self.first]).filter(|f| *f < BUILT_IN).collect();
        fonts.sort_unstable();
        fonts.dedup();
        fonts.retain(|f| self.found.slots[*f as usize].is_cut());
        fonts.iter().for_each(|f| self.leave_out(*f));
        !fonts.is_empty()
    }

    /// `s` laid out, now or before.
    fn line(&mut self, s: &str) -> Rc<Line> {
        if let Some(line) = self.lines.get(s) {
            return line.clone();
        }
        let line = loop {
            let line = self.guarded(|pen| pen.lay_out(s));
            if !self.cut_short(&line) {
                break Rc::new(line);
            }
        };
        self.held += line.glyphs.len() + s.len() / 16 + 8;
        if self.held > LINES {
            self.lines.clear();
            self.held = line.glyphs.len() + s.len() / 16 + 8;
        }
        self.lines.insert(s.into(), line.clone());
        line
    }

    /// As `line`, and its glyphs have been drawn once: a font that panics over
    /// one of them is left out here, not halfway through the line.
    fn ready(&mut self, s: &str) -> Rc<Line> {
        loop {
            let (line, left_out, mut new) = (self.line(s), self.left_out, false);
            for p in &line.glyphs {
                let (_, key) = place(p, 0);
                if !self.glyphs.contains_key(&key) {
                    self.guarded(|pen| pen.glyph(p, key));
                    new = true;
                }
            }
            if self.left_out == left_out && !(new && self.cut_short(&line)) {
                return line;
            }
        }
    }

    fn lay_out(&mut self, s: &str) -> Line {
        let found = self.found.clone();
        let mut shaper = Shaper {
            found: &found,
            first: self.first,
            size: self.size,
            kept: &mut self.kept,
            at: &mut self.at,
        };
        let (glyphs, end) = shaper.line(s);
        // A letter at the edge may reach over it (an f, a j): it isn't cut.
        let (mut from, mut to) = (0, end.ceil() as i32);
        let edge = if glyphs.len() > 4 { [0..2, glyphs.len() - 2..glyphs.len()] } else { [0..glyphs.len(), 0..0] };
        for p in edge.into_iter().flatten().map(|i| glyphs[i]) {
            let (x, key) = place(&p, 0);
            let g = self.glyph(&p, key);
            if g.w > 0 {
                from = from.min(x + g.left);
                to = to.max(x + g.left + g.w as i32);
            }
        }
        Line { glyphs, lead: -from, width: to - from }
    }

    fn draw(&mut self, line: &Line, (x, foot): (i32, i32), to: Canvas) {
        let Canvas { w, px, clip: r, colour } = to;
        let far = (VAST * self.size) as i32;
        let ink = [colour[2], colour[1], colour[0]];
        for p in &line.glyphs {
            let (x, key) = place(p, x);
            if x + far < r.x || x - far > r.x + r.w {
                continue;
            }
            let g = match self.glyphs.get(&key) {
                Some(g) => *g,
                None => self.guarded(|pen| pen.glyph(p, key)),
            };
            let (left, top) = (x + g.left, foot - p.y.round() as i32 - g.top);
            let (x0, x1) = (left.max(r.x), (left + g.w as i32).min(r.x + r.w));
            for y in top.max(r.y)..(top + g.h as i32).min(r.y + r.h) {
                if x0 >= x1 {
                    break;
                }
                let step = if g.coloured { 4 } else { 1 };
                let from = (g.at + (y - top) as usize * g.w * step) + (x0 - left) as usize * step;
                let n = (x1 - x0) as usize;
                let row = &mut px[(y * w + x0) as usize * 4..][..n * 4];
                let of = self.pool[from..from + n * step].chunks_exact(step);
                for (d, s) in row.chunks_exact_mut(4).zip(of) {
                    if g.coloured {
                        let rest = 255 - s[3] as u32;
                        d.iter_mut().zip(&s[..3]).for_each(|(d, s)| *d = (*s as u32 + div255(*d as u32 * rest)).min(255) as u8);
                    } else if s[0] > 0 {
                        let (a, rest) = (s[0] as u32, 255 - s[0] as u32);
                        d.iter_mut().zip(ink).for_each(|(d, c)| *d = div255(c as u32 * a + *d as u32 * rest) as u8);
                    }
                }
            }
        }
    }

    /// The glyph drawn, now or before.
    fn glyph(&mut self, p: &Placed, key: Key) -> Glyph {
        if let Some(g) = self.glyphs.get(&key) {
            return *g;
        }
        let drawn = self.drawn(key).filter(|(g, _)| g.w > 0 && g.h > 0);
        let (mut g, px) = drawn.unwrap_or_else(|| if p.alone { self.boxed(p.step) } else { Default::default() });
        if self.pool.len() + px.len() > GLYPHS {
            self.glyphs.clear();
            self.pool.clear();
        }
        g.at = self.pool.len();
        self.pool.extend_from_slice(&px);
        self.glyphs.insert(key, g);
        g
    }

    /// The glyph's pixels; None when the font hasn't got it after all.
    fn drawn(&mut self, (font, id, quarters): Key) -> Option<(Glyph, Vec<u8>)> {
        let shift = quarters as f32 / 4.0;
        if font == BUILT_IN {
            return Some(self.built_in(id, shift));
        }
        let found = self.found.clone();
        let slot = found.slots.get(font as usize)?;
        let face = slot.face()?;
        self.at = font;
        if let Some(strike) = face.strike {
            if let Some(picture) = strike.picture(&face.font(), id) {
                let by = self.size / strike.em as f32;
                let (w, h, px) = picture.scaled(by);
                let near = |v: i8| (v as f32 * by).round() as i32;
                return Some((Glyph { left: near(picture.left), top: near(picture.top), w, h, at: 0, coloured: true }, px));
            }
        }
        let mut scaler = self.scaling.builder(face.font()).size(self.size).hint(slot.hint).normalized_coords(&face.coords).build();
        if !scaler.scale_outline_into(id, &mut self.outline) || self.outline.points().is_empty() {
            return None;
        }
        let b = self.outline.bounds();
        let vast = VAST * self.size;
        if ![b.min.x, b.min.y, b.max.x, b.max.y].iter().all(|v| v.abs() < vast) {
            return None;
        }
        // (`inspect` has it work out the size: without, `top` would be the bottom.)
        let mask = &mut Mask::new(self.outline.path());
        let (px, place) = mask.origin(Origin::BottomLeft).offset((shift, 0.0)).inspect(|_, _, _| ()).render();
        let g = Glyph { left: place.left, top: place.top, w: place.width as usize, h: place.height as usize, at: 0, coloured: false };
        Some((g, px))
    }

    /// A letter of the program's own: squares, their edges grey where they
    /// don't meet the pixels.
    fn built_in(&self, id: u16, shift: f32) -> (Glyph, Vec<u8>) {
        let big = self.size / letters::EM;
        let up = (letters::UP * big).ceil();
        let w = (letters::STEP * big + shift).ceil() as usize;
        let h = (up + letters::DOWN * big).ceil() as usize;
        let mut cover = vec![0f32; w * h];
        for (x, y) in letters::pixels(id) {
            let (x0, y0) = (x as f32 * big + shift, up + (y as f32 - letters::UP) * big);
            let (x1, y1) = (x0 + big, y0 + big);
            for v in y0 as usize..(y1.ceil() as usize).min(h) {
                for u in x0 as usize..(x1.ceil() as usize).min(w) {
                    let part = |p: usize, from: f32, to: f32| (to.min(p as f32 + 1.0) - from.max(p as f32)).max(0.0);
                    cover[v * w + u] += part(u, x0, x1) * part(v, y0, y1);
                }
            }
        }
        let px = cover.into_iter().map(|c| (c.min(1.0) * 255.0).round() as u8).collect();
        (Glyph { left: 0, top: up as i32, w, h, at: 0, coloured: false }, px)
    }

    /// The box for a letter that no font has.
    fn boxed(&self, step: f32) -> (Glyph, Vec<u8>) {
        let line = (self.size / 14.0).round().max(1.0) as usize;
        let w = ((step - 0.15 * self.size).round() as usize).clamp(3 * line, 3 * self.size as usize + 3);
        let h = ((0.72 * self.size).round() as usize).max(3 * line);
        let edge = |i: usize, n: usize| i < line || i + line >= n;
        let px = (0..w * h).map(|i| if edge(i % w, w) || edge(i / w, h) { 255 } else { 0 }).collect();
        (Glyph { left: line as i32, top: h as i32, w, h, at: 0, coloured: false }, px)
    }
}

/// Where on the line of pixels a glyph goes that is laid out from `x`, and which one it is.
fn place(p: &Placed, x: i32) -> (i32, Key) {
    if p.font == BOX {
        // All boxes of one width are one glyph.
        return (x.saturating_add(p.x.round() as i32), (BOX, (p.step * 4.0) as u16, 0));
    }
    let quarters = (p.x * 4.0).round() as i32;
    (x.saturating_add(quarters >> 2), (p.font, p.id, (quarters & 3) as u8))
}

fn div255(v: u32) -> u32 {
    (v + 127) / 255
}
