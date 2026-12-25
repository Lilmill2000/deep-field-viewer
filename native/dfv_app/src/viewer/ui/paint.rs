//! Drawing the controls, and the system's font as `Letters`.
//!
//! `draw` goes through the tree once and gives every node to the file of its
//! control; groups, labels and the progress bar are drawn here. All of them
//! draw with an `Ink`, which keeps to the column: also words, half of which are
//! above its top.

use std::cell::RefCell;
use std::collections::HashMap;

use super::layout::{wrap, RING, TITLE_PAD};
use super::style::{Role, Style};
use super::{button, combo, edit, scroll, slider, Control, Letters, Line, Tree};
use crate::viewer::arrows::{over, seg_dist};
use crate::viewer::chrome::clip;
use crate::viewer::render::{BackBuffer, Rect};
use crate::viewer::text::{Align, Font, Painter};

/// Draw the tree where `layout::place` put it; nothing outside `area`, which is
/// the whole column or the part of it that changed.
pub fn draw(tree: &Tree, area: Rect, style: &Style, letters: &mut dyn Letters, buf: &mut BackBuffer) {
    let list = combo::place(tree, None, style, letters).unwrap_or_default();
    let ink = &mut Ink::new(style, letters, buf, area);
    let area = ink.area;
    // (What is all under the open list needn't be drawn first.)
    let under = |r: Rect| clip(r, list) == r;
    if !under(area) {
        ink.fill(area, ink.colour(Role::Window));
    }
    for (i, n) in tree.nodes.iter().enumerate() {
        let r = tree.scrolled(n.rect);
        ink.area = clip(area_of(tree, i, style), area);
        if ink.area.w == 0 || ink.area.h == 0 || under(ink.area) || !tree.seen(i) {
            continue;
        }
        let look = Look::of(tree, i);
        match &n.control {
            Control::Group { on } => {
                let title = tree.scrolled(n.hit);
                let frame = Rect { y: title.y + title.h, h: r.h - title.h, ..r };
                ink.frame(frame, style.line(), style.faint());
                // (A title that has just become longer has no room yet: not over what is below.)
                ink.area = clip(ringed(title, style), ink.area);
                match on {
                    Some(_) => button::draw(tree, i, title, look, ink),
                    None => {
                        let pad = ink.px(TITLE_PAD);
                        ink.lines(Rect { y: title.y + pad, ..title }, &n.words, look.words(n.role));
                    }
                }
            }
            Control::Label => ink.lines(r, &n.words, look.words(n.role)),
            Control::Button | Control::Tick { .. } | Control::Radio { .. } => button::draw(tree, i, r, look, ink),
            Control::Combo { .. } => combo::draw(tree, i, r, look, ink),
            Control::Field { .. } | Control::Number { .. } => edit::draw(tree, i, r, look, ink),
            Control::Slider { .. } => slider::draw(tree, i, r, look, ink),
            Control::Progress { percent } => {
                ink.fill(r, ink.colour(Role::Field));
                if ink.colour(Role::Field) == ink.colour(Role::Window) {
                    // (A contrast theme: else nobody sees how far it still has to go.)
                    ink.frame(r, style.line(), ink.colour(Role::Frame));
                }
                // How far; or, when nobody knows, a piece that stands in the middle.
                let done = match percent {
                    Some(p) => Rect { w: r.w * (*p).min(100) as i32 / 100, ..r },
                    None => Rect { x: r.x + r.w * 3 / 8, w: r.w / 4, ..r },
                };
                ink.fill(done, ink.colour(Role::Highlight));
            }
        }
    }
    ink.area = area;
    ink.flush();
    scroll::draw(tree, ink);
    if let Some(i) = tree.open() {
        combo::draw_list(tree, i, ink);
    }
}

/// All that node `i` can draw on, where it is on the screen now: the `area` for
/// `draw` when only its look has changed. When the keyboard goes from one node
/// to another both change. (An open list has a place of its own, `combo::place`.)
pub fn area_of(tree: &Tree, i: usize, style: &Style) -> Rect {
    clip(ringed(tree.scrolled(tree.nodes[i].rect), style), tree.view)
}

/// `r` and the keyboard's frame, which stands out on both sides of a tick, a
/// radio and a group's tick.
pub fn ringed(r: Rect, style: &Style) -> Rect {
    let out = style.px(RING);
    Rect { x: r.x - out, w: r.w + 2 * out, ..r }
}

/// What a control looks like now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Look {
    /// Neither it nor a group around it is off; when it is, nothing below holds.
    pub on: bool,
    /// Under the pointer, and no other is held.
    pub hot: bool,
    /// Held down, with the pointer still on it.
    pub held: bool,
    /// It has the keyboard.
    pub focus: bool,
}

impl Look {
    pub fn of(tree: &Tree, i: usize) -> Look {
        let id = Some(tree.nodes[i].id);
        let on = tree.usable(i);
        let under = on && tree.hot == id;
        Look { on, hot: under && (tree.active.is_none() || tree.active == id), held: under && tree.active == id, focus: on && tree.focus == id }
    }

    /// The colour of a face that is `role`'s at rest.
    pub fn face(&self, style: &Style, role: Role) -> [u8; 3] {
        match self {
            Look { held: true, .. } => style.held(role),
            Look { hot: true, .. } => style.hot(role),
            _ => style.colour(role),
        }
    }

    /// The colour of words that are `role`'s while the control is on.
    pub fn words(&self, role: Role) -> Role {
        if self.on { role } else { Role::Dim }
    }
}

/// Drawing within the column.
pub struct Ink<'a> {
    pub style: &'a Style,
    pub letters: &'a mut dyn Letters,
    buf: &'a mut BackBuffer,
    /// Inside the buffer; nothing is drawn outside it. (Made smaller for a
    /// while, it cuts what is within a field.)
    pub area: Rect,
    /// Words that wait: the font gets ready once for all of them, which takes
    /// longer than a word.
    waiting: Vec<Line>,
}

impl Drop for Ink<'_> {
    fn drop(&mut self) {
        self.flush();
    }
}

impl<'a> Ink<'a> {
    /// To draw in `area` of `buf`, as far as it is inside.
    pub fn new(style: &'a Style, letters: &'a mut dyn Letters, buf: &'a mut BackBuffer, area: Rect) -> Ink<'a> {
        let area = clip(area, Rect { x: 0, y: 0, w: buf.w, h: buf.h });
        Ink { style, letters, buf, area, waiting: Vec::new() }
    }

    /// Draw the words that wait: before anything is drawn over them, and at the end.
    pub fn flush(&mut self) {
        self.letters.draw_all(self.buf, &self.waiting);
        self.waiting.clear();
    }

    pub fn px(&self, logical: f64) -> i32 {
        self.style.px(logical)
    }

    pub fn colour(&self, role: Role) -> [u8; 3] {
        self.style.colour(role)
    }

    pub fn fill(&mut self, r: Rect, c: [u8; 3]) {
        let r = clip(r, self.area);
        if r.w == 0 || r.h == 0 {
            return;
        }
        // The first row, and that one again and again: a whole column at 192 dpi
        // takes a fraction of what it takes pixel by pixel (`BackBuffer::fill`).
        self.buf.fill(Rect { h: 1, ..r }, c);
        let (stride, n) = (self.buf.stride(), r.w as usize * 4);
        let first = r.y as usize * stride + r.x as usize * 4;
        let all = self.buf.pixels();
        for y in 1..r.h as usize {
            all.copy_within(first..first + n, first + y * stride);
        }
    }

    /// A frame along the inside of `r`, `t` pixels thick.
    pub fn frame(&mut self, r: Rect, t: i32, c: [u8; 3]) {
        if 2 * t >= r.w.min(r.h) {
            return self.fill(r, c);
        }
        self.fill(Rect { h: t, ..r }, c);
        self.fill(Rect { y: r.y + r.h - t, h: t, ..r }, c);
        let (y, h) = (r.y + t, r.h - 2 * t);
        self.fill(Rect { y, h, w: t, ..r }, c);
        self.fill(Rect { y, h, w: t, x: r.x + r.w - t }, c);
    }

    /// The edge of a button or a field, which shows the keyboard.
    pub fn edge(&mut self, r: Rect, look: Look) {
        let line = self.style.line();
        if look.focus {
            self.frame(r, 2 * line, self.colour(Role::Highlight));
        } else {
            self.frame(r, line, if look.on { self.colour(Role::Frame) } else { self.style.faint() });
        }
    }

    /// One line of words in the middle of `r`'s height, cut where `r` ends.
    pub fn words(&mut self, r: Rect, s: &str, role: Role, align: Align) {
        let seen = clip(r, self.area);
        if s.is_empty() || seen.w == 0 || seen.h == 0 {
            return;
        }
        let c = self.colour(role);
        if seen == r {
            return self.waiting.push((r, s.into(), c, align));
        }
        // Partly outside: `Letters` cuts words only where their rectangle ends,
        // so the whole line is drawn apart, over what is there, and the part
        // that is seen comes back.
        let Some(mut whole) = BackBuffer::new(r.w, r.h) else { return };
        let there = Rect { x: seen.x - r.x, y: seen.y - r.y, ..seen };
        copy(self.buf, seen, &mut whole, there);
        self.letters.draw(&mut whole, Rect { x: 0, y: 0, ..r }, s, c, align);
        copy(&whole, there, self.buf, seen);
    }

    /// Words from `r`'s top down, on as many lines as its width needs.
    pub fn lines(&mut self, r: Rect, s: &str, role: Role) {
        let h = self.letters.height();
        for (k, line) in wrap(&*self.letters, s, r.w).into_iter().enumerate() {
            self.words(Rect { y: r.y + k as i32 * h, h, ..r }, line, role, Align::Left);
        }
    }

    /// A disc in the middle of `r`, its edge smooth.
    pub fn disc(&mut self, r: Rect, radius: f64, c: [u8; 3]) {
        let (cx, cy) = (r.w as f64 / 2.0, r.h as f64 / 2.0);
        self.shape(r, c, |x, y| ((x - cx) * (x - cx) + (y - cy) * (y - cy)).sqrt() - radius);
    }

    /// A line `width` px wide through `points`, which are pixels from `r`'s
    /// corner, with round ends, smooth; nothing of it outside `r`.
    pub fn stroke(&mut self, r: Rect, points: &[(f64, f64)], width: f64, c: [u8; 3]) {
        self.shape(r, c, |x, y| points.windows(2).map(|p| seg_dist(x, y, p[0], p[1])).fold(f64::MAX, f64::min) - width / 2.0);
    }

    /// An arrow without a shaft in the middle of `r`, up or down, `half` as high
    /// as it is wide (at 96 dpi).
    pub fn chevron(&mut self, r: Rect, half: f64, up: bool, role: Role) {
        let (s, side) = (self.style.dpi as f64 / 96.0 * half, self.px(2.0 * half + 4.0));
        // (A square of its own: only its pixels are looked at.)
        let b = Rect { x: r.x + (r.w - side) / 2, y: r.y + (r.h - side) / 2, w: side, h: side };
        let (mid, tip) = (side as f64 / 2.0, if up { -s / 2.0 } else { s / 2.0 });
        let points = [(mid - s, mid - tip), (mid, mid + tip), (mid + s, mid - tip)];
        let area = self.area;
        self.area = clip(r, area);
        self.stroke(b, &points, s * 0.45, self.colour(role));
        self.area = area;
    }

    /// The pixels of `r` that are inside: `outside` says how many pixels a
    /// point is from the edge, less than 0 inside. (Only +, -, *, / and sqrt,
    /// which give the same bits on every system.)
    fn shape(&mut self, r: Rect, c: [u8; 3], outside: impl Fn(f64, f64) -> f64) {
        let seen = clip(r, self.area);
        let stride = self.buf.stride();
        let px = self.buf.pixels();
        for y in seen.y..seen.y + seen.h {
            for x in seen.x..seen.x + seen.w {
                let cover = 0.5 - outside((x - r.x) as f64 + 0.5, (y - r.y) as f64 + 0.5);
                let at = y as usize * stride + x as usize * 4;
                over(&mut px[at..at + 3], c, cover);
            }
        }
    }
}

/// The pixels of `a` in `from`, a rectangle inside it, to `b` in `to`, as large
/// and inside that one.
fn copy(from: &BackBuffer, a: Rect, to: &mut BackBuffer, b: Rect) {
    let pix = from.copy_rect(a);
    let stride = to.stride();
    for (y, row) in pix.chunks_exact(a.w as usize * 4).enumerate() {
        let at = (b.y as usize + y) * stride + b.x as usize * 4;
        to.pixels()[at..at + row.len()].copy_from_slice(row);
    }
}

/// The window's font at the table's size.
pub struct SystemFont {
    font: Font,
    height: i32,
    /// Of all words asked for so far: the layout asks for the same again with
    /// each change.
    widths: RefCell<HashMap<Box<str>, i32>>,
}

/// More widths than these are forgotten: a day of read-outs.
const WIDTHS: usize = 5_000;

impl SystemFont {
    pub fn new(style: &Style) -> Option<SystemFont> {
        let font = Font::new(style.font_dpi())?;
        let height = font.height();
        Some(SystemFont { font, height, widths: RefCell::default() })
    }
}

impl Letters for SystemFont {
    fn width(&self, s: &str) -> i32 {
        let mut widths = self.widths.borrow_mut();
        if let Some(&w) = widths.get(s) {
            return w;
        }
        if widths.len() >= WIDTHS {
            widths.clear();
        }
        let w = self.font.width(s);
        widths.insert(s.into(), w);
        w
    }

    fn height(&self) -> i32 {
        self.height
    }

    fn draw(&mut self, buf: &mut BackBuffer, r: Rect, s: &str, colour: [u8; 3], align: Align) {
        if let Some(mut p) = Painter::new(buf, &self.font) {
            p.text(r, s, colour, align);
        }
    }

    fn draw_all(&mut self, buf: &mut BackBuffer, lines: &[Line]) {
        if lines.is_empty() {
            return;
        }
        if let Some(mut p) = Painter::new(buf, &self.font) {
            for (r, s, colour, align) in lines {
                p.text(*r, s, *colour, *align);
            }
        }
    }
}
