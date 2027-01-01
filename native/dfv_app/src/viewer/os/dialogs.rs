//! The questions on Linux (the desktop's portal: `dialogs/portal.rs`) and macOS
//! (AppKit's panels: `dialogs/panels.rs`), and the message boxes there.
//!
//! **Nothing waits here.** On Windows a dialog runs the window's messages while it
//! is open. winit's loop can't be run from inside a call of its own, and all that
//! asks is in one: a viewer that waited for the user's answer would draw nothing
//! and, on Wayland, be called hung. So `ask` opens the dialog and says
//! `Answer::Later`. When it is over the window gets `Msg::Tool`, and `answer` has
//! what came of it (`viewer::asked` keeps the viewer's side). On Linux a thread
//! asks the portal, for as long as the question is open; a Mac's panels are sheets
//! of the window and tell it themselves.
//!
//! **No program that may be missing.** A desktop without a portal, a portal
//! without a file dialog, one that doesn't answer or dies: the user is told so in a
//! box, with the way round it. The boxes are the viewer's own (`dialogs/boxes.rs`):
//! the portal has none, and another toolkit's would be one more thing to be
//! missing. rfd would start `zenity` for all of that.

use std::cell::{Cell, RefCell};
use std::ffi::OsStr;
use std::mem::ManuallyDrop;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use super::{Answer, Ask, Buttons, Filter, Msg, Win};
use crate::viewer::words::APP_NAME;

mod boxes;
#[cfg(target_os = "linux")]
pub mod bus;
#[cfg(all(test, target_os = "linux"))]
pub mod desktop;
#[cfg(target_os = "linux")]
mod foreign;
#[cfg(target_os = "macos")]
pub mod panels;
#[cfg(target_os = "linux")]
mod portal;
#[cfg(all(test, target_os = "linux"))]
mod tests;

/// The viewer's window as the system knows it, for a dialog to stand over
/// (`Win::owner`, asked on the window's thread, good for as long as it is open).
#[allow(dead_code)] // (each system has its own; the tests have none)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Owner {
    /// It has none, or it can't be said: the dialog stands alone.
    None,
    #[cfg(target_os = "linux")]
    X11(u32),
    /// Its `wl_display` and its `wl_surface`.
    #[cfg(target_os = "linux")]
    Wayland { display: *mut std::ffi::c_void, surface: *mut std::ffi::c_void },
    /// Its `NSView`.
    #[cfg(target_os = "macos")]
    AppKit(*mut std::ffi::c_void),
}

/// What came of a dialog or a box.
pub enum Outcome {
    Said(Answer),
    /// There was no dialog: what the user is told instead.
    Failed(String),
}

type Slot = Arc<Mutex<Option<Outcome>>>;

/// For whoever asks: says once what came of it. (Dropped without that, by a
/// thread that broke, it says so.)
pub struct Tell {
    win: Win,
    slot: Slot,
    said: Cell<bool>,
}

impl Tell {
    fn new(win: Win) -> (Tell, Slot) {
        let slot = Slot::default();
        (Tell { win, slot: slot.clone(), said: Cell::new(false) }, slot)
    }

    pub fn say(&self, outcome: Outcome) {
        if !self.said.replace(true) {
            *lock(&self.slot) = Some(outcome);
            self.win.post(Msg::Tool);
        }
    }
}

impl Drop for Tell {
    fn drop(&mut self) {
        self.say(Outcome::Failed(BROKE.into()));
    }
}

fn lock(slot: &Slot) -> MutexGuard<'_, Option<Outcome>> {
    slot.lock().unwrap_or_else(|p| p.into_inner())
}

/// What a question is at.
enum Stage {
    Asked,
    /// A file is there already, under the name that the ending made of it.
    Replace(PathBuf, usize),
    /// The user is told that there was no dialog.
    Told,
}

/// Takes a dialog away.
type End = Box<dyn FnOnce()>;

struct Open {
    win: Win,
    question: Ask,
    stage: Stage,
    slot: Slot,
    end: Option<End>,
}

thread_local! {
    /// The question that is open. (There is one at a time: `viewer::asked`. Nothing is
    /// taken away with the thread: what `end` needs, the connection to the desktop, may
    /// have gone by then, and the desktop closes what a program leaves open.)
    static OPEN: ManuallyDrop<RefCell<Option<Open>>> = const { ManuallyDrop::new(RefCell::new(None)) };
}

#[cfg(test)]
thread_local! {
    /// The words of this thread's last box, and its window.
    pub static BOX: RefCell<(String, Win)> = const { RefCell::new((String::new(), Win(0))) };
}

/// Ask over the window `win`. `Later`: `answer` will say.
pub fn ask(win: Win, question: &Ask) -> Answer {
    if OPEN.with(|o| o.borrow().is_some()) {
        return Answer::Cancelled;
    }
    next(win, question.clone(), Stage::Asked).unwrap_or(Answer::Later)
}

/// A file dialog of the system's is open over `win`, or about to be: not a box of
/// the viewer's, which may also have taken a dialog's place.
pub fn file_dialog(win: Win) -> bool {
    let is = |o: &Open| o.win == win && matches!(o.stage, Stage::Asked) && !matches!(o.question, Ask::Message { .. });
    OPEN.with(|o| o.borrow().as_ref().is_some_and(is))
}

/// What the question's answer is, once: asked when `win` was told something.
/// None: it is still open, or there is none.
pub fn answer(win: Win) -> Option<Answer> {
    let (outcome, open) = OPEN.with(|o| {
        let mut o = o.borrow_mut();
        let outcome = o.as_ref().filter(|o| o.win == win).and_then(|o| lock(&o.slot).take())?;
        Some((outcome, o.take()?))
    })?;
    // (Whatever it held is let go; there is nothing left to take away.)
    let Open { question, stage, .. } = open;
    match (stage, outcome) {
        (Stage::Asked, Outcome::Failed(why)) => tell(win, question, why),
        (Stage::Asked, Outcome::Said(Answer::File { path, filter })) => match ending(&question, &path, filter) {
            // The dialog has asked about the name that was typed, not about this one.
            Some(whole) if std::fs::symlink_metadata(&whole).is_ok() => next(win, question, Stage::Replace(whole, filter)),
            Some(path) => Some(Answer::File { path, filter }),
            None => Some(Answer::File { path, filter }),
        },
        (Stage::Asked, Outcome::Said(answer)) => Some(answer),
        (Stage::Replace(path, filter), Outcome::Said(Answer::Yes)) => Some(Answer::File { path, filter }),
        (Stage::Replace(path, filter), Outcome::Said(Answer::No)) => {
            // Another name, then.
            let Ask::Save { title, filters, .. } = question else { return Some(Answer::Cancelled) };
            next(win, Ask::Save { title, start: path, filters, chosen: filter }, Stage::Asked)
        }
        (Stage::Replace(..) | Stage::Told, _) => Some(Answer::Cancelled),
    }
}

/// The user doesn't want to answer any more: the dialog goes, and `answer` says
/// `Cancelled` as soon as the window is told.
pub fn give_up(win: Win) {
    let end = OPEN.with(|o| {
        let mut o = o.borrow_mut();
        let open = o.as_mut().filter(|o| o.win == win)?;
        open.stage = Stage::Asked;
        open.slot = Arc::new(Mutex::new(Some(Outcome::Said(Answer::Cancelled))));
        open.end.take()
    });
    if let Some(end) = end {
        end();
    }
    win.post(Msg::Tool);
}

/// Open what `stage` needs. An answer at once: there could be nothing.
fn next(win: Win, question: Ask, stage: Stage) -> Option<Answer> {
    let (to, slot) = Tell::new(win);
    let begun = match (&stage, &question) {
        (Stage::Replace(path, _), _) => {
            let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            message(win, APP_NAME, &replace(&name), Buttons::YesNo, to)
        }
        (_, Ask::Message { title, text, buttons, .. }) => message(win, title, text, *buttons, to),
        _ => file(win, &question, to),
    };
    match begun {
        Ok(end) => opened(Open { win, question, stage, slot, end: Some(end) }),
        Err(None) => Some(Answer::Cancelled),
        Err(Some(why)) => tell(win, question, why),
    }
}

/// There was no file dialog: say why and what else can be done.
fn tell(win: Win, question: Ask, why: String) -> Option<Answer> {
    let way = if matches!(question, Ask::Folder { .. } | Ask::Save { .. }) { SAVE_WITHOUT } else { OPEN_WITHOUT };
    // (The program's file has another name in the packages.)
    let way = way.replace("dfv_app", &crate::words::program());
    let (to, slot) = Tell::new(win);
    match message(win, APP_NAME, &format!("{why}\n\n{way}"), Buttons::Ok, to) {
        Ok(end) => opened(Open { win, question, stage: Stage::Told, slot, end: Some(end) }),
        Err(_) => Some(Answer::Cancelled),
    }
}

fn opened(open: Open) -> Option<Answer> {
    OPEN.with(|o| *o.borrow_mut() = Some(open));
    None
}

/// `path` with the ending of its filter, when it has none, or still the one it was
/// offered with although another filter was picked: Windows' dialog changes it then,
/// and KDE's; GTK's only says which it was. (A Mac's changes it, or has asked about
/// it.) None: it stays as it is.
fn ending(question: &Ask, path: &Path, filter: usize) -> Option<PathBuf> {
    let Ask::Save { filters, chosen, .. } = question else { return None };
    let picked = filters.get(filter)?;
    let ext = picked.patterns.first()?.strip_prefix('*').filter(|e| is_ending(e))?;
    let name = path.file_name()?;
    let stem = if path.extension().is_none() {
        name
    } else if cfg!(target_os = "linux") && filter != *chosen && its_ending(picked, name).is_none() {
        let n = its_ending(filters.get(*chosen)?, name)?;
        OsStr::from_bytes(&name.as_bytes()[..name.len() - n])
    } else {
        return None;
    };
    let mut name = stem.to_os_string();
    name.push(ext);
    Some(path.with_file_name(name))
}

/// (What a pattern has behind its `*`.)
fn is_ending(text: &str) -> bool {
    text.starts_with('.') && !text.contains(['*', '?'])
}

/// How long the ending is that `name` has of this filter's.
fn its_ending(filter: &Filter, name: &OsStr) -> Option<usize> {
    let all = filter.patterns.iter().filter_map(|p| p.strip_prefix('*')).filter(|e| is_ending(e));
    let has = |e: &&str| name.len() > e.len() && name.as_bytes()[name.len() - e.len()..].eq_ignore_ascii_case(e.as_bytes());
    all.filter(has).map(str::len).max()
}

/// These dialogs show a filter's words on a line that doesn't break: without its
/// patterns when they are many ("Images (*.tif *.tiff ...").
fn short(label: &str) -> String {
    let long = label.chars().count() > 60;
    label.split_once(" (").filter(|_| long).map_or(label, |(words, _)| words).into()
}

/// A box with words and one button or two. When there can be no window for it,
/// the words go to whoever started the program (`Err`).
fn message(win: Win, title: &str, text: &str, buttons: Buttons, to: Tell) -> Result<End, Option<String>> {
    #[cfg(target_os = "macos")]
    let to = match panels::message(win.owner(), title, text, buttons, to) {
        Ok(end) => return Ok(end),
        Err(to) => to,
    };
    boxes::show(win, title, text, buttons, to).ok_or_else(|| {
        crate::tell(text);
        None
    })
}

/// The system's file dialog. `Err`: why there is none.
#[cfg(target_os = "macos")]
fn file(win: Win, question: &Ask, to: Tell) -> Result<End, Option<String>> {
    panels::file(win.owner(), question, to).map_err(|_| Some(NONE_GIVEN.into()))
}

#[cfg(target_os = "linux")]
fn file(win: Win, question: &Ask, to: Tell) -> Result<End, Option<String>> {
    use std::os::unix::net::UnixStream;
    let (stop, stopped) = UnixStream::pair().map_err(|e| Some(cannot(&dfv_engine::sys::words(&e))))?;
    // The window's name for the portal, on Wayland good for as long as `known` is kept.
    let (parent, known) = match win.owner() {
        Owner::None => (String::new(), None),
        Owner::X11(id) => (format!("x11:{id:x}"), None),
        // SAFETY: the window is open, and this is its thread.
        Owner::Wayland { display, surface } => match unsafe { foreign::export(display, surface) } {
            Some(known) => (format!("wayland:{}", known.name), Some(known)),
            None => (String::new(), None),
        },
    };
    let (at, question, limits) = (bus::addresses(), question.clone(), limits());
    let asks = move || {
        let said = portal::choose(&at, &question, &parent, stopped, limits);
        to.say(match said {
            Ok(answer) => Outcome::Said(answer),
            Err(bus::Why::GivenUp) => Outcome::Said(Answer::Cancelled),
            Err(why) => Outcome::Failed(why_not(&why)),
        });
    };
    match std::thread::Builder::new().name("dfv-ask".into()).spawn(asks) {
        Ok(_) => Ok(Box::new(move || drop((stop, known)))),
        Err(e) => Err(Some(cannot(&dfv_engine::sys::words(&e)))),
    }
}

#[cfg(all(target_os = "linux", not(test)))]
fn limits() -> portal::Limits {
    portal::Limits::default()
}
#[cfg(all(target_os = "linux", test))]
fn limits() -> portal::Limits {
    tests::LIMITS.get().unwrap_or_default()
}

// ------------------------------------------------------------------ the words

/// The name typed got an ending, or another one, and is a file's now.
fn replace(name: &str) -> String {
    format!("{name} already exists.\nDo you want to replace it?")
}

fn cannot(why: &str) -> String {
    format!("The system's file dialog can't be opened: {why}.")
}

const BROKE: &str = "The system's file dialog can't be opened: the program made a mistake.";
#[cfg(target_os = "macos")]
const NONE_GIVEN: &str = "The system's file dialog can't be opened: macOS gives none for this window.";
const OPEN_WITHOUT: &str =
    "Drop a picture on this window instead, or name it when you start the program:\ndfv_app picture.jpg";
const SAVE_WITHOUT: &str = "A picture can be saved on the command line instead:\ndfv_app convert picture.jpg picture.png";

#[cfg(target_os = "linux")]
fn why_not(why: &bus::Why) -> String {
    use bus::Why;
    match why {
        Why::NoBus => cannot("this desktop has no session bus (D-Bus), over which it is asked for"),
        Why::Nobody => cannot("this desktop has none to offer. The package xdg-desktop-portal brings it, with the one for your desktop (xdg-desktop-portal-gtk, -gnome, -kde and others)"),
        Why::Silent => cannot("the desktop doesn't answer"),
        Why::Refused(words) => cannot(words.trim_end_matches('.')),
        Why::Gone => "The system's file dialog has gone: the part of the desktop that shows it has ended.".into(),
        Why::Rubbish => "The system's file dialog gave an answer that can't be read.".into(),
        Why::GivenUp => String::new(),
    }
}
