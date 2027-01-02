//! The preview's window (1.1.0's `PreviewWindow`): the pixels before encoding and
//! those in the file, side by side or in turn, with the export's format, quality
//! and lossless above them and what there is to say of the file below.
//!
//! Both views have one `View`, so neither can be at another place or another zoom.
//! What the user does that is not for the views waits in `wishes` for
//! `Previewer::tick`: `Msg::Tool` tells the viewer's window of it.
//!
//! The keys are 1.1.0's. Those for the views work also while a button or a list
//! has the keyboard from a click; one that got it by the Tab key keeps Space.

use std::sync::atomic::AtomicBool;
use std::time::Instant;

use dfv_engine::export::formats::SaveFormat;
use dfv_engine::work::{draw_workers, workers_for};

use super::super::model::offered;
use super::super::words;
use super::make::Look;
use super::Choice;
use crate::viewer::arrows::inside;
use crate::viewer::chrome::clip;
use crate::viewer::os::{Cursor, Event, Key, Msg, Pointer, Second, Win};
use crate::viewer::remote::uncovered;
use crate::viewer::render::{draw_canvas_with, shift, BackBuffer, Rect, Source};
use crate::viewer::ui::access::{Kind, Parts};
use crate::viewer::ui::edit::shown;
use crate::viewer::ui::host::Host;
use crate::viewer::ui::layout::MARGIN;
use crate::viewer::ui::style::{wanted, Role};
use crate::viewer::ui::{Change, Control, Id, Node, Tree};
use crate::viewer::view::{level_for, Geom, View, ZOOM_STEP};

pub mod id {
    use super::Id;

    pub const FORMAT_WORD: Id = 0;
    pub const FORMAT: Id = 1;
    pub const QUALITY_WORD: Id = 2;
    pub const QUALITY: Id = 3;
    pub const LOSSLESS: Id = 4;
    pub const UPDATE: Id = 5;
    pub const ROOM: Id = 6;
    pub const SIDE: Id = 7;
    pub const TURNS: Id = 8;
    pub const SWAP: Id = 9;
}

/// For a screen reader: the views, the text and the line below them.
const VIEWS: Id = 100;
const TEXT: Id = 102;
const HINT_LINE: Id = 103;

const UPDATE: &str = "Update preview";
/// The settings are others than those of what is shown.
const UPDATE_NEW: &str = "Update preview  \u{25cf}";
const UPDATE_TIP: &str = "Make the preview again with these settings (Enter)";
const SIDE_BY_SIDE: &str = "Side by side";
const IN_TURN: &str = "One at a time";
const SHOW_ORIGINAL: &str = "Show the original";
const SHOW_SAVED: &str = "Show the saved picture";
const SWAP_TIP: &str = "Switch between the saved picture and the original (Space)";
const ORIGINAL: &str = "Original  (the same pixels, not compressed)";
const SAVING: &str = "A file is being saved. A new preview can be made when that is done.";
const HINT: &str = "Scroll to zoom and drag to pan: both views follow.  F fits, 1 is 100%: compression shows best at 100% or \
                    closer.  Space switches views in One at a time.  Esc closes.";

/// Lengths at 96 dpi: between the views and what is around them; from a title to
/// its view; and how low a view gets before words make room for it.
const GAP: f64 = 6.0;
const UNDER_TITLE: f64 = 3.0;
const LEAST: f64 = 200.0;
/// The arrow keys move the views by so much of their width; more with Shift.
const STEP: f64 = 0.1;
const FAR: f64 = 0.5;
/// Room enough to measure in.
const ANY: i32 = 1 << 15;
const TIMER: usize = 1;
/// A thread draws so many pixels at least.
const EACH: usize = 1 << 17;

/// What the user wants in the window.
#[derive(Clone, Copy, Debug)]
pub enum Wish {
    Format(&'static SaveFormat),
    Quality(u8, bool),
    Update,
    Cancel,
    /// The window has gone.
    Gone,
}

pub struct Window {
    pub(super) look: Look,
    /// Beside each other; and if not: the original is shown.
    pub side: bool,
    pub(super) original: bool,
    /// Enlarged, both are squares, as the viewer's picture was when this was made.
    pub sharp: bool,
    choice: Choice,
    /// A preview is being made: Esc gives that up, not the window.
    busy: bool,
    /// A file is being saved: none can be made.
    saving: bool,
    pub(super) view: View,
    /// The views' size; the first time there is one the zoom becomes 100%.
    geom: Option<Geom>,
    /// Where they are; one not shown is empty.
    pub(super) canvases: [Rect; 2],
    /// What the window's buffer (it is at `buf`) shows of each now: all of its
    /// place at this view; None: something else, or not all.
    there: [Option<View>; 2],
    buf: usize,
    /// In turn: what the one not shown looked like at this view. Whoever compares
    /// goes to and fro.
    kept: Option<(usize, View, Vec<u8>)>,
    /// The controls. (Its place is all of the window, or its list had no room.)
    pub(super) strip: Host,
    pub(super) titles: [Words; 2],
    pub(super) text: Words,
    pub(super) hint: Words,
    /// The size and dpi all that was placed for, and by which of the user's settings
    /// (`style::wanted`); None: it is to be placed anew.
    laid: Option<(i32, i32, u32, u32)>,
    formats: Vec<&'static SaveFormat>,
    win: Win,
    owner: Win,
    wishes: Vec<Wish>,
    gone: bool,
    /// Where the views are held.
    drag: Option<(i32, i32)>,
    at: (i32, i32),
    timer: Option<Instant>,
}

impl Window {
    pub fn new(look: Box<Look>, side: bool, host: fn(Tree) -> Host) -> Window {
        let formats = offered();
        let choice = look.choice;
        let quality = Control::Number {
            value: 0.0,
            text: String::new(),
            min: 1.0,
            max: 100.0,
            step: 1.0,
            decimals: 0,
            suffix: "",
            wraps: false,
            live: true,
        };
        let labels = formats.iter().map(|f| f.label.to_string()).collect();
        let list = Control::Combo { items: labels, chosen: None, text: String::new(), typed: false };
        let tip = |n: Node, tip: &str| Node { tip: tip.into(), ..n };
        let mut nodes = vec![
            Node::new(id::FORMAT_WORD, Control::Label, words::FORMAT),
            Node::new(id::FORMAT, list, words::FORMAT),
            Node::new(id::QUALITY_WORD, Control::Label, words::QUALITY),
            Node::new(id::QUALITY, quality, words::QUALITY),
            Node::new(id::LOSSLESS, Control::Tick { on: false }, words::LOSSLESS),
            tip(Node::new(id::UPDATE, Control::Button, UPDATE), UPDATE_TIP),
            Node::new(id::ROOM, Control::Label, "  "),
            Node::new(id::SIDE, Control::Radio { on: side }, SIDE_BY_SIDE),
            Node::new(id::TURNS, Control::Radio { on: !side }, IN_TURN),
            tip(Node::new(id::SWAP, Control::Button, SHOW_ORIGINAL), SWAP_TIP),
        ];
        nodes.iter_mut().for_each(|n| n.beside = true);
        let mut w = Window {
            sharp: false,
            look: *look,
            side,
            original: false,
            choice,
            busy: false,
            saving: false,
            view: View::default(),
            geom: None,
            canvases: Default::default(),
            there: [None; 2],
            buf: 0,
            kept: None,
            strip: host(Tree { nodes, ..Tree::default() }),
            titles: [Words::new(host, Role::Text), Words::new(host, Role::Text)],
            text: Words::new(host, Role::Text),
            hint: Words::new(host, Role::Dim),
            laid: None,
            formats,
            win: Win::default(),
            owner: Win::default(),
            wishes: Vec::new(),
            gone: false,
            drag: None,
            at: (0, 0),
            timer: None,
        };
        w.titles[0].say(ORIGINAL);
        w.says(None, false);
        w.shows();
        w
    }

    // ------------------------------------------------- what the `Previewer` tells it

    /// Its window is there (None: there could be none), over the viewer's `owner`.
    pub fn opened(&mut self, win: Option<Win>, owner: Win) {
        self.owner = owner;
        match win {
            Some(win) => self.win = win,
            None => {
                self.gone = true;
                self.wish(Wish::Gone);
            }
        }
    }

    /// It is on the screen. (Until its window is made `win` is none at all.)
    fn there(&self) -> bool {
        !self.gone && self.win != Win::default()
    }

    pub fn front(&self) {
        if self.there() {
            self.win.front();
        }
    }

    #[cfg(test)]
    pub fn win(&self) -> Win {
        self.win
    }

    pub fn close(&self) {
        if self.there() {
            self.win.close();
        }
    }

    /// What the user has wanted since this was asked last.
    pub fn wishes(&mut self) -> Vec<Wish> {
        std::mem::take(&mut self.wishes)
    }

    /// Another preview. One of the same size keeps the place that is looked at.
    pub fn show(&mut self, look: Box<Look>) {
        if look.size != self.look.size {
            self.geom = None;
        }
        self.look = *look;
        self.forget();
        self.shows();
    }

    fn shows(&mut self) {
        self.titles[1].say(&format!("Saved as {}", self.look.choice.words()));
        self.text.say(&self.look.text);
        self.chosen(self.look.choice);
        self.anew();
    }

    /// The format, the quality and lossless as the panel has them now.
    pub fn chosen(&mut self, choice: Choice) {
        self.choice = choice;
        self.controls();
        self.settle();
    }

    /// The line at the bottom; None: the usual one. `busy`: a preview is being made.
    pub fn says(&mut self, line: Option<&str>, busy: bool) {
        self.busy = busy;
        self.hint.role(if line.is_some() { Role::Text } else { Role::Dim });
        self.hint.say(line.unwrap_or(if self.saving { SAVING } else { HINT }));
        self.anew();
    }

    /// A file is being saved now, or no longer.
    pub fn saving(&mut self, saving: bool) {
        self.saving = saving;
        self.controls();
        self.settle();
        self.says(None, self.busy);
    }

    // ------------------------------------------------------------------ the controls

    /// They say what is chosen.
    fn controls(&mut self) {
        let Choice { format, quality, lossless } = self.choice;
        let exact = lossless && format.lossless;
        let new = self.choice.words() != self.look.choice.words();
        let at = self.formats.iter().position(|f| f.key == format.key);
        let tree = &mut self.strip.tree;
        // (Half a number typed stays as it is.)
        let typed = tree.typed && tree.focus == Some(id::QUALITY);
        for n in &mut tree.nodes {
            match (n.id, &mut n.control) {
                (id::FORMAT, Control::Combo { chosen, text, .. }) => {
                    (*chosen, *text) = (at, format.label.into());
                }
                (id::QUALITY_WORD, _) => n.shown = format.quality != 0,
                (id::QUALITY, Control::Number { value, text, .. }) => {
                    if !typed || *value != quality.into() {
                        (*value, *text) = (quality.into(), shown(quality.into(), 0));
                    }
                    (n.shown, n.enabled) = (format.quality != 0, !exact);
                }
                (id::LOSSLESS, Control::Tick { on }) => (n.shown, *on) = (format.lossless, exact),
                (id::UPDATE, _) => {
                    n.words = if new { UPDATE_NEW } else { UPDATE }.into();
                    n.enabled = !self.saving;
                }
                (id::SIDE, Control::Radio { on }) => *on = self.side,
                (id::TURNS, Control::Radio { on }) => *on = !self.side,
                (id::SWAP, _) => {
                    n.enabled = !self.side;
                    n.words = if self.original && !self.side { SHOW_SAVED } else { SHOW_ORIGINAL }.into();
                }
                _ => {}
            }
        }
    }

    fn changed(&mut self, changes: Vec<Change>) {
        for change in changes {
            match change {
                Change::Chosen(id::FORMAT, i) => {
                    let Some(format) = self.formats.get(i) else { continue };
                    // (The model knows its quality, and says so in a moment.)
                    self.choice.format = format;
                    self.wish(Wish::Format(format));
                }
                Change::Number(id::QUALITY, to) => {
                    self.choice.quality = to.clamp(1.0, 100.0) as u8;
                    self.wish(Wish::Quality(self.choice.quality, self.choice.lossless));
                }
                Change::Ticked(id::LOSSLESS, on) => {
                    self.choice.lossless = on;
                    self.wish(Wish::Quality(self.choice.quality, on));
                }
                Change::Ticked(id::SIDE, _) => self.beside(true),
                Change::Ticked(id::TURNS, _) => self.beside(false),
                Change::Pressed(id::SWAP) => self.swap(),
                Change::Pressed(id::UPDATE) => self.wish(Wish::Update),
                _ => continue,
            }
            self.controls();
        }
    }

    fn wish(&mut self, wish: Wish) {
        self.wishes.push(wish);
        self.owner.post(Msg::Tool);
    }

    fn beside(&mut self, side: bool) {
        self.side = side;
        self.anew();
    }

    fn swap(&mut self) {
        if !self.side {
            self.original = !self.original;
            self.anew();
        }
    }

    // --------------------------------------------------------------- where all is

    /// All of it is another: to be placed and drawn anew.
    fn anew(&mut self) {
        self.laid = None;
        self.again(None);
    }

    /// This part is to be drawn anew. (All of a window that is still to be made is.)
    fn again(&self, part: Option<Rect>) {
        if self.there() {
            self.win.invalidate(part);
        }
    }

    /// Nothing that was drawn of the views is of use any more.
    fn forget(&mut self) {
        (self.there, self.kept) = ([None; 2], None);
    }

    /// Whether view `i` is shown: 0 the original, 1 what was saved.
    fn seen(&self, i: usize) -> bool {
        self.side || (i == 0) == self.original
    }

    fn place(&mut self, w: i32, h: i32, dpi: u32) {
        let laid = Some((w, h, dpi, wanted().0));
        if self.laid == laid {
            return;
        }
        self.laid = laid;
        self.strip.place(Rect { x: 0, y: 0, w, h }, dpi);
        self.strip.settle();
        let style = self.strip.style();
        let [m, gap, under, least] = [MARGIN, GAP, UNDER_TITLE, LEAST].map(|v| style.px(v));
        let wide = (w - 2 * m).max(0);
        let n = if self.side { 2 } else { 1 };
        // (Equally wide, so that both show as much.)
        let one = ((wide - (n - 1) * gap) / n).max(0);
        let top = self.strip.tree.height - m + gap;
        let seen = [0, 1].map(|i| self.seen(i));
        // (As high as the other's too: a switch between them moves nothing.)
        let title = self.titles.iter_mut().map(|t| t.high(one, m, dpi)).max().unwrap_or(0);
        let y = top + title + under;
        let [text, hint] = [&mut self.text, &mut self.hint].map(|t| match t.high(wide, m, dpi) {
            0 => 0,
            high => high + gap,
        });
        // In a low window the views come first, then the text, then the hint.
        let room = h - m - y;
        let hint = if room - text - hint < least { 0 } else { hint };
        let text = if room - text < least.min(room / 2) { 0 } else { text };
        let high = (room - text - hint).max(0);
        let before = self.canvases;
        for i in 0..2 {
            let x = m + if self.side { i as i32 * (one + gap) } else { 0 };
            let of = |y: i32, h: i32| if seen[i] { Rect { x, y, w: one, h } } else { Rect::default() };
            self.canvases[i] = of(y, high);
            self.titles[i].place(of(top, title), m, dpi);
        }
        // (After a switch the one is where the other was.)
        let place = |c: [Rect; 2]| c.into_iter().find(|c| c.w > 0);
        if before != self.canvases && (self.side || before[0].w > 0 && before[1].w > 0 || place(before) != place(self.canvases)) {
            self.forget();
        }
        let row = |y: i32, high: i32| if high > 0 { Rect { x: m, y: y + gap, w: wide, h: high - gap } } else { Rect::default() };
        self.text.place(row(y + high, text), m, dpi);
        self.hint.place(row(y + high + text, hint), m, dpi);

        let (pw, ph) = self.look.size;
        let geom = Geom { w: pw, h: ph, cw: one as f64, ch: high as f64, s: dpi as f64 / 96.0, grows: false };
        match self.geom.replace(geom) {
            Some(old) if old == geom => {}
            Some(_) => self.view.resized(&geom),
            None => {
                // Compression is seen at 100%.
                self.view = View { zoom: 1.0, cx: pw as f64 / 2.0, cy: ph as f64 / 2.0, fitted: false };
                self.view.clamp(&geom);
            }
        }
    }

    // ------------------------------------------------------------------- the views

    /// Move or zoom both.
    fn look(&mut self, change: impl FnOnce(&mut View, &Geom)) {
        let (Some(geom), before) = (self.geom, self.view) else { return };
        change(&mut self.view, &geom);
        if self.view != before {
            self.canvases.iter().filter(|c| c.w > 0).for_each(|c| self.again(Some(*c)));
        }
    }

    /// The view at a point of the window, and that point in it.
    fn under(&self, x: i32, y: i32) -> Option<(f64, f64)> {
        let c = self.canvases.iter().find(|c| inside(**c, x, y))?;
        Some(((x - c.x) as f64, (y - c.y) as f64))
    }

    /// View `i` in the buffer as it is to be now, `part` of it for certain. What
    /// was drawn before is moved or put back where that will do.
    fn draw_view(&mut self, i: usize, buf: &mut BackBuffer, part: Rect) {
        let (c, view) = (self.canvases[i], self.view);
        let part = clip(part, c);
        if part.w == 0 || part.h == 0 {
            return;
        }
        if !self.side && self.there[1 - i].take() == Some(view) {
            // The other's drawing is there: it is put away for this one's.
            let kept = self.kept.take().filter(|k| k.2.len() == c.w as usize * c.h as usize * 4);
            let known = kept.as_ref().is_some_and(|k| (k.0, k.1) == (i, view));
            let pixels = kept.map_or_else(|| dfv_engine::zeros(c.w as usize * c.h as usize * 4).ok(), |k| Some(k.2));
            self.there[i] = known.then_some(view);
            // (Without memory for it the other is drawn anew when it is wanted.)
            if let Some(mut pixels) = pixels {
                exchange(buf, c, &mut pixels);
                self.kept = Some((1 - i, view, pixels));
            }
            if known {
                return;
            }
        }
        match self.there[i].and_then(|old| steps(&old, &view)) {
            Some((0, 0)) => self.draw_part(i, buf, part),
            Some((dx, dy)) => {
                let stride = buf.stride();
                shift(buf.pixels(), stride, c, dx, dy);
                uncovered(c, dx, dy).into_iter().for_each(|r| self.draw_part(i, buf, r));
            }
            None => {
                self.draw_part(i, buf, part);
                self.there[i] = None;
                if part != c {
                    return;
                }
            }
        }
        self.there[i] = Some(view);
    }

    /// `r`, inside view `i`, drawn from the picture.
    fn draw_part(&self, i: usize, buf: &mut BackBuffer, r: Rect) {
        let (c, view) = (self.canvases[i], &self.look.views[i]);
        let (p, colour) = (&view.pixels, view.colour.as_deref());
        let (w, h) = self.look.size;
        let k = level_for(self.view.zoom, p.levels.len() as u32);
        let level = if k == 0 { &p.rgb } else { &p.levels[k as usize - 1] };
        let (w, h) = (w >> k, h >> k);
        let row = w as usize * 3;
        let rows = |y0: u32, y1: u32| level.get(y0 as usize * row..y1 as usize * row);
        let (src, view) = (Source::new(w, h, row, &rows).sharp(self.sharp), self.view.at_level(k));
        let todo: Vec<AtomicBool> = (c.y..c.y + c.h).map(|y| AtomicBool::new(y >= r.y && y < r.y + r.h)).collect();
        let drawn: Vec<AtomicBool> = todo.iter().map(|_| AtomicBool::new(false)).collect();
        let cols = ((r.x - c.x) as usize, (r.x + r.w - c.x) as usize);
        // (More than for the viewer's picture, which has a first frame to think of: the
        // threads are there from the making.)
        let workers = draw_workers(r.h as usize, r.w as usize, view.zoom).max(workers_for(r.h as usize * r.w as usize, EACH));
        let stride = buf.stride();
        draw_canvas_with(&src, &view, buf.pixels(), stride, c, cols, &todo, &drawn, workers, colour);
    }

    // -------------------------------------------------------------- what is done here

    fn key(&mut self, key: Key, shift: bool, repeat: bool) -> bool {
        let button = |id: Id| self.strip.tree.node(id).is_some_and(|n| n.control == Control::Button);
        let (width, height) = self.geom.map_or((0.0, 0.0), |g| (g.cw, g.ch));
        let far = if shift { FAR } else { STEP };
        // (By whole pixels: what is drawn can move.)
        let pan = |x: f64, y: f64| move |v: &mut View, g: &Geom| v.pan_by((x * far * width).round(), (y * far * height).round(), g);
        match key {
            Key::Escape if !repeat => match self.busy {
                true => self.wish(Wish::Cancel),
                false => self.close(),
            },
            Key::Enter if repeat => {}
            Key::Enter if !self.strip.tree.focus.is_some_and(button) => {
                let typed = self.strip.take();
                self.changed(typed);
                self.wish(Wish::Update);
            }
            Key::Char('f' | 'F' | '0') => self.look(|v, g| *v = View::fitted(g)),
            Key::Char('1') => self.look(|v, g| v.set_zoom(1.0, None, g)),
            Key::Char('+' | '=') => self.look(|v, g| v.set_zoom(v.zoom * ZOOM_STEP, None, g)),
            Key::Char('-') => self.look(|v, g| v.set_zoom(v.zoom / ZOOM_STEP, None, g)),
            Key::Char(' ') if !repeat => {
                self.swap();
                self.controls();
            }
            Key::Left => self.look(pan(-1.0, 0.0)),
            Key::Right => self.look(pan(1.0, 0.0)),
            Key::Up => self.look(pan(0.0, -1.0)),
            Key::Down => self.look(pan(0.0, 1.0)),
            _ => return false,
        }
        true
    }

    /// An event for the views; false: it is for the controls.
    fn for_views(&mut self, event: Event) -> bool {
        // (All is an open list's.)
        if self.strip.tree.list.is_some() || self.strip.tree.active.is_some() {
            return false;
        }
        match event {
            Event::Pointer { what: Pointer::Move, x, y, .. } if self.drag.is_some() => {
                if let Some((x0, y0)) = self.drag.replace((x, y)) {
                    self.look(|v, g| v.pan_by((x0 - x) as f64, (y0 - y) as f64, g));
                }
            }
            Event::Pointer { what: Pointer::Release, .. } if self.drag.is_some() => self.drag = None,
            Event::Pointer { what: what @ (Pointer::Press | Pointer::DoubleClick), x, y, .. } => {
                let Some(at) = self.under(x, y) else { return false };
                let typed = self.strip.leave();
                self.changed(typed);
                self.drag = Some((x, y));
                if what == Pointer::DoubleClick {
                    self.look(|v, g| v.double_click(at, g));
                }
            }
            Event::Wheel { x, y, delta, .. } => {
                let Some(at) = self.under(x, y) else { return false };
                self.look(|v, g| v.wheel(delta as f64, at, g));
            }
            // A number has the digits, and a control the keys that mean something
            // to it.
            Event::Key { key, mods, repeat } if !mods.ctrl => {
                let number = self.strip.tree.focus == Some(id::QUALITY);
                let own = match key {
                    Key::Escape => false,
                    Key::Enter => self.strip.tree.focus.is_some_and(|id| id == id::UPDATE || id == id::SWAP),
                    Key::Char(c) if number => c.is_ascii_digit(),
                    _ => self.strip.tree.focus.is_some(),
                };
                return !own && self.key(key, mods.shift, repeat);
            }
            _ => return false,
        }
        true
    }

    /// Show what is another now, and have the timer for what is held.
    fn settle(&mut self) {
        let before = self.strip.tree.height;
        self.strip.settle();
        if self.strip.tree.height != before {
            // (A line more, or less.)
            self.anew();
        }
        for part in self.strip.stale() {
            self.again(Some(part));
        }
        let due = self.strip.due();
        if due != self.timer && self.there() {
            self.timer = due;
            match due {
                Some(at) => {
                    let ms = at.saturating_duration_since(Instant::now()).as_secs_f64() * 1e3;
                    self.win.timer(TIMER, ms.ceil().max(1.0) as u32);
                }
                None => self.win.stop_timer(TIMER),
            }
        }
    }
}

impl Second for Window {
    fn draw(&mut self, buf: &mut BackBuffer, part: Rect) {
        self.place(buf.w, buf.h, self.win.dpi());
        let at = buf.pixels().as_ptr() as usize;
        if std::mem::replace(&mut self.buf, at) != at {
            self.there = [None; 2];
        }
        self.strip.stale();
        for r in around(part, self.canvases, (buf.w, buf.h)) {
            self.strip.draw(buf, r);
            for t in self.titles.iter_mut().chain([&mut self.text, &mut self.hint]) {
                t.draw(buf, r);
            }
        }
        [0, 1].into_iter().for_each(|i| self.draw_view(i, buf, part));
        for r in self.strip.over() {
            self.strip.draw(buf, clip(part, r));
            if self.canvases.iter().any(|c| clip(r, *c).w > 0 && clip(r, *c).h > 0) {
                self.there = [None; 2];
            }
        }
    }

    fn hear(&mut self, event: Event) {
        match event {
            Event::Closed => {
                self.gone = true;
                self.wish(Wish::Gone);
                return;
            }
            Event::Pointer { x, y, .. } => self.at = (x, y),
            Event::Left => self.drag = None,
            Event::Timer(_) => {
                // (It would come again and again; `settle` sets the next.)
                self.win.stop_timer(TIMER);
                self.timer = None;
            }
            _ => {}
        }
        if !self.for_views(event) {
            let heard = self.strip.hear(event, Instant::now(), self.win);
            let free = heard.is_none();
            self.changed(heard.unwrap_or_default());
            match event {
                Event::Key { key, mods, repeat } if free && !mods.ctrl => drop(self.key(key, mods.shift, repeat)),
                // After a click the keys are the views' again. (A number keeps them.)
                Event::Pointer { what: Pointer::Release, .. } if self.strip.tree.list.is_none() && self.strip.tree.focus != Some(id::QUALITY) => {
                    self.strip.leave();
                }
                _ => {}
            }
        }
        self.settle();
    }

    /// The controls, and what is shown and said below them.
    fn parts(&self, parts: &mut Parts) {
        self.strip.parts(parts);
        for i in (0..2).filter(|&i| self.canvases[i].w > 0) {
            parts.add(VIEWS + i as Id, Kind::Picture, self.titles[i].says(), self.canvases[i]);
        }
        for (id, words, kind) in [(TEXT, &self.text, Kind::Words), (HINT_LINE, &self.hint, Kind::News)] {
            if !words.says().trim().is_empty() {
                parts.add(id, kind, words.says().trim(), words.at);
            }
        }
    }

    fn cursor(&self) -> Cursor {
        match self.drag {
            Some(_) => Cursor::Grab,
            None => self.strip.cursor(self.at.0, self.at.1).unwrap_or_default(),
        }
    }
}

/// By how many pixels what `old` shows has moved in `new`, if that is all.
fn steps(old: &View, new: &View) -> Option<(i32, i32)> {
    let by = |old: f64, new: f64, zoom: f64| {
        let by = (old - new) * zoom;
        ((by - by.round()).abs() < 1e-6 && by.abs() < 1e9).then_some(by.round() as i32)
    };
    if old.zoom != new.zoom {
        return None;
    }
    Some((by(old.cx, new.cx, new.zoom)?, by(old.cy, new.cy, new.zoom)?))
}

/// What the buffer has at `c` for `pixels`, and the other way round.
fn exchange(buf: &mut BackBuffer, c: Rect, pixels: &mut [u8]) {
    let (stride, x, n) = (buf.stride(), c.x as usize * 4, c.w as usize * 4);
    let rows = buf.pixels().chunks_exact_mut(stride).skip(c.y as usize);
    rows.zip(pixels.chunks_exact_mut(n)).for_each(|(row, kept)| row[x..x + n].swap_with_slice(kept));
}

/// `part` of a window of this size without the views in it, whose middle parts
/// (`canvases`, one beside the other) are as high.
fn around(part: Rect, canvases: [Rect; 2], (w, h): (i32, i32)) -> Vec<Rect> {
    let views: Vec<Rect> = canvases.into_iter().filter(|c| c.w > 0 && c.h > 0).collect();
    let Some(first) = views.first() else { return vec![part] };
    let (top, end) = (first.y, first.y + first.h);
    let mut all = vec![Rect { x: 0, y: 0, w, h: top }, Rect { x: 0, y: end, w, h: h - end }];
    let mut x = 0;
    for c in views {
        all.push(Rect { x, y: top, w: c.x - x, h: end - top });
        x = c.x + c.w;
    }
    all.push(Rect { x, y: top, w: w - x, h: end - top });
    all.into_iter().map(|r| clip(part, r)).filter(|r| r.w > 0 && r.h > 0).collect()
}

/// Words at a place of their own.
pub(super) struct Words {
    host: Host,
    pub(super) at: Rect,
}

impl Words {
    fn new(host: fn(Tree) -> Host, role: Role) -> Words {
        let label = Node { role, grow: true, ..Node::new(0, Control::Label, "") };
        Words { host: host(Tree { nodes: vec![label], ..Tree::default() }), at: Rect::default() }
    }

    fn say(&mut self, words: &str) {
        self.host.say(0, words, false);
    }

    pub(super) fn says(&self) -> &str {
        &self.host.tree.nodes[0].words
    }

    fn role(&mut self, role: Role) {
        self.host.tree.nodes[0].role = role;
    }

    /// How high they are when they are `w` wide. (The host keeps `margin` around.)
    fn high(&mut self, w: i32, margin: i32, dpi: u32) -> i32 {
        self.host.place(Rect { x: 0, y: 0, w: w + 2 * margin, h: ANY }, dpi);
        self.host.settle();
        self.host.tree.height - 2 * margin
    }

    fn place(&mut self, at: Rect, margin: i32, dpi: u32) {
        self.at = at;
        self.host.place(Rect { x: at.x - margin, y: at.y - margin, w: at.w + 2 * margin, h: at.h + 2 * margin }, dpi);
    }

    fn draw(&mut self, buf: &mut BackBuffer, part: Rect) {
        self.host.draw(buf, clip(part, self.at));
    }
}
