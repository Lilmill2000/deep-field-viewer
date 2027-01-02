//! The settings, a box over the window: whether enlarged pictures are smooth (`[view]
//! smooth` in window.ini), and on Windows whose small pictures of files the Explorer
//! shows: that is done by `cmd_thumbnails`, as the setup does it; window.ini knows nothing
//! of it. Opened by Ctrl+comma, and from the window's own menu on Windows or the menu bar
//! on macOS.

use std::cell::RefCell;
use std::rc::Rc;

use super::dialog::Dialog;
use super::slot::{Desk, News, Shown, Told, Tool};
use super::words;
use crate::cmd_thumbnails::{self, No};
use crate::viewer::os::{Ask, Buttons};
use crate::viewer::render::{BackBuffer, Rect};
use crate::viewer::ui::host::Host;
use crate::viewer::ui::style::Role;
use crate::viewer::ui::{Change, Control, Id, Node, Tree};
use crate::viewer::words::APP_NAME;
use crate::words::no_thumbnails;

pub const MISSING: Id = 0;
pub const ALL: Id = 1;
pub const NOTE: Id = 2;
pub const ROOM: Id = 3;
pub const SAVE: Id = 4;
pub const CANCEL: Id = 5;
pub const SMOOTH: Id = 6;

/// Switch to one of `args::THUMBNAILS`; why not, if it couldn't be done.
type Switch = fn(&str) -> Result<(), No>;

pub struct Settings {
    dialog: Rc<RefCell<Dialog>>,
    /// What it was when the box was opened.
    smooth: bool,
    was: &'static str,
    switch: Switch,
    /// It is being switched: then the tool goes.
    leaving: bool,
}

/// What is switched on of the thumbnails.
fn on(now: Option<&Result<&'static str, No>>) -> &'static str {
    match now {
        Some(Ok(word) | Err(No::Gone(word))) => word,
        _ => "off",
    }
}

/// The box. `smooth`: enlarged pictures are; `now`: what is switched on of the thumbnails,
/// or why nothing can be; None: this is not Windows, they are not asked about.
pub fn dialog(smooth: bool, now: Option<&Result<&'static str, No>>, host: impl FnOnce(Tree) -> Host) -> Dialog {
    let beside = |n: Node| Node { beside: true, ..n };
    let grow = |n: Node| Node { grow: true, ..n };
    let gone = matches!(now, Some(Err(No::Gone(_))));
    let (word, can) = (on(now), gone || matches!(now, Some(Ok(_))));
    let note = now.and_then(|n| n.as_ref().err()).map_or(words::THUMBNAILS_NOTE.into(), no_thumbnails);
    let mut tree = Tree {
        nodes: vec![
            Node::new(SMOOTH, Control::Tick { on: smooth }, words::SMOOTH_PICTURES),
            Node { enabled: can && word != "all", ..Node::new(MISSING, Control::Tick { on: word != "off" }, words::THUMBNAILS_MISSING) },
            Node { enabled: can && (!gone || word == "all"), ..Node::new(ALL, Control::Tick { on: word == "all" }, words::THUMBNAILS_ALL) },
            Node { role: Role::Dim, ..grow(Node::new(NOTE, Control::Label, &note)) },
            grow(Node::new(ROOM, Control::Label, "")),
            beside(Node::new(SAVE, Control::Button, words::OK)),
            beside(Node::new(CANCEL, Control::Button, words::CANCEL)),
        ],
        ..Tree::default()
    };
    if now.is_none() {
        tree.nodes.retain(|n| ![MISSING, ALL, NOTE].contains(&n.id));
    }
    Dialog::new(words::SETTINGS.into(), host(tree), SAVE, CANCEL, SMOOTH, if gone { follow_off } else { follow })
}

/// Without the DLL there is only "off" to go to.
fn follow_off(tree: &mut Tree, change: Change) {
    if let Change::Ticked(ALL, all) = change {
        if let Some(n) = tree.node_mut(MISSING) {
            n.control = Control::Tick { on: all };
        }
    }
}

/// All are the missing ones, too.
fn follow(tree: &mut Tree, change: Change) {
    if let Change::Ticked(ALL, all) = change {
        if let Some(n) = tree.node_mut(MISSING) {
            (n.enabled, n.control) = (!all, Control::Tick { on: true });
        }
    }
}

fn ticked(tree: &Tree, id: Id) -> bool {
    tree.node(id).is_some_and(|n| n.control == Control::Tick { on: true })
}

/// What the ticks say: one of `args::THUMBNAILS`.
pub fn chosen(tree: &Tree) -> &'static str {
    if ticked(tree, ALL) {
        "all"
    } else if ticked(tree, MISSING) {
        "missing"
    } else {
        "off"
    }
}

impl Settings {
    pub fn new(smooth: bool) -> Settings {
        Settings::with(smooth, cfg!(windows).then(cmd_thumbnails::state), |word| cmd_thumbnails::switch(word, false).map(drop), Host::new)
    }

    pub fn with(smooth: bool, now: Option<Result<&'static str, No>>, switch: Switch, host: fn(Tree) -> Host) -> Settings {
        Settings { dialog: Rc::new(RefCell::new(dialog(smooth, now.as_ref(), host))), smooth, was: on(now.as_ref()), switch, leaving: false }
    }

    #[cfg(test)]
    pub fn dialog(&self) -> Rc<RefCell<Dialog>> {
        self.dialog.clone()
    }

    /// The box has gone, if it has.
    fn ended(&mut self, desk: &mut Desk) {
        let ended = self.dialog.borrow().ended();
        let (Some(button), false) = (ended, self.leaving) else { return };
        self.leaving = true;
        let (word, smooth) = (chosen(self.dialog.borrow().tree()), ticked(self.dialog.borrow().tree(), SMOOTH));
        if button == Some(SAVE) && smooth != self.smooth {
            desk.smooth_pictures(smooth);
        }
        if button == Some(SAVE) && word != self.was {
            // (A fraction of a second; nothing is held meanwhile.)
            let (switch, word) = (self.switch, word.to_string());
            desk.outside(Box::new(move |win| {
                if let Err(no) = switch(&word) {
                    crate::viewer::os::ask(win, &Ask::Message { title: APP_NAME.into(), text: no_thumbnails(&no), buttons: Buttons::Ok, error: true });
                }
                Told::Done(true)
            }));
        }
        desk.close();
    }
}

impl Tool for Settings {
    fn draws(&self) -> bool {
        false
    }

    fn draw(&mut self, _: &mut BackBuffer, _: Rect, _: &Shown) {}

    fn news(&mut self, news: News, desk: &mut Desk) {
        if news == News::Picture && self.dialog.borrow().ended().is_none() && self.dialog.borrow().over().is_none() {
            desk.outside(Dialog::open(&self.dialog));
        }
    }

    fn told(&mut self, told: Told, desk: &mut Desk) {
        if let Told::Window(win) = told {
            self.dialog.borrow_mut().shown(win);
            self.ended(desk);
        }
    }

    fn tick(&mut self, desk: &mut Desk) {
        self.ended(desk);
    }
}

impl Drop for Settings {
    fn drop(&mut self) {
        self.dialog.borrow().close();
    }
}

#[cfg(test)]
pub(in crate::viewer) mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::viewer::app_start::Viewer;
    use crate::viewer::os::{Event, Key, Mods, Pointer, Win};
    use crate::viewer::tools::slot::Took;
    use crate::viewer::ui::boxfont::BoxFont;
    use crate::viewer::ui::style::Style;

    static ASKED: Mutex<Vec<String>> = Mutex::new(Vec::new());

    fn boxes(tree: Tree) -> Host {
        Host::with(tree, Style::dark(96), |s| Box::new(BoxFont::new(s)))
    }

    /// The box over a viewer without a picture, `clicks` in it, then `key`: what was asked for.
    fn after(now: Result<&'static str, No>, clicks: &[Id], key: Key) -> Vec<String> {
        let v = Viewer::open(None, (900, 641));
        in_box(&v, true, Some(now), clicks, key)
    }

    /// The same over `v`.
    pub fn in_box(v: &Viewer, smooth: bool, now: Option<Result<&'static str, No>>, clicks: &[Id], key: Key) -> Vec<String> {
        ASKED.lock().unwrap().clear();
        v.until("the steps after the first frame", |a| a.after_first_done);
        let note = |word: &str| {
            ASKED.lock().unwrap().push(word.into());
            Ok(())
        };
        let tool = Settings::with(smooth, now, note, boxes);
        let dialog = tool.dialog();
        v.app(|a| a.open_tool(Box::new(tool)));
        v.win.post(crate::viewer::os::Msg::Tool);
        v.until("the box", |_| dialog.borrow().window() != Win::default());
        let win = dialog.borrow().window();
        for id in clicks {
            let r = dialog.borrow().tree().node(*id).unwrap().rect;
            for what in [Pointer::Press, Pointer::Release] {
                win.hear(Event::Pointer { what, x: r.x + 5, y: r.y + r.h / 2, mods: Mods::default() });
            }
        }
        win.hear(Event::Key { key, mods: Mods::default(), repeat: false });
        v.until("it has gone", |a| !a.tools.any());
        let asked = ASKED.lock().unwrap().clone();
        asked
    }

    #[test]
    fn what_is_switched() {
        for (now, clicks, key, asked) in [
            ("off", &[][..], Key::Enter, None),
            ("off", &[MISSING], Key::Enter, Some("missing")),
            ("off", &[ALL], Key::Enter, Some("all")),
            ("off", &[ALL], Key::Escape, None),
            ("off", &[ALL, CANCEL], Key::Enter, None),
            ("missing", &[MISSING], Key::Enter, Some("off")),
            ("missing", &[ALL], Key::Enter, Some("all")),
            ("missing", &[], Key::Enter, None),
            // (All includes the others, whose tick is held.)
            ("all", &[MISSING], Key::Enter, None),
            ("all", &[ALL], Key::Enter, Some("missing")),
            ("all", &[ALL, MISSING], Key::Enter, Some("off")),
        ] {
            assert_eq!(after(Ok(now), clicks, key), asked.into_iter().map(String::from).collect::<Vec<_>>(), "{now} {clicks:?} {key:?}");
        }
        for no in [No::Dll, No::Everybody] {
            let words = no_thumbnails(&no);
            let d = dialog(true, Some(&Err(no.clone())), boxes);
            assert!(d.tree().node(NOTE).unwrap().words == words && [MISSING, ALL].iter().all(|id| !d.tree().node(*id).unwrap().enabled));
            assert!(after(Err(no), &[MISSING, ALL], Key::Enter).is_empty());
        }
    }

    /// The DLL is gone while something is switched on: it can be switched off, and nothing else.
    #[test]
    fn the_dll_is_gone() {
        for (was, clicks, asked) in [
            ("missing", &[MISSING][..], Some("off")),
            ("missing", &[ALL], None),
            ("all", &[ALL], Some("off")),
            ("all", &[MISSING], None),
            ("all", &[ALL, MISSING], Some("off")),
            ("all", &[ALL, ALL], None),
            ("all", &[], None),
        ] {
            let now = || Err(No::Gone(was));
            assert_eq!(after(now(), clicks, Key::Enter), asked.into_iter().map(String::from).collect::<Vec<_>>(), "{was} {clicks:?}");
            let d = dialog(true, Some(&now()), boxes);
            let note = &d.tree().node(NOTE).unwrap().words;
            assert!(chosen(d.tree()) == was && note.contains("run the setup again") && !note.contains("zip"), "{note}");
        }
    }

    /// It takes no key and no click from the viewer under it.
    #[test]
    fn it_stands_aside() {
        let (mut s, shown) = (Settings::with(true, Some(Ok("off")), |_| Ok(()), boxes), Shown::default());
        let desk = &mut Desk::of_test(shown);
        assert!(!s.draws() && !s.busy() && s.panel().is_none() && s.key(Key::Enter, Mods::default(), false, desk) == Took::No);
    }
}
