//! Questions whose answers come later, on the null window, whose answers the test
//! has ready. (Those of a real portal: `os/dialogs/tests.rs`.)

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use super::super::app_events::{closing, double_clicked, dropped, key, message, moved, pressed, released, wheel};
use super::super::app_start::{pictures, Viewer};
use super::super::os::{Answer, Ask, Buttons, Key, Mods, Msg};
use super::super::render::{BackBuffer, Rect};
use super::super::tools::slot::{Desk, Shown, Told, Tool};
use super::{may_open, ENDED, LINE};

const NONE: Mods = Mods { shift: false, ctrl: false };
const CTRL: Mods = Mods { shift: false, ctrl: true };

/// A tool that asks what it is given to ask, and writes down what it is told.
#[derive(Clone, Default)]
pub(in crate::viewer) struct Asks(pub Rc<RefCell<(Vec<Ask>, Vec<String>)>>);

impl Tool for Asks {
    fn draws(&self) -> bool {
        false
    }

    fn draw(&mut self, _: &mut BackBuffer, _: Rect, _: &Shown) {}

    fn tick(&mut self, desk: &mut Desk) {
        for question in std::mem::take(&mut self.0.borrow_mut().0) {
            desk.ask(question);
        }
    }

    fn told(&mut self, told: Told, _: &mut Desk) {
        self.0.borrow_mut().1.push(match told {
            Told::Answer(a) => format!("{a:?}"),
            _ => "something else".into(),
        });
    }
}

pub(in crate::viewer) fn question() -> Ask {
    Ask::Message { title: "Save".into(), text: "Really?".into(), buttons: Buttons::YesNo, error: false }
}

fn save() -> Ask {
    Ask::Save { title: "Save as".into(), start: "/tmp/a.png".into(), filters: Vec::new(), chosen: 0 }
}

/// The message the status line was last drawn with.
fn drawn(v: &Viewer) -> String {
    v.app(|a| a.chrome.msg_shown.clone())
}

fn viewer(test: &str) -> (Viewer, PathBuf) {
    let of = [("1.tif", 600, 400, [200, 30, 40]), ("2.tif", 300, 200, [20, 180, 60]), ("3.tif", 100, 100, [10, 60, 220])];
    let dir = pictures(&format!("asked-{test}"), &of);
    let v = Viewer::open(Some(dir.join("1.tif")), (900, 641));
    v.until_shown("1.tif");
    (v, dir)
}

fn quiet(v: &Viewer) {
    assert!(v.win.run(Duration::from_secs(20), || v.win.seen(|s| s.posted.is_empty() && s.invalid.is_empty())));
}

fn line(v: &Viewer) -> String {
    v.app(|a| a.chrome.texts.msg.clone())
}

fn asks_later(v: &Viewer) {
    v.win.seen(|s| s.answers.push_back(Answer::Later));
}

/// The answer comes, and the window is told.
fn comes(v: &Viewer, answer: Answer) {
    v.win.seen(|s| s.late = Some(answer));
    v.win.post(Msg::Tool);
}

fn file(path: &Path) -> Answer {
    Answer::File { path: path.into(), filter: 0 }
}

/// The open dialog: the window goes on by itself, hears nothing, and opens what
/// was chosen.
#[test]
fn a_picture_is_chosen_later() {
    let (v, dir) = viewer("later");
    let win = v.win;
    let before = line(&v);
    asks_later(&v);
    assert!(key(win, Key::Char('o'), CTRL, false));
    assert_eq!((line(&v).as_str(), v.app(|a| a.modal)), (LINE, true));
    assert_eq!(drawn(&v), LINE);
    // It is told of other things meanwhile: they are no answer.
    message(win, Msg::Tool);
    message(win, Msg::Loaded { token: 99 });
    quiet(&v);
    assert!(v.app(|a| a.modal) && may_open(win));
    // It draws. (Its picture's smaller copies may be done just then, and it draws for those too.)
    let paints = win.seen(|s| s.paints);
    win.invalidate(None);
    quiet(&v);
    assert!(win.seen(|s| s.paints) > paints);
    // Nothing the user does to the window does anything.
    let was = v.app(|a| a.view);
    assert!(!key(win, Key::Char('1'), NONE, false) && !key(win, Key::Char('o'), CTRL, false) && !key(win, Key::Escape, NONE, true));
    wheel(win, 400, 300, 120, NONE);
    pressed(win, 400, 300, true, NONE);
    moved(win, 450, 350, true, NONE);
    released(win, 450, 350, true, NONE);
    double_clicked(win, 400, 300, NONE);
    assert_eq!((v.app(|a| (a.view, a.drag.is_some())), win.seen(|s| (s.asked.len(), s.captured))), ((was, false), (1, false)));
    comes(&v, file(&dir.join("2.tif")));
    v.until_shown("2.tif");
    assert!(!v.app(|a| a.modal) && line(&v) != LINE);
    assert!(key(win, Key::Char('1'), NONE, false));

    // None is chosen: the line is as it was, and nothing is opened.
    comes(&v, Answer::Cancelled); // (nobody asked: it stays where it is)
    quiet(&v);
    win.seen(|s| s.late = None);
    let (before, token) = (if before == LINE { before } else { line(&v) }, v.app(|a| a.opener.token()));
    asks_later(&v);
    key(win, Key::Char('o'), CTRL, false);
    comes(&v, Answer::Cancelled);
    quiet(&v);
    assert_eq!((line(&v), v.app(|a| (a.modal, a.opener.token()))), (before.clone(), (false, token)));
    assert_eq!(drawn(&v), before);
    // The desktop doesn't say whether the user wanted none: a line does.
    asks_later(&v);
    key(win, Key::Char('o'), CTRL, false);
    comes(&v, Answer::Ended);
    quiet(&v);
    assert_eq!((line(&v).as_str(), v.app(|a| (a.modal, a.opener.token()))), (ENDED, (false, token)));
    assert_eq!(drawn(&v), ENDED);
    // Over the whole screen, which has no such line, a box does.
    key(win, Key::F11, NONE, false);
    asks_later(&v);
    key(win, Key::Char('o'), CTRL, false);
    let asked = win.seen(|s| s.asked.len());
    comes(&v, Answer::Ended);
    quiet(&v);
    assert!(win.seen(|s| s.asked.len() == asked + 1 && matches!(s.asked.last(), Some(Ask::Message { text, .. }) if text == ENDED)));
    key(win, Key::F11, NONE, false);
    // What another says meanwhile stays.
    asks_later(&v);
    key(win, Key::Char('o'), CTRL, false);
    v.app(|a| a.say("Something new.".into()));
    comes(&v, Answer::Cancelled);
    quiet(&v);
    assert_eq!(line(&v), "Something new.");
    v.end(dir);
}

/// The button is still held when the dialog comes: its release goes elsewhere.
#[test]
fn a_drag_ends_with_the_question() {
    let (v, dir) = viewer("drag");
    let win = v.win;
    key(win, Key::Char('1'), NONE, false);
    pressed(win, 400, 300, true, NONE);
    assert!(win.seen(|s| s.captured) && v.app(|a| a.drag.is_some()));
    asks_later(&v);
    key(win, Key::Char('o'), CTRL, false);
    assert!(!win.seen(|s| s.captured) && v.app(|a| a.drag.is_none()));
    comes(&v, Answer::Cancelled);
    quiet(&v);
    v.end(dir);
}

/// Esc gives it up, a picture dropped is the answer, and closing the window ends both.
#[test]
fn given_up() {
    let (v, dir) = viewer("given-up");
    let win = v.win;
    let open = || {
        asks_later(&v);
        key(win, Key::Char('o'), CTRL, false);
        assert!(v.app(|a| a.modal));
    };
    let up = || win.seen(|s| s.given_up);
    open();
    assert!(key(win, Key::Escape, NONE, false));
    quiet(&v);
    assert_eq!((up(), v.app(|a| a.modal)), (1, false));
    open();
    dropped(vec![dir.join("3.tif"), dir.join("2.tif")]);
    v.until_shown("3.tif");
    assert_eq!((up(), v.app(|a| a.modal)), (2, false));
    // A box with an error: a dropped picture is an answer to that, too.
    asks_later(&v);
    dropped(vec![dir.join("not there.tif")]);
    v.until("the box", |a| a.modal && a.late_boxes.is_empty());
    assert_ne!(line(&v), LINE);
    dropped(vec![dir.join("2.tif")]);
    v.until_shown("2.tif");
    open();
    assert!(!closing());
    win.run(Duration::from_secs(20), || false);
    assert!(win.seen(|s| s.closed));
    v.end(dir);
}

/// A tool's questions: each has its own answer, one after the other; what the
/// viewer has to say waits for them.
#[test]
fn a_tool_asks() {
    let (v, dir) = viewer("tool");
    let win = v.win;
    let tool = Asks::default();
    v.app(|a| a.open_tool(Box::new(tool.clone())));
    quiet(&v);
    let told = || std::mem::take(&mut tool.0.borrow_mut().1);
    let before = line(&v);
    tool.0.borrow_mut().0 = vec![question(); 3];
    asks_later(&v);
    asks_later(&v);
    win.seen(|s| s.answers.push_back(Answer::No));
    message(win, Msg::Tool);
    assert_eq!((win.seen(|s| s.asked.len()), told().len(), v.app(|a| (a.modal, a.tools.working))), (1, 0, (true, true)));
    // (Of a box the line says nothing: it is no dialog of the system's.)
    assert_eq!(line(&v), before);
    // A box of the viewer's waits, and the picture dropped is nothing. (So one from Finder,
    // which mustn't be lost, isn't given to the window before the tool has its answer.)
    assert!(!may_open(win));
    v.app(|a| a.late_boxes.push("Something is wrong.".into()));
    dropped(vec![dir.join("2.tif")]);
    message(win, Msg::AfterFirst);
    assert_eq!(win.seen(|s| (s.asked.len(), s.given_up)), (1, 0));
    comes(&v, Answer::Yes);
    v.until("the second", |_| win.seen(|s| s.asked.len()) == 2);
    assert_eq!(told(), ["Yes"]);
    // (The viewer's box comes first; it takes the second answer: `Later`.)
    assert!(win.seen(|s| matches!(&s.asked[1], Ask::Message { text, .. } if text == "Something is wrong.")));
    assert!(!v.app(|a| a.tools.working));
    // (That is no tool's question: a picture is the answer to it.)
    assert!(may_open(win));
    comes(&v, Answer::Cancelled);
    v.until("the second question", |_| win.seen(|s| s.asked.len()) == 4);
    // One answered at once, one with nothing prepared.
    assert_eq!(told(), ["No", "Cancelled"]);
    // A file dialog of its: the line says so. How that ended is the user's to know.
    tool.0.borrow_mut().0 = vec![save()];
    asks_later(&v);
    message(win, Msg::Tool);
    assert_eq!(line(&v), LINE);
    comes(&v, Answer::Ended);
    quiet(&v);
    assert_eq!((told(), line(&v).as_str()), (vec!["Cancelled".to_string()], ENDED));
    // Esc in the window, and closing it.
    tool.0.borrow_mut().0 = vec![question()];
    asks_later(&v);
    message(win, Msg::Tool);
    assert!(told().is_empty() && key(win, Key::Escape, NONE, false));
    quiet(&v);
    assert_eq!(told(), ["Cancelled"]);
    tool.0.borrow_mut().0 = vec![question()];
    asks_later(&v);
    message(win, Msg::Tool);
    win.close();
    win.run(Duration::from_secs(20), || false);
    assert_eq!((told(), win.seen(|s| s.closed)), (vec!["Cancelled".to_string()], true));
    v.end(dir);
}
