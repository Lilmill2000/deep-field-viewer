//! The words that come up when the pointer rests on a control.
//!
//! V11 says when: 1.1.0's come after 700 ms at rest on a node that has a `tip`,
//! one that is off too (`Tree::hot`, a group by its title), and go when the
//! pointer leaves it, a button or a key goes down, the wheel turns or a list is
//! open (`Tree::active`). It draws them last, after `paint::draw`, and draws what
//! is under `place` again when they go.

use super::layout::wrap;
use super::paint::Ink;
use super::style::{Role, Style};
use super::{Id, Letters, Tree};
use crate::viewer::chrome::clip;
use crate::viewer::render::{scaled, BackBuffer, Rect};

/// Lengths at 96 dpi: the longest line (it grows with the words), around the
/// words, and from the control to them.
const WIDEST: f64 = 320.0;
const PAD: f64 = 6.0;
const GAP: f64 = 4.0;

/// The tip's lines, and how wide a line can be in `area`.
fn lines<'a>(tip: &'a str, area: Rect, style: &Style, letters: &dyn Letters) -> Vec<&'a str> {
    let widest = scaled(WIDEST, style.font_dpi()).min(area.w - 2 * style.px(PAD));
    wrap(letters, tip, widest)
}

/// Where node `id`'s tip stands in `area`, which can be more than the column (the
/// whole window): below the node, or above it when there is no room, or else as
/// low as it can. None: it has none, or isn't seen.
pub fn place(tree: &Tree, id: Id, area: Rect, style: &Style, letters: &dyn Letters) -> Option<Rect> {
    let i = tree.index(id).filter(|&i| tree.seen(i) && !tree.nodes[i].tip.is_empty())?;
    let node = clip(tree.scrolled(tree.nodes[i].hit), tree.view);
    if node.w == 0 || node.h == 0 || area.w <= 0 || area.h <= 0 {
        return None;
    }
    let (pad, gap) = (style.px(PAD), style.px(GAP));
    let lines = lines(&tree.nodes[i].tip, area, style, letters);
    let w = lines.iter().map(|l| letters.width(l)).max().unwrap_or(0).saturating_add(2 * pad).min(area.w);
    let h = (letters.height() * lines.len() as i32 + 2 * pad).min(area.h);
    let (right, end) = (area.x + area.w - w, area.y + area.h - h);
    let (below, above) = (node.y + node.h + gap, node.y - gap - h);
    let y = if below <= end || above < area.y { below } else { above };
    Some(Rect { x: node.x.min(right).max(area.x), y: y.min(end).max(area.y), w, h })
}

/// Draw node `id`'s tip at its `place`.
pub fn draw(tree: &Tree, id: Id, area: Rect, style: &Style, letters: &mut dyn Letters, buf: &mut BackBuffer) {
    let Some((r, node)) = place(tree, id, area, style, letters).zip(tree.node(id)) else { return };
    let (pad, h) = (style.px(PAD), letters.height());
    let lines = lines(&node.tip, area, style, letters);
    let ink = &mut Ink::new(style, letters, buf, r);
    ink.fill(r, ink.colour(Role::Button));
    ink.frame(r, style.line(), style.outline());
    for (k, line) in lines.into_iter().enumerate() {
        let words = Rect { x: r.x + pad, y: r.y + pad + k as i32 * h, w: r.w - 2 * pad, h };
        ink.words(words, line, Role::Text, crate::viewer::text::Align::Left);
    }
}
