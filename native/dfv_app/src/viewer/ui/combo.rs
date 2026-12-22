//! Drop-downs and their open list, which stands over what is below them, or
//! above, as many rows as fit into the column. While it is open its node is
//! `Tree::active` and hears every event.
//!
//! As Qt's in 1.1.0 (tried, Qt 6.12): closed, the wheel, the arrows and letters
//! choose at once; in the open list nothing counts before Enter or the button
//! comes up on a row. Letters typed one soon after the other are the beginning of
//! an item's name ("pdf"), and a click that slips from the closed drop-down onto
//! its list leaves it open.

use std::time::{Duration, Instant};

use super::layout::{ARROWS, FIELD_PAD, MARGIN};
use super::paint::{Ink, Look};
use super::scroll::Bar;
use super::style::{Role, Style};
use super::{edit, Change, Control, Id, Letters, List, Part, Tree};
use crate::viewer::arrows::inside;
use crate::viewer::chrome::clip;
use crate::viewer::os::{Key, Mods, Pointer};
use crate::viewer::render::Rect;
use crate::viewer::text::Align;

/// Three rows for a notch of the wheel.
const NOTCH: i32 = 3;
/// How long after a letter the next one still belongs to it. (Qt's 400 ms are
/// short for who looks for each key; browsers wait a second too.)
const TYPING: Duration = Duration::from_secs(1);
/// How far, at 96 dpi and along both edges together, the pointer goes in a click.
const SLIP: f64 = 9.0;

/// Which rows of a list are shown, and where. A row is as high as the closed
/// drop-down, so that keys and the wheel need no font to know it.
struct Rows {
    top: i32,
    high: i32,
    /// How many are shown, and from which on.
    seen: usize,
    first: usize,
    all: usize,
}

fn rows(tree: &Tree, i: usize) -> Rows {
    let (r, v) = (tree.scrolled(tree.nodes[i].rect), tree.view);
    let all = items(tree, i).len();
    let high = r.h.max(1);
    let (over, under) = ((r.y - v.y) / high, (v.y + v.h - r.y - r.h) / high);
    // Below, unless it fits better above.
    let below = under as i64 >= all as i64 || under >= over;
    let seen = all.min(if below { under } else { over }.max(1) as usize);
    let first = tree.list.unwrap_or_default().first.min(all - seen);
    Rows { top: if below { r.y + r.h } else { r.y - seen as i32 * high }, high, seen, first, all }
}

/// The open list's rectangle: as wide as its longest item, in the column.
fn list(tree: &Tree, i: usize, rows: &Rows, style: &Style, letters: &dyn Letters) -> Rect {
    let (r, v) = (tree.nodes[i].rect, tree.view);
    let bar = if rows.seen < rows.all { style.px(MARGIN) } else { 0 };
    let words = items(tree, i).iter().map(|s| letters.width(s)).max().unwrap_or(0);
    let w = words.saturating_add(2 * style.px(FIELD_PAD) + bar).max(r.w).min(v.w);
    Rect { x: r.x.min(v.x + v.w - w), y: rows.top, w, h: rows.seen as i32 * rows.high }
}

/// Where the open list stands, if one is open, or only its row `k`, if that is
/// shown. When another row is picked, `paint::draw` has to draw no more than the
/// two; when it is scrolled, opened or closed, all of its place.
pub fn place(tree: &Tree, k: Option<usize>, style: &Style, letters: &dyn Letters) -> Option<Rect> {
    let i = tree.open()?;
    let rows = rows(tree, i);
    let all = list(tree, i, &rows, style, letters);
    let r = match k {
        None => all,
        Some(k) => {
            let k = k.checked_sub(rows.first).filter(|&k| k < rows.seen)?;
            Rect { y: all.y + k as i32 * rows.high, h: rows.high, ..all }
        }
    };
    Some(clip(r, tree.view))
}

fn bar(list: Rect, rows: &Rows, style: &Style) -> Option<Bar> {
    let w = style.px(MARGIN);
    Bar::new(Rect { x: list.x + list.w - w, w, ..list }, style, rows.all as i32, rows.seen as i32, rows.first as i32)
}

fn items(tree: &Tree, i: usize) -> &[String] {
    match &tree.nodes[i].control {
        Control::Combo { items, .. } => items,
        _ => &[],
    }
}

/// The item that is chosen.
fn chosen(tree: &Tree, i: usize) -> Option<usize> {
    match &tree.nodes[i].control {
        Control::Combo { items, chosen, .. } => chosen.filter(|&k| k < items.len()),
        _ => None,
    }
}

fn typed(tree: &Tree, i: usize) -> bool {
    matches!(tree.nodes[i].control, Control::Combo { typed: true, .. })
}

fn choose(tree: &mut Tree, i: usize, k: usize) -> Option<Change> {
    let n = &mut tree.nodes[i];
    let Control::Combo { items, chosen, text, typed } = &mut n.control else { return None };
    let item = items.get(k)?;
    if *typed {
        text.clone_from(item);
        (tree.caret, tree.typed) = ((item.len(), item.len()), false);
    }
    *chosen = Some(k);
    Some(Change::Chosen(n.id, k))
}

/// The item `by` places on from the one that is chosen, or the last on the way.
/// With none chosen the first.
fn go(tree: &mut Tree, i: usize, by: i64) -> Option<Change> {
    let now = chosen(tree, i);
    let to = now.map_or(0, |k| (k as i64 + by).clamp(0, items(tree, i).len().max(1) as i64 - 1) as usize);
    if now == Some(to) { Some(Change::Look) } else { choose(tree, i, to).or(Some(Change::Look)) }
}

/// The item that `c`, typed after `word`, means, on from item `now`, round once:
/// one whose name is all that was typed ("jpeg"), else one that begins with it. A
/// letter by itself, also the same one again and again, goes to the next. None:
/// nothing begins so.
fn find(tree: &mut Tree, i: usize, now: Option<usize>, word: (String, Option<Instant>), c: char) -> Option<usize> {
    let small = |s: &str| s.chars().flat_map(char::to_lowercase).collect::<String>();
    let time = Instant::now();
    let mut word = word.1.filter(|&until| time <= until).map_or(String::new(), |_| word.0);
    let letter = small(c.encode_utf8(&mut [0; 4]));
    if word.len() < edit::LONGEST {
        word += &letter;
    }
    let items = items(tree, i);
    let next = |k: usize, is: &dyn Fn(&str) -> bool| (0..items.len()).map(|n| (k + n) % items.len()).find(|&k| is(&small(&items[k])));
    let mut to = None;
    if word.len() > letter.len() {
        let k = now.unwrap_or(0);
        to = next(k, &|s| s == word).or_else(|| next(k, &|s| s.starts_with(&word)));
    }
    if to.is_none() && word == letter.repeat(word.len() / letter.len()) {
        to = next(now.map_or(0, |k| k + 1), &|s| s.starts_with(&letter));
        word = letter;
    }
    tree.word = (word, time.checked_add(TYPING));
    to
}

/// Open node `i`'s list, the item that is chosen in it; by a press at `from`.
fn open(tree: &mut Tree, i: usize, from: Option<(i32, i32)>) -> Option<Change> {
    if !items(tree, i).is_empty() {
        let pick = chosen(tree, i);
        (tree.active, tree.part) = (Some(tree.nodes[i].id), None);
        tree.list = Some(List { pick, first: pick.unwrap_or(0), from });
        // (With as many before it as fit.)
        let rows = rows(tree, i);
        look_from(tree, i, pick.unwrap_or(0).saturating_sub(rows.seen / 2) as i64);
    }
    Some(Change::Look)
}

/// Show the open list from row `first` on, or as far as it goes.
fn look_from(tree: &mut Tree, i: usize, first: i64) {
    let rows = rows(tree, i);
    if let Some(list) = &mut tree.list {
        list.first = first.clamp(0, (rows.all - rows.seen) as i64) as usize;
    }
}

/// The pointer at (x, y), on node `id` or with a button held from there. None:
/// it means nothing to the node.
pub fn pointer(tree: &mut Tree, id: Id, style: &Style, letters: &dyn Letters, what: Pointer, x: i32, y: i32) -> Option<Change> {
    let i = tree.index(id)?;
    let r = tree.scrolled(tree.nodes[i].rect);
    let down = matches!(what, Pointer::Press | Pointer::DoubleClick);
    if down {
        tree.word = Default::default();
    }
    if tree.open() != Some(i) {
        // The text of one that can be typed in, or held from there.
        let text = typed(tree, i) && (x < r.x + r.w - style.px(ARROWS) || !down);
        return match what {
            _ if text => edit::pointer(tree, id, style, letters, what, x, y),
            _ if down => open(tree, i, Some((x, y))),
            _ => None,
        };
    }
    // The first click's hand, or a double click's: it slips. Once it has gone
    // further, or with the next press, it means the row it is on.
    let near = |at: &(i32, i32)| x.abs_diff(at.0).saturating_add(y.abs_diff(at.1)) <= style.px(SLIP).unsigned_abs();
    let from = tree.list?.from.filter(|at| what != Pointer::Press && near(at));
    tree.list.as_mut()?.from = from;
    let rows = rows(tree, i);
    let all = list(tree, i, &rows, style, letters);
    let mut part = tree.part;
    let bar = bar(all, &rows, style).and_then(|bar| bar.pointer(&mut part, what, x, y));
    tree.part = part;
    if let Some(first) = bar {
        look_from(tree, i, first as i64);
        return Some(Change::Look);
    }
    let row = (inside(all, x, y) && inside(tree.view, x, y)).then(|| rows.first + ((y - all.y) / rows.high) as usize);
    match (what, row) {
        // It counts when the button comes up, also after a press on the closed
        // drop-down that was drawn down here.
        (Pointer::Release, Some(k)) if from.is_none() => {
            tree.let_go();
            choose(tree, i, k)
        }
        (_, None) if down => {
            tree.let_go();
            Some(Change::Look)
        }
        (_, Some(k)) => {
            let list = tree.list.as_mut()?;
            (std::mem::replace(&mut list.pick, Some(k)) != Some(k)).then_some(Change::Look)
        }
        _ => None,
    }
}

/// The open list's bar is still held beside its handle: a page further.
pub fn again(tree: &mut Tree, id: Id, style: &Style, letters: &dyn Letters, y: i32) -> Option<Change> {
    let i = tree.open().filter(|&i| tree.nodes[i].id == id && tree.part == Some(Part::Beside))?;
    let rows = rows(tree, i);
    let to = bar(list(tree, i, &rows, style, letters), &rows, style)?.towards(y);
    look_from(tree, i, to as i64);
    Some(Change::Look)
}

/// A key while node `id` has the keyboard. None: it means nothing to the node.
/// `repeat`: it is still held (Space and Enter then don't open and close the list
/// again). `clipboard` is asked only for a paste where something may be typed.
pub fn key(tree: &mut Tree, id: Id, key: Key, mods: Mods, repeat: bool, clipboard: &dyn Fn() -> Option<String>) -> Option<Change> {
    let i = tree.index(id)?;
    // (Any key but a letter ends the word.)
    let word = std::mem::take(&mut tree.word);
    if tree.open() == Some(i) {
        return key_in_list(tree, i, key, repeat, word);
    }
    let typed = typed(tree, i);
    let last = items(tree, i).len() as i64;
    match key {
        Key::Up | Key::PageUp if !mods.ctrl => go(tree, i, -1),
        Key::Down | Key::PageDown if !mods.ctrl => go(tree, i, 1),
        // (What is typed there has counted from its first letter. Enter again, or
        // with nothing typed, opens the list: no other key could.)
        Key::Enter if typed && std::mem::take(&mut tree.typed) => Some(Change::Look),
        _ if typed && key != Key::Enter => edit::type_key(tree, i, key, mods, clipboard),
        _ if mods.ctrl => None,
        Key::Home => go(tree, i, -last),
        Key::End => go(tree, i, last),
        Key::Enter | Key::Char(' ') if repeat => Some(Change::Look),
        Key::Enter | Key::Char(' ') => open(tree, i, None),
        Key::Char(c) if !c.is_control() => {
            let now = chosen(tree, i);
            let to = find(tree, i, now, word, c).filter(|&k| Some(k) != now);
            to.map_or(Some(Change::Look), |k| choose(tree, i, k))
        }
        _ => None,
    }
}

/// A key while node `i`'s list is open: they are all its own.
fn key_in_list(tree: &mut Tree, i: usize, key: Key, repeat: bool, word: (String, Option<Instant>)) -> Option<Change> {
    let rows = rows(tree, i);
    let pick = tree.list?.pick.filter(|&k| k < rows.all);
    let page = rows.seen.saturating_sub(1).max(1);
    let to = match key {
        Key::Up => pick.map_or(0, |k| k.saturating_sub(1)),
        Key::Down => pick.map_or(0, |k| k + 1),
        Key::PageUp => pick.map_or(0, |k| k.saturating_sub(page)),
        Key::PageDown => pick.map_or(0, |k| k + page),
        Key::Home => 0,
        Key::End => usize::MAX,
        Key::Enter | Key::Char(' ') if repeat => return Some(Change::Look),
        Key::Enter | Key::Char(' ') => {
            tree.let_go();
            return pick.map_or(Some(Change::Look), |k| choose(tree, i, k));
        }
        Key::Escape => {
            tree.let_go();
            return Some(Change::Look);
        }
        Key::Char(c) => match find(tree, i, pick, word, c) {
            Some(k) => k,
            None => return Some(Change::Look),
        },
        _ => return Some(Change::Look),
    };
    let to = to.min(rows.all.saturating_sub(1));
    tree.list.as_mut()?.pick = Some(to);
    look_from(tree, i, (rows.first.min(to) as i64).max(to as i64 + 1 - rows.seen as i64));
    Some(Change::Look)
}

/// The wheel turned over node `id`, or anywhere while it is the active one:
/// 120 for a notch, away from the user. None: the column scrolls instead.
pub fn wheel(tree: &mut Tree, id: Id, delta: i32) -> Option<Change> {
    let i = tree.index(id)?;
    tree.word = Default::default();
    if tree.open() == Some(i) {
        let by = tree.turn(delta, 120 / NOTCH);
        look_from(tree, i, rows(tree, i).first as i64 - by as i64);
        return Some(Change::Look);
    }
    match tree.turn(delta, 120) {
        0 => Some(Change::Look),
        by => go(tree, i, -(by as i64)),
    }
}

/// Node `id` got the keyboard, with `by_tab` from the Tab key and not from a
/// press, which `pointer` hears of next. The caret is at 0, nothing selected.
pub fn enter(tree: &mut Tree, id: Id, by_tab: bool) {
    edit::enter(tree, id, by_tab);
}

/// The keyboard leaves node `id`: an open list closes, nothing chosen.
pub fn leave(tree: &mut Tree, id: Id) -> Option<Change> {
    let open = tree.open().is_some_and(|i| tree.nodes[i].id == id);
    if open {
        tree.let_go();
    }
    open.then_some(Change::Look)
}

/// Draw node `i` in `r`, where it is on the screen now.
pub fn draw(tree: &Tree, i: usize, r: Rect, look: Look, ink: &mut Ink) {
    let arrow = ink.px(ARROWS).min(r.w);
    if typed(tree, i) {
        edit::face(r, look, ink);
        edit::draw_text(tree, i, r, look, ink);
    } else {
        ink.fill(r, if look.on { look.face(ink.style, Role::Field) } else { ink.colour(Role::Window) });
        ink.edge(r, look);
        if let Some(k) = chosen(tree, i) {
            let pad = ink.px(FIELD_PAD);
            ink.words(Rect { x: r.x + pad, w: r.w - pad - arrow, ..r }, &items(tree, i)[k], look.words(tree.nodes[i].role), Align::Left);
        }
    }
    ink.chevron(Rect { x: r.x + r.w - arrow, w: arrow, ..r }, 4.0, false, look.words(Role::Text));
}

/// Draw node `i`'s open list, over all the rest.
pub fn draw_list(tree: &Tree, i: usize, ink: &mut Ink) {
    let rows = rows(tree, i);
    let all = list(tree, i, &rows, ink.style, &*ink.letters);
    let bar = bar(all, &rows, ink.style);
    let pick = tree.list.and_then(|list| list.pick);
    let pad = ink.px(FIELD_PAD);
    let w = all.w - if bar.is_some() { ink.px(MARGIN) } else { 0 };
    ink.fill(all, ink.colour(Role::Field));
    let mut words = Vec::with_capacity(rows.seen);
    for (k, item) in items(tree, i).iter().enumerate().skip(rows.first).take(rows.seen) {
        let r = Rect { y: all.y + (k - rows.first) as i32 * rows.high, w, h: rows.high, ..all };
        let role = if pick == Some(k) {
            ink.fill(r, ink.colour(Role::Highlight));
            Role::Picked
        } else {
            if chosen(tree, i) == Some(k) {
                ink.fill(r, ink.style.hot(Role::Field));
            }
            Role::Text
        };
        words.push((Rect { x: r.x + pad, w: r.w - 2 * pad, ..r }, item.as_str(), role));
    }
    ink.words_all(&words);
    if let Some(bar) = bar {
        bar.draw(tree.part.is_some(), ink);
    }
    ink.frame(all, ink.style.line(), ink.style.outline());
}
