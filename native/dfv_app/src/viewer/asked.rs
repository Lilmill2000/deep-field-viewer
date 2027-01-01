//! A question that is open while the window lives on (P6-L4). On Windows a dialog
//! of the system's runs the window's messages and `os::ask` comes back with the
//! answer. On Linux and macOS nothing can wait inside a handler: there `os::ask`
//! says `Later`, and this keeps who asked until the answer is there
//! (`os::answer`, at the next `Msg::Tool`). To whoever asked it is the same: a
//! tool gets its `Told::Answer`, the viewer opens the picture chosen.
//!
//! Meanwhile the window is as one under a dialog: it draws, loads and reads ahead,
//! but hears neither pointer nor keys and asks nothing else. Only here the dialog
//! may be hidden behind it, or never come at all (a desktop that doesn't answer):
//! so the status line says that it is open, and Esc in the window gives it up. So
//! does closing the window, and a picture dropped on it, unless a tool asked. (Of a
//! box the line says nothing: it is a window of the viewer's, in front of this one.)

use std::cell::RefCell;
use std::path::PathBuf;

use super::app_events;
use super::opener::Trigger;
use super::os::{self, Answer, Win};
use super::tools::slot::Told;
use super::with_app;

/// Who gets the answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum For {
    /// Nobody: a box with words.
    Nobody,
    /// The viewer: it opens the picture.
    Open,
    Tool(u32),
}

struct Open {
    win: Win,
    who: For,
    /// The status line says `LINE`: what it said before.
    line: Option<String>,
    /// Once this is over the window is to close, and these were dropped on it.
    close: bool,
    dropped: Vec<PathBuf>,
}

thread_local! {
    static OPEN: RefCell<Option<Open>> = const { RefCell::new(None) };
}

/// (On a Mac it is a part of the window and can't be hidden.)
const LINE: &str = "The system's file dialog is open.  Esc here closes it.";
const SAYS: bool = cfg!(any(test, not(target_os = "macos")));
/// It has gone, and not by a way of which the desktop says that it was the user's.
#[cfg(any(test, target_os = "linux"))]
const ENDED: &str = "The system's file dialog ended without a file.";

/// A question of `win`'s is open.
pub(super) fn open(win: Win) -> bool {
    OPEN.with_borrow(|o| o.as_ref().is_some_and(|o| o.win == win))
}

/// `os::ask` said `Later`: the answer is for `who`. (`App::modal` stays true.)
pub(super) fn wait(win: Win, who: For) {
    // A button still held is let go: its release goes to the dialog.
    win.capture(false);
    with_app(|a| a.modal = true);
    OPEN.set(Some(Open { win, who, line: None, close: false, dropped: Vec::new() }));
    say(win);
}

/// The status line says that a file dialog is open for as long as one is: a box may
/// follow it, and it may come back after that.
fn say(win: Win) {
    let is = SAYS && os::file_dialog(win);
    let said = OPEN.with_borrow(|o| o.as_ref().is_some_and(|o| o.line.is_some()));
    if is == said {
        return;
    }
    with_app(|a| {
        let now = a.chrome.texts.msg.clone();
        let before = OPEN.with_borrow_mut(|o| o.as_mut().and_then(|o| std::mem::replace(&mut o.line, is.then(|| now.clone()))));
        if is {
            a.say(LINE.into());
        } else if now == LINE {
            a.say(before.unwrap_or_default());
        }
        a.refresh_chrome(false);
    });
}

/// Nothing of `win`'s is open, or not any more: its answer has gone to whoever
/// asked. False: it is still open.
pub(super) fn over(win: Win) -> bool {
    if !open(win) {
        return true;
    }
    let Some(answer) = os::answer(win) else {
        say(win);
        return false;
    };
    let Some(open) = OPEN.take() else { return true };
    with_app(|a| {
        if let (Some(before), true) = (open.line, a.chrome.texts.msg == LINE) {
            a.say(before);
        }
        #[cfg(any(test, target_os = "linux"))]
        let answer = if answer == Answer::Ended {
            // (The whole screen has no status line.)
            if a.full {
                a.queue_box(ENDED.into());
            } else {
                a.say(ENDED.into());
            }
            Answer::Cancelled
        } else {
            answer
        };
        a.refresh_chrome(false);
        a.modal = false;
        match (open.who, answer) {
            (For::Tool(id), answer) => a.job_done(id, Told::Answer(answer)),
            (For::Open, Answer::File { path, .. }) => a.open_path(path, Trigger::Open),
            _ => {}
        }
    });
    if open.close {
        win.close();
    } else if !open.dropped.is_empty() {
        app_events::dropped(open.dropped);
    }
    true
}

/// The user doesn't want to answer: false when nothing is open.
pub(super) fn give_up(win: Win) -> bool {
    let open = open(win);
    if open {
        os::give_up(win);
    }
    open
}

/// Files were dropped on the window: they are given back when nothing is open. Else
/// they are the answer: what is open goes first. (A tool's question stays.)
pub(super) fn dropped(files: Vec<PathBuf>) -> Option<Vec<PathBuf>> {
    let win = with_app(|a| a.win).filter(|w| open(*w));
    let Some(win) = win else { return Some(files) };
    let own = OPEN.with_borrow_mut(|o| {
        let own = o.as_mut().filter(|o| !matches!(o.who, For::Tool(_)));
        own.map(|o| o.dropped = files).is_some()
    });
    if own {
        give_up(win);
    }
    None
}

/// Whether a picture given to the program can be opened now, which is so again after a
/// message of `win`'s: no file is being saved, and no tool waits for an answer. (One given
/// all the same is dropped, as in 1.1.0. On a Mac Finder gives every file to the program
/// that runs, and it has to wait: `os/winit/system.rs`.)
#[cfg(any(test, target_os = "macos"))]
pub(super) fn may_open(win: Win) -> bool {
    let tool = OPEN.with_borrow(|o| o.as_ref().is_some_and(|o| o.win == win && matches!(o.who, For::Tool(_))));
    !tool && with_app(|a| !a.tools.busy()) == Some(true)
}

/// The window is asked to close: first the question goes, then the window is
/// asked again, for a tool may have something to say to that.
pub(super) fn closing() -> bool {
    let Some(win) = with_app(|a| a.win) else { return false };
    OPEN.with_borrow_mut(|o| o.iter_mut().filter(|o| o.win == win).for_each(|o| o.close = true));
    give_up(win)
}

/// What a tool's job came to is for later: it waits for the answer.
pub(super) fn later(win: Win, id: u32, told: &Told) -> bool {
    let later = matches!(told, Told::Answer(Answer::Later));
    if later {
        wait(win, For::Tool(id));
    }
    later
}

#[cfg(test)]
pub(super) mod tests;
