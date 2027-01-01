//! Scroll bars: the column's, in its right margin, and a long list's.

use super::layout::MARGIN;
use super::paint::Ink;
use super::style::Style;
use super::{Change, Part, Tree};
use crate::viewer::arrows::inside;
use crate::viewer::os::Pointer;
use crate::viewer::render::Rect;

/// The handle is never shorter, so that it can be held.
const HANDLE_LEAST: f64 = 24.0;

/// A bar, in pixels or in rows: of `all`, `seen` are shown, from `from` on.
pub struct Bar {
    track: Rect,
    handle: Rect,
    all: i32,
    seen: i32,
    from: i32,
}

impl Bar {
    /// None: there is nothing to scroll.
    pub fn new(track: Rect, style: &Style, all: i32, seen: i32, from: i32) -> Option<Bar> {
        if all <= seen || track.w <= 0 || track.h <= 0 {
            return None;
        }
        let share = |of: i32, part: i32, all: i32| (of as i64 * part as i64 / all.max(1) as i64) as i32;
        let h = share(track.h, seen, all).max(style.px(HANDLE_LEAST)).min(track.h);
        let y = track.y + share(track.h - h, from.clamp(0, all - seen), all - seen);
        Some(Bar { track, handle: Rect { y, h, ..track }, all, seen, from })
    }

    /// The column's.
    fn of(tree: &Tree, style: &Style) -> Option<Bar> {
        let (v, w) = (tree.view, style.px(MARGIN));
        Bar::new(Rect { x: v.x + v.w - w, w, ..v }, style, tree.height, v.h, tree.scroll)
    }

    /// The pointer on the bar, or holding it by `part`: where it scrolls to.
    /// None: this isn't the bar's.
    pub fn pointer(&self, part: &mut Option<Part>, what: Pointer, x: i32, y: i32) -> Option<i32> {
        match (what, *part) {
            (Pointer::Press | Pointer::DoubleClick, _) => {
                let on = y >= self.handle.y && y < self.handle.y + self.handle.h;
                let new = if on { Part::Handle(y - self.handle.y) } else { Part::Beside };
                *part = inside(self.track, x, y).then_some(new);
                part.map(|_| self.towards(y))
            }
            (Pointer::Release, Some(_)) => {
                *part = None;
                Some(self.from)
            }
            (Pointer::Move, Some(Part::Handle(below))) => {
                let (way, most) = ((self.track.h - self.handle.h).max(1) as i64, (self.all - self.seen) as i64);
                let to = y as i64 - below as i64 - self.track.y as i64;
                // (To the nearest: the list goes by whole rows.)
                Some(((to.clamp(0, way) * most + way / 2) / way) as i32)
            }
            (_, Some(_)) => Some(self.from),
            _ => None,
        }
    }

    /// A page on towards y; nothing when that is on the handle.
    pub fn towards(&self, y: i32) -> i32 {
        let steps = (y >= self.handle.y + self.handle.h) as i32 - (y < self.handle.y) as i32;
        self.from + steps * self.seen
    }

    pub fn draw(&self, held: bool, ink: &mut Ink) {
        let gap = ink.px(2.0);
        let c = if held { ink.colour(super::style::Role::Text) } else { ink.style.outline() };
        ink.fill(Rect { x: self.handle.x + gap, w: self.handle.w - 2 * gap, ..self.handle }, c);
    }
}

/// The pointer at (x, y) while no node is held. None: it isn't on the bar and
/// doesn't hold it (`Tree::part`).
pub fn pointer(tree: &mut Tree, style: &Style, what: Pointer, x: i32, y: i32) -> Option<Change> {
    let mut part = tree.part;
    let to = Bar::of(tree, style).and_then(|bar| bar.pointer(&mut part, what, x, y));
    // (The column can have become shorter while the bar was held.)
    tree.part = part.filter(|_| to.is_some());
    tree.scroll_to(to?);
    Some(Change::Look)
}

/// The bar is still held beside its handle: a page further.
pub fn again(tree: &mut Tree, style: &Style, y: i32) -> Option<Change> {
    let to = Bar::of(tree, style).filter(|_| tree.part == Some(Part::Beside))?.towards(y);
    tree.scroll_to(to).then_some(Change::Look)
}

/// Draw the bar, in the column's right margin.
pub fn draw(tree: &Tree, ink: &mut Ink) {
    if let Some(bar) = Bar::of(tree, ink.style) {
        bar.draw(tree.active.is_none() && tree.part.is_some(), ink);
    }
}
