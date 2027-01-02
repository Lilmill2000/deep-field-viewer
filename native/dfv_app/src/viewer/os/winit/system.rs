//! What macOS asks of the viewer beside its window's events (`mac::Heard`).
//!
//! It is asked while winit's loop is between two events, or within one that a call of ours
//! made: so it only waits here (`ASKED`), and the loop does it as its next thing,
//! before the size or the picture that comes with it. Files can come before there is
//! a window: the first of them is then the picture it opens with. `Quit` alone is
//! answered at once.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::PathBuf;

use super::super::mac::{self, Heard};
use super::super::{Key, Mods};
use super::events::{self, FIRST};
use super::window::{self, state, wins, with_loop};
use crate::viewer::{app_events, asked, with_app};

thread_local! {
    static ASKED: RefCell<VecDeque<Heard>> = const { RefCell::new(VecDeque::new()) };
}

/// The menu bar, and an ear for all of this. (winit's loop has been made, and doesn't run yet.)
pub(super) fn begin() {
    mac::start(hears);
}

fn hears(what: Heard) -> bool {
    if what == Heard::Quit {
        return quit();
    }
    ASKED.with_borrow_mut(|a| a.push_back(what));
    window::wake();
    true
}

/// The file the program was started with from Finder, if there is one: asked once,
/// before the window is made.
pub(super) fn first_file() -> Option<PathBuf> {
    ASKED.with_borrow_mut(|a| {
        let at = a.iter().position(|h| matches!(h, Heard::Files(_)))?;
        match a.remove(at) {
            // (The first, as of files dropped.)
            Some(Heard::Files(files)) => files.into_iter().next(),
            _ => None,
        }
    })
}

/// Do what was asked. False: nothing was, or it has to wait.
pub(super) fn turn() -> bool {
    // Under a dialog of ours nothing is opened, nor while a file is saved or the save panel is
    // up: a file waits until that is over. (Each ends with a message, and the loop asks here
    // again after it.)
    let Some(disabled) = state(FIRST, |s| s.disabled) else { return false };
    let given = ASKED.with_borrow(|a| a.iter().any(|h| matches!(h, Heard::Files(_))));
    let opens = given && !disabled && asked::may_open(FIRST);
    let next = ASKED.with_borrow_mut(|a| {
        if disabled {
            a.retain(|h| !matches!(h, Heard::Open | Heard::SaveAs | Heard::Settings));
        }
        let at = a.iter().position(|h| match h {
            Heard::Files(_) => opens,
            Heard::Full { .. } | Heard::Away { .. } => true,
            _ => !disabled,
        })?;
        a.remove(at)
    });
    match next {
        None => return false,
        Some(Heard::Files(files)) => {
            seen();
            app_events::dropped(files);
        }
        // The same as by the keys on other systems: there the menu has them first.
        Some(Heard::Open) => press('o'),
        Some(Heard::SaveAs) => press('s'),
        Some(Heard::Settings) => press(','),
        Some(Heard::Full { window, on, there }) => {
            #[cfg(not(test))]
            super::probe_mac::told(format!("{} {}", if there { "is" } else { "goes" }, if on { "in" } else { "out" }));
            if window::ns_window(FIRST) == Some(window) {
                window::full_told(FIRST, on, there);
            }
        }
        Some(Heard::Away { there }) => window::look(FIRST, Some(there)),
        Some(Heard::Quit) => {}
    }
    true
}

fn press(letter: char) {
    seen();
    app_events::key(FIRST, Key::Char(letter), Mods { ctrl: true, shift: false }, false);
}

/// Out of the Dock, if it is there. (The program itself comes to the front by whoever asked.)
fn seen() {
    if let Some(w) = window::window(FIRST).filter(|w| w.is_minimized() == Some(true)) {
        w.set_minimized(false);
        window::look(FIRST, Some(false));
    }
}

/// Whether the program may end now: as if the window were closed. If that lets it, all has
/// been put away when this returns, for AppKit ends the process then and `run` goes no
/// further. If not (a save asks what is to become of it), the program ends by itself
/// once the window has gone.
fn quit() -> bool {
    if with_loop(|_| ()).is_some() || !wins().is_empty() && with_app(|_| ()).is_none() {
        // (In the middle of something: after it.)
        FIRST.close();
        return false;
    }
    if state(FIRST, |s| s.disabled) == Some(true) {
        window::dialog_first(FIRST);
        return false;
    }
    if !wins().is_empty() {
        events::close(FIRST);
        if !wins().is_empty() {
            window::wake();
            return false;
        }
    }
    events::end();
    true
}
