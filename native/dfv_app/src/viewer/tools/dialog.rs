//! A box of the viewer's own over its window, made of `ui`'s controls: the
//! options of "Save as" (`options`), the question when the window is closed
//! during a save (`close`). The window under it hears nothing until it has gone
//! (`Win::dialog`).
//!
//! Whoever opens one keeps it as `Rc<RefCell<Dialog>>`, hands it to
//! `Dialog::open` for `Desk::outside`, and tells it of its window (`shown`).
//! `Msg::Tool` comes to the viewer's window when it has gone: `ended` says then
//! by which button, and `tree` what the controls hold.
//!
//! The keys are those of Qt's dialogs. Enter presses the button that has the
//! keyboard, else the usual one (`usual`); on a tick too, which Space switches.
//! What was typed counts first. Esc and the window's close button are `no`.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use super::slot::{Outside, Told};
use crate::viewer::os::{Cursor, Event, Key, Mods, Msg, Second, Win};
use crate::viewer::render::{BackBuffer, Rect};
use crate::viewer::ui::access::Parts;
use crate::viewer::ui::host::Host;
use crate::viewer::ui::layout::MARGIN;
use crate::viewer::ui::{Change, Control, Id, Tree};

/// As wide as it is at least (1.1.0's box of options) and at most, at 96 dpi: a
/// file's name may be long, and is broken then. (The most grows with the words.)
const LEAST: f64 = 380.0;
const MOST: f64 = 640.0;
/// Room enough to measure in.
const ANY: i32 = 1 << 15;
const TIMER: usize = 1;

pub struct Dialog {
    title: String,
    host: Host,
    /// Its own window, once there is one, and the viewer's.
    win: Win,
    owner: Win,
    /// The button Enter presses, and the one Esc stands for.
    usual: Id,
    no: Id,
    /// What another value of a control changes in the others.
    follow: fn(&mut Tree, Change),
    pressed: Option<Id>,
    gone: bool,
    at: (i32, i32),
    timer: Option<Instant>,
}

impl Dialog {
    /// `first`: the control that has the keyboard at first.
    pub fn new(title: String, host: Host, usual: Id, no: Id, first: Id, follow: fn(&mut Tree, Change)) -> Dialog {
        let mut d = Dialog {
            title,
            host,
            win: Win::default(),
            owner: Win::default(),
            usual,
            no,
            follow,
            pressed: None,
            gone: false,
            at: (0, 0),
            timer: None,
        };
        d.host.tree.focus = Some(first);
        d
    }

    pub fn tree(&self) -> &Tree {
        &self.host.tree
    }

    /// What `Desk::outside` is to do: show it. `Tool::told` hears of its window.
    pub fn open(this: &Rc<RefCell<Dialog>>) -> Outside {
        let this = this.clone();
        Box::new(move |over| {
            let (title, client) = {
                let mut d = this.borrow_mut();
                d.owner = over;
                (d.title.clone(), d.size(over.dpi(), over.screen()))
            };
            Told::Window(over.dialog(&title, client, this))
        })
    }

    /// Its window is there; None: there could be none.
    pub fn shown(&mut self, win: Option<Win>) {
        match win {
            Some(win) => self.win = win,
            None => self.gone = true,
        }
    }

    /// The button that ended it, once its window has gone. (None in that: there
    /// was no window.)
    pub fn ended(&self) -> Option<Option<Id>> {
        self.gone.then_some(self.pressed)
    }

    /// The button that ends it, though its window may be there still.
    pub fn pressed(&self) -> Option<Id> {
        self.pressed
    }

    pub fn front(&self) {
        self.win.front();
    }

    /// Its label `id` says something else from now on. Nothing moves for it.
    pub fn say(&mut self, id: Id, words: &str) {
        self.host.say(id, words, true);
        self.settle();
    }

    /// The window it was opened over, if it was.
    pub fn over(&self) -> Option<Win> {
        Some(self.owner).filter(|w| *w != Win::default())
    }

    #[cfg(test)]
    pub fn window(&self) -> Win {
        self.win
    }

    /// Take it away.
    pub fn close(&self) {
        if !self.gone {
            self.win.close();
        }
    }

    /// How large it is at `dpi` on a screen with this much room: as wide as its
    /// words, which are not broken for it (but those that `grow` are).
    pub fn size(&mut self, dpi: u32, room: (i32, i32)) -> (i32, i32) {
        let tree = self.host.tree.clone();
        for n in &mut self.host.tree.nodes {
            n.shown &= !(n.grow && n.control == Control::Label);
            n.grow = false;
        }
        self.host.place(Rect { x: 0, y: 0, w: ANY, h: ANY }, dpi);
        let right = self.host.tree.nodes.iter().map(|n| n.rect.x + n.rect.w).max().unwrap_or(0);
        self.host.tree = tree;
        let style = self.host.style();
        let w = (right + style.px(MARGIN)).min(style.px(MOST * style.text)).max(style.px(LEAST)).min(room.0.max(1));
        self.host.place(Rect { x: 0, y: 0, w, h: ANY - 1 }, dpi);
        let h = self.host.tree.height.min(room.1.max(1));
        self.host.place(Rect { x: 0, y: 0, w, h }, dpi);
        (w, h)
    }

    /// Button `id` is pressed: the window goes, and then all is known.
    fn end(&mut self, id: Id) {
        if self.pressed.is_none() {
            self.pressed = Some(id);
            self.win.close();
        }
    }

    fn changed(&mut self, changes: Vec<Change>) {
        for change in changes {
            match change {
                Change::Pressed(id) => self.end(id),
                Change::Look => {}
                other => (self.follow)(&mut self.host.tree, other),
            }
        }
    }

    fn key(&mut self, key: Key, repeat: bool) -> bool {
        let button = |id: Id| self.tree().node(id).is_some_and(|n| n.control == Control::Button);
        match key {
            Key::Escape if !repeat => self.end(self.no),
            // (Still held from the dialog before, or from the click on "Save as".)
            Key::Enter if repeat => {}
            Key::Enter if !self.tree().focus.is_some_and(button) => {
                let typed = self.host.take();
                self.changed(typed);
                self.end(self.usual);
            }
            _ => return false,
        }
        true
    }

    /// Show what is another now, and have the timer for what is held.
    fn settle(&mut self) {
        self.host.settle();
        for part in self.host.stale() {
            self.win.invalidate(Some(part));
        }
        let due = self.host.due();
        if due != self.timer {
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

impl Second for Dialog {
    fn draw(&mut self, buf: &mut BackBuffer, part: Rect) {
        let (dpi, whole) = (self.win.dpi(), Rect { x: 0, y: 0, w: buf.w, h: buf.h });
        self.host.place(whole, dpi);
        // (On a screen of another scale the system gives it the size: a pixel or
        // two too low is no reason for a scroll bar.)
        let h = self.host.tree.height;
        if h > whole.h && h <= whole.h + self.host.style().px(MARGIN) {
            self.host.place(Rect { h, ..whole }, dpi);
        }
        self.host.stale();
        self.host.draw(buf, part);
    }

    fn hear(&mut self, event: Event) {
        match event {
            Event::Closed => {
                self.pressed.get_or_insert(self.no);
                self.gone = true;
                self.owner.post(Msg::Tool);
                return;
            }
            Event::Pointer { x, y, .. } => self.at = (x, y),
            Event::Timer(_) => {
                // (It would come again and again; `settle` sets the next.)
                self.win.stop_timer(TIMER);
                self.timer = None;
            }
            Event::Key { key, mods: Mods { ctrl: false, .. }, repeat } if self.key(key, repeat) => return self.settle(),
            _ => {}
        }
        if self.pressed.is_none() {
            let changes = self.host.hear(event, Instant::now(), self.win);
            self.changed(changes.unwrap_or_default());
        }
        self.settle();
    }

    fn parts(&self, parts: &mut Parts) {
        parts.asks = true;
        self.host.parts(parts);
    }

    fn cursor(&self) -> Cursor {
        self.host.cursor(self.at.0, self.at.1).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests;
