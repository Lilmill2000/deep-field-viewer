//! A message box of the viewer's own, in a second window over the first: its
//! words, and "OK" or "Yes" and "No". Enter presses the first, or the button that
//! has the keyboard; Y and N theirs; Esc and the window's close button leave the
//! question without an answer.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use super::{End, Outcome, Tell};
use crate::viewer::os::{Answer, Buttons, Cursor, Event, Key, Second, Win};
use crate::viewer::render::{BackBuffer, Rect};
use crate::viewer::ui::host::Host;
use crate::viewer::ui::layout::MARGIN;
use crate::viewer::ui::{Change, Control, Id, Node, Tree};

/// As wide as its words, within these (at 96 dpi).
const LEAST: f64 = 260.0;
const MOST: f64 = 560.0;
/// Room enough to measure in.
const ANY: i32 = 1 << 15;
const TIMER: usize = 1;

const WORDS: Id = 1;
const ROOM: Id = 2;
pub(super) const FIRST: Id = 3;
pub(super) const SECOND: Id = 4;

struct Message {
    host: Host,
    win: Win,
    two: bool,
    pressed: Option<Id>,
    to: Tell,
    at: (i32, i32),
}

/// Show it. None: there could be no window.
pub(super) fn show(over: Win, title: &str, text: &str, buttons: Buttons, to: Tell) -> Option<End> {
    let two = buttons == Buttons::YesNo;
    let button = |id, words| Node { beside: true, ..Node::new(id, Control::Button, words) };
    let mut nodes = vec![Node::new(WORDS, Control::Label, text), Node { grow: true, ..Node::new(ROOM, Control::Label, "") }];
    nodes.push(button(FIRST, if two { "Yes" } else { "OK" }));
    if two {
        nodes.push(button(SECOND, "No"));
    }
    let mut host = Host::new(Tree { nodes, focus: Some(FIRST), ..Default::default() });
    let client = size(&mut host, over.dpi(), over.screen());
    let this = Rc::new(RefCell::new(Message { host, win: Win::default(), two, pressed: None, to, at: (0, 0) }));
    let win = over.second(title, client, this.clone())?;
    this.borrow_mut().win = win;
    #[cfg(test)]
    super::BOX.set((text.into(), win));
    Some(Box::new(move || win.close()))
}

/// How large it is at `dpi` on a screen with this much room.
fn size(host: &mut Host, dpi: u32, room: (i32, i32)) -> (i32, i32) {
    // (The words alone say how wide it is: the buttons go to the right edge.)
    let tree = host.tree.clone();
    host.tree.nodes.truncate(1);
    host.place(Rect { x: 0, y: 0, w: ANY, h: ANY }, dpi);
    let wide = host.tree.nodes[0].rect.w;
    host.tree = tree;
    let style = host.style();
    let (least, most) = (style.px(LEAST), style.px(MOST * style.text));
    let w = (wide + 2 * style.px(MARGIN)).clamp(least, most.max(least)).min(room.0.max(1));
    host.place(Rect { x: 0, y: 0, w, h: ANY - 1 }, dpi);
    let h = host.tree.height.min(room.1.max(1));
    host.place(Rect { x: 0, y: 0, w, h }, dpi);
    (w, h)
}

impl Message {
    fn press(&mut self, id: Id) {
        if self.pressed.is_none() {
            self.pressed = Some(id);
            self.win.close();
        }
    }

    fn key(&mut self, key: Key) -> bool {
        match key {
            // (No button: no answer.)
            Key::Escape => self.press(WORDS),
            Key::Enter => self.press(self.host.tree.focus.filter(|f| [FIRST, SECOND].contains(f)).unwrap_or(FIRST)),
            Key::Char('y' | 'Y') if self.two => self.press(FIRST),
            Key::Char('n' | 'N') if self.two => self.press(SECOND),
            _ => return false,
        }
        true
    }

    fn settle(&mut self) {
        self.host.settle();
        for part in self.host.stale() {
            self.win.invalidate(Some(part));
        }
        match self.host.due() {
            Some(at) => {
                let ms = at.saturating_duration_since(Instant::now()).as_secs_f64() * 1e3;
                self.win.timer(TIMER, ms.ceil().max(1.0) as u32);
            }
            None => self.win.stop_timer(TIMER),
        }
    }
}

impl Second for Message {
    fn draw(&mut self, buf: &mut BackBuffer, part: Rect) {
        self.host.place(Rect { x: 0, y: 0, w: buf.w, h: buf.h }, self.win.dpi());
        self.host.stale();
        self.host.draw(buf, part);
    }

    fn hear(&mut self, event: Event) {
        match event {
            Event::Closed => {
                let answer = match self.pressed {
                    Some(FIRST) if self.two => Answer::Yes,
                    Some(SECOND) => Answer::No,
                    _ => Answer::Cancelled,
                };
                return self.to.say(Outcome::Said(answer));
            }
            Event::Pointer { x, y, .. } => self.at = (x, y),
            // (Still held from what the box is about: that is no answer.)
            Event::Key { key: Key::Enter | Key::Escape, repeat: true, .. } => return,
            Event::Key { key, mods, repeat: false } if !mods.ctrl && self.key(key) => return,
            _ => {}
        }
        if self.pressed.is_none() {
            for change in self.host.hear(event, Instant::now(), self.win).unwrap_or_default() {
                if let Change::Pressed(id) = change {
                    self.press(id);
                }
            }
        }
        self.settle();
    }

    fn cursor(&self) -> Cursor {
        self.host.cursor(self.at.0, self.at.1).unwrap_or_default()
    }
}
