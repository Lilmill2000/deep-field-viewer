//! Test mode only (`DFV_TEST=1`, `testctl.rs`): what a test on a machine
//! nobody sits at can't do from outside, or not on every system: press a key,
//! ask for a size, count the pictures shown, and open a second window that
//! shows a known picture and writes down what it hears.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc::channel;

use super::super::{Cursor, Event, Key, Mods, Pointer, Second};
use super::events;
use super::window::{self, state, Win};
use crate::json;
use crate::viewer::render::{BackBuffer, Rect};
use crate::viewer::testctl::Value;
use crate::viewer::{app_events, chrome};

/// The answer to one request, `get` its values: called on the pipe's thread.
pub fn ask(win: Win, op: &str, get: impl Fn(&str) -> Option<Value>) -> String {
    let number = |k: &str| match get(k) {
        Some(Value::Num(n)) => n as i32,
        _ => 0,
    };
    let on = |k: &str| get(k) == Some(Value::Bool(true));
    let text = |k: &str| match get(k) {
        Some(Value::Str(s)) => s,
        _ => String::new(),
    };
    let (op, what, text, size) = (op.to_string(), text("do"), text("text"), (number("w"), number("h")));
    let (key, mods, repeat) = (key(&text), Mods { shift: on("shift"), ctrl: on("ctrl") }, on("repeat"));
    let (tell, told) = channel();
    win.on_its_thread(move || {
        let done = match (op.as_str(), what.as_str()) {
            ("key", _) => key.map(|k| app_events::key(win, k, mods, repeat).to_string()),
            ("resize", _) => {
                events::ask_size(win, (size.0.max(1), size.1.max(1)));
                Some("true".into())
            }
            // (And whether the system has it in full screen, whatever the viewer has asked for.)
            ("pictures", _) => {
                let full = window::is_full(win) == Some(true);
                state(win, |s| s.pictures).map(|(n, at)| format!("[{n},{at:.6},{full}]"))
            }
            ("second", "open" | "dialog") => {
                let inside = Rc::new(RefCell::new(Probe::new(win)));
                let made = if what == "open" { win.second("Second", size, inside) } else { win.dialog("Second", size, inside) };
                made.map(|w| {
                    PROBE.set(Some(w));
                    w.0.to_string()
                })
            }
            ("second", "close") => PROBE.take().map(|w| {
                w.close();
                "true".into()
            }),
            ("second", "copy") => Some(win.set_clipboard(&text).to_string()),
            ("second", _) => Some(heard()),
            #[cfg(target_os = "macos")]
            ("mac", _) => super::probe_mac::ask(win, &what, &text, size),
            _ => None,
        };
        let _ = tell.send(done);
    });
    match told.recv() {
        Ok(Some(v)) => format!("{{\"ok\":{v}}}"),
        _ => "{\"error\":\"not to be had\"}".into(),
    }
}

/// Its name as in `Key`, or what it types.
fn key(name: &str) -> Option<Key> {
    const NAMED: [Key; 14] = [
        Key::Enter,
        Key::Escape,
        Key::Tab,
        Key::Backspace,
        Key::Delete,
        Key::Left,
        Key::Right,
        Key::Up,
        Key::Down,
        Key::Home,
        Key::End,
        Key::PageUp,
        Key::PageDown,
        Key::F11,
    ];
    let mut chars = name.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) => Some(Key::Char(c)),
        _ => NAMED.into_iter().find(|k| format!("{k:?}") == name),
    }
}

/// Shows, at (x, y), the colour (x, y, x xor y), and white squares where the
/// button was pressed.
struct Probe {
    owner: Win,
    pressed: Vec<Rect>,
}

thread_local! {
    pub(super) static PROBE: RefCell<Option<Win>> = const { RefCell::new(None) };
    static HEARD: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// What it is and has heard since the last time.
fn heard() -> String {
    let events: Vec<String> = HEARD.take().iter().map(|e| json::str(e)).collect();
    let mut o = json::Obj::new();
    let win = PROBE.with_borrow(|p| *p).unwrap_or_default();
    let (w, h) = win.client();
    o.put("client", format!("[{w},{h}]"))
        .put("dpi", win.dpi().to_string())
        .put("front", win.is_front().to_string())
        .put("open", window::wins().contains(&win).to_string())
        .put("heard", format!("[{}]", events.join(",")));
    o.line()
}

impl Probe {
    fn new(owner: Win) -> Probe {
        HEARD.take();
        Probe { owner, pressed: Vec::new() }
    }
}

impl Second for Probe {
    fn draw(&mut self, buf: &mut BackBuffer, part: Rect) {
        HEARD.with_borrow_mut(|h| h.push(format!("Draw({}, {}, {}, {})", part.x, part.y, part.w, part.h)));
        let w = buf.w as usize;
        let px = buf.pixels();
        for y in part.y..part.y + part.h {
            for x in part.x..part.x + part.w {
                let at = (y as usize * w + x as usize) * 4;
                px[at..at + 4].copy_from_slice(&[(x ^ y) as u8, y as u8, x as u8, 255]);
            }
        }
        for r in &self.pressed {
            let whole = Rect { x: 0, y: 0, w: buf.w, h: buf.h };
            buf.fill(chrome::clip(chrome::clip(*r, part), whole), [255; 3]);
        }
    }

    fn hear(&mut self, event: Event) {
        let mut said = format!("{event:?}");
        match event {
            Event::Pointer { what: Pointer::Press, x, y, .. } => {
                let square = Rect { x: x - 4, y: y - 4, w: 9, h: 9 };
                self.pressed.push(square);
                if let Some(win) = PROBE.with_borrow(|p| *p) {
                    win.invalidate(Some(square));
                }
            }
            Event::Key { key: Key::Char('v'), mods: Mods { ctrl: true, .. }, .. } => {
                said = format!("Pasted {:?}", self.owner.clipboard());
            }
            Event::Closed => PROBE.set(None),
            _ => {}
        }
        HEARD.with_borrow_mut(|h| h.push(said));
    }

    fn cursor(&self) -> Cursor {
        Cursor::Cross
    }
}
