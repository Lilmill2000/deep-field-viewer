//! Fields to type in: a number with its arrows, words that are kept as they are
//! typed, and the text of a drop-down that can be typed in (`combo` hands it
//! here). The caret and the selection are `Tree::caret`.
//!
//! As Qt's do in 1.1.0 (tried, Qt 6.12): a number refuses every letter that
//! can't lead to a number within its limits; what is typed counts at Enter, Tab
//! or a click elsewhere, in a `live` one with every letter, and what isn't a
//! number then ("", "-", less than the least) goes back to the one before.

use super::layout::{ARROWS, FIELD_PAD};
use super::paint::{Ink, Look};
use super::style::{Role, Style};
use super::{Change, Control, Id, Letters, Part, Tree};
use crate::viewer::chrome::clip;
use crate::viewer::os::{Key, Mods, Pointer};
use crate::viewer::render::Rect;
use crate::viewer::text::Align;

/// No text gets longer than this many letters.
pub(super) const LONGEST: usize = 100;

// ------------------------------------------------------------------ the text

/// What can be typed in, and what stands behind it.
fn text_of(control: &Control) -> Option<(&str, &str)> {
    match control {
        Control::Number { text, suffix, .. } => Some((text, suffix)),
        Control::Field { text, .. } | Control::Combo { text, typed: true, .. } => Some((text, "")),
        _ => None,
    }
}

/// The end of a letter of `text` at `at` or before it.
fn within(text: &str, at: usize) -> usize {
    (0..=at.min(text.len())).rev().find(|&at| text.is_char_boundary(at)).unwrap_or(0)
}

/// `Tree::caret` within node `i`'s text: the first and the last place of the
/// selection and where the caret is.
fn picked(tree: &Tree, i: usize) -> (usize, usize, usize) {
    let text = text_of(&tree.nodes[i].control).map_or("", |t| t.0);
    let (from, at) = (within(text, tree.caret.0), within(text, tree.caret.1));
    (from.min(at), from.max(at), at)
}

/// Whether the node with the keyboard has a text to select from: Ctrl+C and
/// Ctrl+X are its own then.
pub fn has_text(tree: &Tree) -> bool {
    let i = tree.focus.and_then(|id| tree.index(id)).filter(|&i| tree.usable(i));
    i.is_some_and(|i| text_of(&tree.nodes[i].control).is_some())
}

/// What is selected in the node with the keyboard: what Ctrl+C and Ctrl+X are
/// about, which `focus::key` leaves to whoever can write to the clipboard.
pub fn selected(tree: &Tree) -> &str {
    let Some(i) = tree.focus.and_then(|id| tree.index(id)) else { return "" };
    let (start, end, _) = picked(tree, i);
    text_of(&tree.nodes[i].control).map_or("", |t| &t.0[start..end])
}

/// Letters and digits belong together, spaces, and everything else.
fn kind(c: char) -> u8 {
    if c.is_whitespace() { 0 } else { 1 + !(c.is_alphanumeric() || c == '.' || c == ',') as u8 }
}

/// Where the word before `at` begins, or the one behind it.
fn next_word(text: &str, at: usize, back: bool) -> usize {
    let (before, behind) = text.split_at(at);
    if back {
        let before = before.trim_end();
        let last = before.chars().next_back().map(kind);
        before.trim_end_matches(|c| Some(kind(c)) == last).len()
    } else {
        let first = behind.chars().next().map(kind);
        text.len() - behind.trim_start_matches(|c| Some(kind(c)) == first).trim_start().len()
    }
}

/// Put `new` in the place of `start..end` of node `i`'s text, the caret behind
/// it. A number refuses what can't become one of its own.
fn put(tree: &mut Tree, i: usize, start: usize, end: usize, new: &str) -> Change {
    let id = tree.nodes[i].id;
    let Some((old, _)) = text_of(&tree.nodes[i].control) else { return Change::Look };
    let mut text = format!("{}{new}{}", &old[..start], &old[end..]);
    let mut at = start + new.len();
    if text == old {
        tree.caret = (at, at);
        return Change::Look;
    }
    let mut change = Change::Look;
    match &mut tree.nodes[i].control {
        Control::Number { value, text: now, min, max, decimals, live, .. } => {
            // (12,5 is typed for 12.5 in half of the world. With up to two
            // decimals no 1,000 is taken for a 1.)
            if (1..3).contains(decimals) {
                text = text.replace(',', ".");
            }
            if !can_become(&text, *min, *max, *decimals) {
                return Change::Look;
            }
            // (What can't be read yet leaves the number as it was.)
            if let Some(v) = read(&text, *min, *max).filter(|v| *live && v != value) {
                *value = v;
                change = Change::Number(id, v);
            }
            *now = text;
        }
        Control::Field { text: now, .. } => {
            text.truncate(text.char_indices().nth(LONGEST).map_or(text.len(), |c| c.0));
            *now = text;
        }
        Control::Combo { text: now, items, chosen, .. } => {
            text.truncate(text.char_indices().nth(LONGEST).map_or(text.len(), |c| c.0));
            *chosen = items.iter().position(|item| *item == text);
            *now = text;
            change = Change::Typed(id);
        }
        _ => {}
    }
    at = within(text_of(&tree.nodes[i].control).map_or("", |t| t.0), at);
    (tree.caret, tree.typed) = ((at, at), true);
    change
}

/// Whether `text` is a number up to the limit on its side, or the start of one:
/// "", "-", "1.", and "0" though the least is 1.
fn can_become(text: &str, min: f64, max: f64, decimals: u8) -> bool {
    let digits = text.strip_prefix('-').unwrap_or(text);
    let less = digits.len() < text.len();
    let (whole, part) = digits.split_once('.').map_or((digits, None), |(a, b)| (a, Some(b)));
    let all = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    let fits = part.is_none_or(|p| decimals > 0 && all(p) && p.len() <= decimals as usize);
    let end = |v: f64| if less { v >= min } else { v <= max };
    all(whole) && fits && text.len() <= LONGEST && (!less || min < 0.0) && text.parse().map_or(true, end)
}

/// A number as its field shows it.
pub fn shown(value: f64, decimals: u8) -> String {
    let s = format!("{value:.*}", decimals as usize);
    // (No "-0.00".)
    if s.bytes().all(|b| matches!(b, b'-' | b'0' | b'.')) { s.trim_start_matches('-').into() } else { s }
}

// ------------------------------------------------------------------ taken, stepped

/// What was typed in node `id` counts now. None: nothing was. (Who calls this
/// says where the caret goes: the node leaves, or all is selected.)
fn take(tree: &mut Tree, id: Id) -> Option<Change> {
    if !std::mem::take(&mut tree.typed) {
        return None;
    }
    let node = tree.node_mut(id)?;
    let Control::Number { value, text, min, max, decimals, .. } = &mut node.control else {
        return matches!(node.control, Control::Field { .. }).then_some(Change::Typed(id));
    };
    let new = read(text, *min, *max).filter(|v| v != value);
    *value = new.unwrap_or(*value);
    *text = shown(*value, *decimals);
    Some(new.map_or(Change::Look, |v| Change::Number(id, v)))
}

fn read(text: &str, min: f64, max: f64) -> Option<f64> {
    text.parse().ok().filter(|v| *v >= min && *v <= max)
}

/// `steps` up, less than 0 down, from what is typed. A step that would go past
/// the end stops there; from the end itself, a number that `wraps` goes on at
/// the other. All of it is selected then, as after every step in Qt.
fn step(tree: &mut Tree, id: Id, steps: i32) -> Option<Change> {
    let typed = std::mem::take(&mut tree.typed);
    let focus = tree.focus == Some(id);
    let Control::Number { value, text, min, max, step, decimals, wraps, .. } = &mut tree.node_mut(id)?.control else { return None };
    let was = *value;
    // (What can't be taken goes back to the number before, and that is all.)
    if let Some(from) = if typed { read(text, *min, *max) } else { Some(*value) } {
        // (Only the decimals that are shown: ten times 0.1 is 1.)
        let to = shown(from + steps as f64 * *step, *decimals).parse().ok().filter(|v: &f64| !v.is_nan()).unwrap_or(from);
        *value = if to > *max {
            if *wraps && from >= *max { *min } else { *max }
        } else if to < *min {
            if *wraps && from <= *min { *max } else { *min }
        } else {
            to
        };
    }
    *text = shown(*value, *decimals);
    let (now, all) = (*value, text.len());
    if focus {
        tree.caret = (0, all);
    }
    Some(if now != was && !now.is_nan() { Change::Number(id, now) } else { Change::Look })
}

/// Whether node `i`, a number, can go a step further up or down.
fn can_step(control: &Control, up: bool) -> bool {
    match control {
        Control::Number { value, min, max, wraps, .. } => *wraps || if up { value < max } else { value > min },
        _ => false,
    }
}

// ------------------------------------------------------------------ events

/// The pointer at (x, y), on node `id` or with a button held from there. None:
/// it means nothing to the node.
pub fn pointer(tree: &mut Tree, id: Id, style: &Style, letters: &dyn Letters, what: Pointer, x: i32, y: i32) -> Option<Change> {
    let i = tree.index(id)?;
    let r = tree.scrolled(tree.nodes[i].rect);
    match what {
        Pointer::Press | Pointer::DoubleClick => {
            if matches!(tree.nodes[i].control, Control::Number { .. }) && x >= r.x + r.w - style.px(ARROWS) {
                let up = y < r.y + r.h / 2;
                (tree.active, tree.part) = (Some(id), Some(Part::Arrow { up }));
                return step(tree, id, if up { 1 } else { -1 });
            }
            let (letter, near) = place(tree, i, r, style, letters, x);
            if what == Pointer::Press {
                (tree.active, tree.caret) = (Some(id), (near, near));
                return Some(Change::Look);
            }
            // (Not held: the hand that shakes a little would select anew.)
            let (text, _) = text_of(&tree.nodes[i].control)?;
            tree.caret = match text[letter..].chars().next().map(kind) {
                Some(of) if !matches!(tree.nodes[i].control, Control::Number { .. }) => {
                    let same = |c| kind(c) == of;
                    (text[..letter].trim_end_matches(same).len(), text.len() - text[letter..].trim_start_matches(same).len())
                }
                _ => (0, text.len()),
            };
            Some(Change::Look)
        }
        Pointer::Move if tree.active == Some(id) && tree.part.is_none() => {
            let near = place(tree, i, r, style, letters, x).1;
            (std::mem::replace(&mut tree.caret.1, near) != near).then_some(Change::Look)
        }
        Pointer::Release if tree.active == Some(id) => {
            tree.let_go();
            Some(Change::Look)
        }
        _ => None,
    }
}

/// A number's arrow is still held, the pointer at (x, y): a step further.
pub fn again(tree: &mut Tree, id: Id, style: &Style, x: i32, y: i32) -> Option<Change> {
    let Some(Part::Arrow { up }) = tree.part else { return None };
    let r = tree.scrolled(tree.node(id)?.rect);
    let on = x >= r.x + r.w - style.px(ARROWS) && x < r.x + r.w && y >= r.y && y < r.y + r.h && up == (y < r.y + r.h / 2);
    if on { step(tree, id, if up { 1 } else { -1 }) } else { None }
}

/// A key while node `id` has the keyboard. None: it means nothing to the node.
/// `clipboard` is asked only for a paste (`Win::clipboard`).
pub fn key(tree: &mut Tree, id: Id, key: Key, mods: Mods, clipboard: &dyn Fn() -> Option<String>) -> Option<Change> {
    let i = tree.index(id)?;
    let number = matches!(tree.nodes[i].control, Control::Number { .. });
    let ten = if mods.ctrl { 10 } else { 1 };
    match key {
        Key::Up if number => step(tree, id, ten),
        Key::Down if number => step(tree, id, -ten),
        Key::PageUp if number => step(tree, id, 10),
        Key::PageDown if number => step(tree, id, -10),
        Key::Enter => {
            let change = take(tree, id);
            if number {
                tree.caret = (0, text_of(&tree.nodes[i].control)?.0.len());
            }
            change.or(Some(Change::Look))
        }
        _ => type_key(tree, i, key, mods, clipboard),
    }
}

/// A key in node `i`'s text. None: it means nothing there.
pub(super) fn type_key(tree: &mut Tree, i: usize, key: Key, mods: Mods, clipboard: &dyn Fn() -> Option<String>) -> Option<Change> {
    let (start, end, at) = picked(tree, i);
    let (text, suffix) = text_of(&tree.nodes[i].control)?;
    let far = |back: bool| match (mods.ctrl, back) {
        (true, _) => next_word(text, at, back),
        (false, true) => text[..at].char_indices().next_back().map_or(0, |c| c.0),
        (false, false) => at + text[at..].chars().next().map_or(0, char::len_utf8),
    };
    let to = match key {
        // From a selection to its end on that side.
        Key::Left if start < end && !mods.shift && !mods.ctrl => start,
        Key::Right if start < end && !mods.shift && !mods.ctrl => end,
        Key::Left => far(true),
        Key::Right => far(false),
        Key::Home => 0,
        Key::End => text.len(),
        Key::Backspace | Key::Delete => {
            let (start, end) = match key {
                _ if start < end => (start, end),
                Key::Backspace => (far(true), at),
                _ => (at, far(false)),
            };
            return Some(put(tree, i, start, end, ""));
        }
        Key::Char('a') if mods.ctrl => {
            tree.caret = (0, text.len());
            return Some(Change::Look);
        }
        Key::Char('v') if mods.ctrl => {
            let new = clipboard().unwrap_or_default();
            let new: String = new.trim().chars().take(LONGEST).map(|c| if c.is_control() { ' ' } else { c }).collect();
            let new = new.strip_suffix(suffix.trim()).unwrap_or(&new).trim_end().to_string();
            return Some(if new.is_empty() { Change::Look } else { put(tree, i, start, end, &new) });
        }
        Key::Char(c) if !mods.ctrl && !c.is_control() => return Some(put(tree, i, start, end, c.encode_utf8(&mut [0; 4]))),
        _ => return None,
    };
    tree.caret = (if mods.shift { within(text, tree.caret.0) } else { to }, to);
    Some(Change::Look)
}

/// The wheel turned over node `id`, or anywhere while it is the active one:
/// 120 for a notch, away from the user. None: the column scrolls instead.
pub fn wheel(tree: &mut Tree, id: Id, delta: i32) -> Option<Change> {
    if !matches!(tree.node(id)?.control, Control::Number { .. }) {
        return None;
    }
    match tree.turn(delta, 120) {
        0 => Some(Change::Look),
        steps => step(tree, id, steps),
    }
}

/// Node `id` got the keyboard, with `by_tab` from the Tab key (1.1.0's fields
/// select all of their text then) and not from a press, which `pointer` hears
/// of next. The caret is at 0, nothing selected.
pub fn enter(tree: &mut Tree, id: Id, by_tab: bool) {
    if let (true, Some((text, _))) = (by_tab, tree.node(id).and_then(|n| text_of(&n.control))) {
        tree.caret = (0, text.len());
    }
}

/// `words` in the place of all that stands in node `id`, which has the keyboard, and
/// they count at once: as if they were pasted and the keyboard went on.
pub(super) fn set(tree: &mut Tree, id: Id, words: &str) -> Vec<Change> {
    let Some((i, (text, _))) = tree.index(id).and_then(|i| Some((i, text_of(&tree.nodes[i].control)?))) else { return Vec::new() };
    tree.caret = (0, text.len());
    let key = if words.trim().is_empty() { Key::Delete } else { Key::Char('v') };
    let put = type_key(tree, i, key, Mods { ctrl: key != Key::Delete, shift: false }, &|| Some(words.into()));
    let taken = take(tree, id);
    let end = text_of(&tree.nodes[i].control).map_or(0, |t| t.0.len());
    (tree.caret, tree.typed) = ((0, end), false);
    put.into_iter().chain(taken).collect()
}

/// The keyboard leaves node `id`: what was typed there is taken now.
pub fn leave(tree: &mut Tree, id: Id) -> Option<Change> {
    take(tree, id)
}

// ------------------------------------------------------------------ where it is, and drawing

/// The room for the text of a field that is at `r`.
fn room(control: &Control, r: Rect, style: &Style) -> Rect {
    let pad = style.px(FIELD_PAD);
    let behind = if matches!(control, Control::Field { .. }) { pad } else { style.px(ARROWS) };
    Rect { x: r.x + pad, w: (r.w - pad - behind).max(0), ..r }
}

/// How far the text of node `i`, which has the keyboard, is moved to the left
/// in `room` pixels: as little as shows the caret, from where it was.
fn slid(tree: &Tree, i: usize, room: i32, letters: &dyn Letters) -> i32 {
    let Some((text, suffix)) = text_of(&tree.nodes[i].control) else { return 0 };
    let over = letters.width(&format!("{text}{suffix}")) - room;
    let at = letters.width(&text[..picked(tree, i).2]);
    if over <= 0 { 0 } else { tree.slid.min(over).max(at - room).min(at).max(0) }
}

/// After each event, and when the text may be another: the caret is put within
/// it, and how far it is moved is kept, so that it stays where it is while the
/// caret is seen.
pub fn follow(tree: &mut Tree, style: &Style, letters: &dyn Letters) {
    let i = tree.focus.and_then(|id| tree.index(id));
    let Some((i, (text, _))) = i.and_then(|i| Some((i, text_of(&tree.nodes[i].control)?))) else {
        (tree.caret, tree.slid) = ((0, 0), 0);
        return;
    };
    tree.caret = (within(text, tree.caret.0), within(text, tree.caret.1));
    let n = &tree.nodes[i];
    tree.slid = slid(tree, i, room(&n.control, n.rect, style).w, letters);
}

/// The letter of node `i`'s text at x, and the end of a letter that is nearest.
fn place(tree: &Tree, i: usize, r: Rect, style: &Style, letters: &dyn Letters, x: i32) -> (usize, usize) {
    let control = &tree.nodes[i].control;
    let Some((text, _)) = text_of(control) else { return (0, 0) };
    let room = room(control, r, style);
    let x = x.saturating_sub(room.x).saturating_add(slid(tree, i, room.w, letters)).max(0);
    let ends: Vec<usize> = text.char_indices().map(|c| c.0).chain([text.len()]).collect();
    let end = |k: usize| letters.width(&text[..ends[k]]);
    // The last one that is not behind x, and the one after it.
    let k = ends.partition_point(|&at| letters.width(&text[..at]) <= x).saturating_sub(1);
    let next = (k + 1).min(ends.len() - 1);
    (ends[k], if x - end(k) > end(next) - x { ends[next] } else { ends[k] })
}

/// Draw node `i` in `r`, where it is on the screen now.
pub fn draw(tree: &Tree, i: usize, r: Rect, look: Look, ink: &mut Ink) {
    face(r, look, ink);
    draw_text(tree, i, r, look, ink);
    let control = &tree.nodes[i].control;
    if !matches!(control, Control::Number { .. }) {
        return;
    }
    let (w, edge) = (ink.px(ARROWS).min(r.w), 2 * ink.style.line());
    for up in [true, false] {
        let half = Rect { x: r.x + r.w - w, w, y: if up { r.y } else { r.y + r.h / 2 }, h: if up { r.h / 2 } else { r.h - r.h / 2 } };
        if look.held && tree.part == Some(Part::Arrow { up }) {
            let inside = clip(half, Rect { x: r.x + edge, y: r.y + edge, w: r.w - 2 * edge, h: r.h - 2 * edge });
            ink.fill(inside, ink.style.held(Role::Field));
        }
        let role = if can_step(control, up) { Role::Text } else { Role::Dim };
        // (Nearer to each other than to the edge.)
        let near = ink.px(1.0);
        ink.chevron(Rect { y: if up { half.y + near } else { half.y - near }, ..half }, 3.0, up, look.words(role));
    }
}

/// What is behind something typed, with its edge.
pub(super) fn face(r: Rect, look: Look, ink: &mut Ink) {
    // (Held it is as under the pointer: the selection says enough.)
    let look = Look { held: false, ..look };
    ink.fill(r, if look.on { look.face(ink.style, Role::Field) } else { ink.colour(Role::Window) });
    ink.edge(r, look);
}

/// Node `i`'s text, with what is selected and the caret when it has the keyboard.
/// (The caret doesn't blink: that would need a timer.)
pub(super) fn draw_text(tree: &Tree, i: usize, r: Rect, look: Look, ink: &mut Ink) {
    let n = &tree.nodes[i];
    let Some((text, suffix)) = text_of(&n.control) else { return };
    let (room, line) = (room(&n.control, r, ink.style), ink.style.line());
    let all = format!("{text}{suffix}");
    let role = look.words(n.role);
    if !look.focus {
        return ink.words(room, &all, role, Align::Left);
    }
    let h = ink.letters.height();
    let left = room.x - slid(tree, i, room.w, &*ink.letters);
    let words = Rect { x: left, y: r.y + (r.h - h) / 2, w: ink.letters.width(&all), h };
    let (start, end, at) = picked(tree, i);
    let [start, end, at] = [start, end, at].map(|k| left + ink.letters.width(&text[..k]));
    // Nothing of it on the edge and the arrows.
    let area = ink.area;
    ink.area = clip(clip(Rect { x: room.x - line, w: room.w + 2 * line, ..words }, r), area);
    ink.words(words, &all, role, Align::Left);
    ink.flush();
    let cut = ink.area;
    ink.area = clip(Rect { x: start, w: end - start, ..words }, cut);
    ink.fill(ink.area, ink.colour(Role::Highlight));
    ink.words(words, &all, Role::Picked, Align::Left);
    ink.flush();
    ink.area = cut;
    ink.fill(Rect { x: at, w: line, ..words }, ink.colour(Role::Text));
    ink.area = area;
}
