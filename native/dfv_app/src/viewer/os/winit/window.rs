//! What the viewer asks of its window, and of a second one.
//!
//! What a window is and what waits for it is in `STATES`, which any thread may
//! ask and post to; winit's window and what it shows (`OPEN`) are the viewer's
//! thread's alone. Neither is ever held while the viewer is called.
//!
//! Nothing is painted in here: `update` only says that it is urgent, and
//! `events` paints as soon as the event under way has been handled, once for
//! all that came with it. winit's loop can be asked for a window or the
//! clipboard only while it calls us: `within` keeps it at hand for that long.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::rc::Rc;
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use ::winit::cursor::CursorIcon;
use ::winit::data_transfer::{DataTransferSendBuilder, TypeHint};
use ::winit::dpi::{LogicalSize, PhysicalSize};
use ::winit::event_loop::{ActiveEventLoop, EventLoopProxy};
use ::winit::monitor::{Fullscreen, MonitorHandle};
use ::winit::raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use ::winit::window::{Theme, Window, WindowAttributes, WindowId, WindowType};

use super::super::dialogs::Owner;
use super::super::{Cursor, Msg, Second};
use super::place;
use super::shown;
use crate::viewer::render::{BackBuffer, Layout, Rect};
use crate::viewer::{app_events, chrome, placement, taskbar, trace};

/// The viewer's window: a number that any thread may keep and post to; 0
/// while there is none.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Win(pub isize);

/// What waits for a window, in the order it came.
pub(super) enum Posted {
    Msg(Msg),
    Timer(usize),
    Close,
}

/// What another thread waits for (`Win::send`).
pub(super) type Sent = (Box<dyn FnOnce() + Send>, Sender<()>);

/// What a window is.
#[derive(Default)]
pub(super) struct State {
    pub(super) id: Option<WindowId>,
    /// The client area.
    pub(super) size: place::Size,
    /// Its size before full screen.
    before: Option<(i32, i32)>,
    pub(super) dpi: u32,
    /// How winit counts its pixels.
    pub(super) scale: place::Scale,
    /// When to look whether that is right, if it is only foretold; and the time until then.
    scale_by: Option<(Instant, Duration)>,
    title: String,
    pub(super) front: bool,
    pub(super) full: bool,
    /// By when the system will have taken it into full screen or out (macOS, which takes its
    /// time for that, and does it of itself as well: `full_told`; Wayland: `full_late`).
    full_by: Option<Instant>,
    /// It has been asked for that this often, without having got there.
    full_tries: u32,
    /// Where it was, and how large, when it was last neither maximised nor in
    /// full screen; it has moved or changed since that was noted.
    pub(super) normal: Option<Rect>,
    maximised: bool,
    pub(super) shifted: bool,
    pub(super) pointer: Option<(i32, i32)>,
    pub(super) captured: bool,
    cursor: Cursor,
    pub(super) posted: VecDeque<Posted>,
    pub(super) sent: VecDeque<Sent>,
    /// The timers running: id, how often, when next.
    pub(super) timers: Vec<(usize, u32, Instant)>,
    /// The parts to be painted (None: all of it), and that the viewer waits for it.
    pub(super) invalid: Vec<Option<Rect>>,
    pub(super) urgent: bool,
    /// It is on the screen: what is painted before is lost (X11).
    pub(super) ready: bool,
    /// By when it has to be there, else it is asked for again; then after twice the time (X11).
    pub(super) shown_by: Option<(Instant, Duration)>,
    /// Nothing of it is seen, as another window covers it, or as it is minimised or on
    /// another desktop: it is painted when it is again.
    pub(super) covered: bool,
    pub(super) put_away: bool,
    /// It is in the Dock, or hidden with the whole program (macOS: `mac::is_away`).
    pub(super) in_dock: bool,
    /// AppKit hasn't said that it is there, or back: when to look again.
    look_by: Option<Instant>,
    /// The viewer has been told: its client area is (0, 0), as Windows has it for a
    /// minimised window. (By that a film rests.)
    away: bool,
    painted: bool,
    /// How many pictures it has shown, and when the last was handed over (for the tests).
    pub(super) pictures: (u32, f64),
    /// A dialog is over it: it hears neither pointer nor keys (`Win::dialog`).
    pub(super) disabled: bool,
    /// The system says when the next picture may come (Wayland); it may now,
    /// or that has been asked for, and when.
    pub(super) waits: bool,
    pub(super) free: bool,
    pub(super) asked: Option<Instant>,
}

impl State {
    pub(super) fn new(client: (i32, i32), dpi: u32, title: &str) -> State {
        State { size: place::Size::new(client), dpi, title: title.into(), invalid: vec![None], ready: true, free: true, ..Default::default() }
    }

    /// Whether it can be painted now. (Its very first picture is painted even
    /// where nobody sees it: the viewer's further steps wait for that.)
    fn open(&self) -> bool {
        self.ready && !self.hidden() && self.size.client == self.size.real
    }

    fn hidden(&self) -> bool {
        self.painted && (self.covered || self.put_away || self.in_dock)
    }

    /// Whether it has just gone out of sight or come back, to be told to the viewer.
    pub(super) fn turned(&mut self) -> bool {
        let away = self.hidden();
        std::mem::replace(&mut self.away, away) != away
    }

    /// Wayland tells no program that nobody sees its window: only the next picture is
    /// not asked for. When that has gone on for this long, it is taken for hidden.
    pub(super) fn unwanted(&self) -> Option<Instant> {
        self.asked.filter(|_| !self.put_away).map(|t| t + UNWANTED)
    }

    /// When something of its own is due next.
    pub(super) fn next(&self) -> Option<Instant> {
        let timers = self.timers.iter().map(|t| t.2);
        timers.chain(self.size.by()).chain(self.shown_by.map(|t| t.0)).chain(self.scale_by.map(|t| t.0)).chain(self.unwanted()).chain(self.full_by).chain(self.look_by).min()
    }
}

struct States {
    /// winit's thread, and how it is woken.
    thread: Option<ThreadId>,
    wake: Option<EventLoopProxy>,
    all: BTreeMap<isize, State>,
    /// The last number a second window got. (None gets one a second time: a message
    /// for a window that has gone must not reach another.)
    given: isize,
}

static STATES: Mutex<States> = Mutex::new(States { thread: None, wake: None, all: BTreeMap::new(), given: 1 });

fn states() -> MutexGuard<'static, States> {
    STATES.lock().unwrap_or_else(|p| p.into_inner())
}

/// Look at what `win` is, or change it. (Nothing of the viewer in `f`.)
pub(super) fn state<R>(win: Win, f: impl FnOnce(&mut State) -> R) -> Option<R> {
    states().all.get_mut(&win.0).map(f)
}

/// The windows there are, the viewer's first.
pub(super) fn wins() -> Vec<Win> {
    states().all.keys().map(|k| Win(*k)).collect()
}

pub(super) fn win_of(id: WindowId) -> Option<Win> {
    states().all.iter().find(|(_, s)| s.id == Some(id)).map(|(k, _)| Win(*k))
}

/// This is the thread of the windows.
pub(super) fn begin(wake: EventLoopProxy) {
    let mut s = states();
    s.thread = Some(std::thread::current().id());
    s.wake = Some(wake);
}

/// winit's window, and what it shows.
pub(super) struct Open {
    win: Win,
    window: Arc<dyn Window>,
    shown: Option<shown::Shown>,
    pub(super) other: Option<Other>,
}

/// What is in a second window.
pub(super) struct Other {
    pub(super) inside: Rc<RefCell<dyn Second>>,
    pub(super) buf: Option<BackBuffer>,
    /// The window that hears nothing until this one has gone (`Win::dialog`).
    over: Option<Win>,
}

thread_local! {
    static OPEN: RefCell<Vec<Open>> = const { RefCell::new(Vec::new()) };
    static SCREEN: RefCell<Option<Rc<shown::Screen>>> = const { RefCell::new(None) };
    static LOOP: Cell<Option<*const dyn ActiveEventLoop>> = const { Cell::new(None) };
    /// The clipboard's text, while the key that asked for it is handled.
    pub(super) static PASTED: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Do `f` with winit's loop at hand (`with_loop`).
pub(super) fn within<R>(el: &dyn ActiveEventLoop, f: impl FnOnce() -> R) -> R {
    struct Back(Option<*const dyn ActiveEventLoop>);
    impl Drop for Back {
        fn drop(&mut self) {
            LOOP.set(self.0);
        }
    }
    // SAFETY: only the lifetime changes; it is taken away again (`Back`) before
    // `el` ends.
    let el: *const dyn ActiveEventLoop = unsafe { std::mem::transmute::<&dyn ActiveEventLoop, &'static dyn ActiveEventLoop>(el) };
    let _back = Back(LOOP.replace(Some(el)));
    f()
}

/// None: not called by winit now.
pub(super) fn with_loop<R>(f: impl FnOnce(&dyn ActiveEventLoop) -> R) -> Option<R> {
    // SAFETY: there only while `within` has it borrowed, on this thread.
    LOOP.get().map(|el| f(unsafe { &*el }))
}

/// Whoever changed something for the loop to do has it look: at once by itself
/// after what it is calling now, else it is woken.
pub(super) fn wake() {
    if LOOP.get().is_none() {
        let wake = states().wake.clone();
        if let Some(w) = wake {
            w.wake_up();
        }
    }
}

pub(super) fn window(win: Win) -> Option<Arc<dyn Window>> {
    OPEN.with_borrow(|all| all.iter().find(|o| o.win == win).map(|o| o.window.clone()))
}

/// Do `f` with a second window's inside, if `win` is one.
pub(super) fn other<R>(win: Win, f: impl FnOnce(&mut Other) -> R) -> Option<R> {
    OPEN.with_borrow_mut(|all| all.iter_mut().find(|o| o.win == win).and_then(|o| o.other.as_mut()).map(f))
}

/// The display is an X server.
pub(super) fn x11(el: &dyn ActiveEventLoop) -> bool {
    matches!(el.rwh_06_handle().display_handle().map(|h| h.as_raw()), Ok(RawDisplayHandle::Xlib(_) | RawDisplayHandle::Xcb(_)))
}

fn wayland(window: &dyn Window) -> bool {
    matches!(window.rwh_06_display_handle().display_handle().map(|h| h.as_raw()), Ok(RawDisplayHandle::Wayland(_)))
}

/// The screens, the first one first.
pub(super) fn screens(el: &dyn ActiveEventLoop) -> Vec<place::Screen> {
    let first = el.primary_monitor();
    let mut all: Vec<_> = el.available_monitors().collect();
    all.sort_by_key(|m| Some(m) != first.as_ref());
    measured(el.rwh_06_handle(), &all)
}

/// How large `all` are as they stand, and their scales.
fn measured(display: &dyn HasDisplayHandle, all: &[MonitorHandle]) -> Vec<place::Screen> {
    #[cfg(target_os = "linux")]
    let known = super::super::linux::screens(display, &all.iter().map(|m| m.native_id()).collect::<Vec<_>>());
    #[cfg(not(target_os = "linux"))]
    let known = {
        let _ = display;
        BTreeMap::<u64, ((i32, i32), Option<f64>, Option<i32>)>::new()
    };
    let screen = |m: &MonitorHandle| {
        let ((w, h), scale, certain) = match known.get(&m.native_id()) {
            Some(k) => *k,
            None => (m.current_video_mode()?.size().into(), None, None),
        };
        let at = m.position().unwrap_or_default();
        Some(place::Screen { area: Rect { x: at.x, y: at.y, w, h }, dpi: place::dpi_of(scale.unwrap_or(m.scale_factor())), certain })
    };
    all.iter().filter_map(screen).collect()
}

/// What a window is made with; `owner`: a second one's. The strips are dark, and
/// so is the title bar: said here, nobody has to be asked for the desktop's own.
pub(super) fn looks(el: &dyn ActiveEventLoop, title: &str, client: (i32, i32), scale: f64, owner: Option<&dyn Window>) -> WindowAttributes {
    let x11 = x11(el);
    let (w, h) = (client.0 as f64, client.1 as f64);
    let look = WindowAttributes::default().with_title(title).with_theme(Some(Theme::Dark));
    // (Wayland and macOS count in points until the window is on its screen.)
    let look = if x11 { look.with_surface_size(PhysicalSize::new(w, h)) } else { look.with_surface_size(LogicalSize::new(w / scale, h / scale)) };
    #[cfg(target_os = "linux")]
    let look = super::super::linux::named(look, el, x11, owner.is_some());
    // (To winit an X11 window with a parent is a part of it: `linux::belongs_to`.)
    let raw = owner.filter(|_| !x11).and_then(|o| o.rwh_06_window_handle().window_handle().ok()).map(|h| h.as_raw());
    if raw.is_none() {
        return look;
    }
    // SAFETY: the owner's window, which is open.
    unsafe { look.with_window_type(WindowType::Dialog).with_parent_window(raw) }
}

/// (`State::unwanted`)
const UNWANTED: Duration = Duration::from_millis(500);

/// Something has happened to it that winit has no word for: is it still to be seen?
#[cfg(target_os = "linux")]
pub(super) fn look(win: Win) {
    // (Before its first `Expose` it isn't there yet, and Wayland tells nobody.)
    let Some(w) = window(win).filter(|w| !wayland(&**w) && state(win, |s| s.ready) == Some(true)) else { return };
    let gone = super::super::linux::unseen(&*w);
    state(win, |s| s.put_away = gone);
}

/// Whether AppKit has it in the Dock, or the program hidden. `sure`: AppKit has said that
/// it is done; if not, it is looked at again until it is back, or that comes. (None: as before.)
#[cfg(target_os = "macos")]
pub(super) fn look(win: Win, sure: Option<bool>) {
    let away = ns_window(win).is_some_and(super::super::mac::is_away);
    state(win, |s| {
        s.in_dock = away;
        let again = away && !sure.unwrap_or(s.look_by.is_none());
        s.look_by = again.then(|| Instant::now() + Duration::from_millis(250));
    });
}

/// (`look`, when it is time.)
#[cfg(target_os = "macos")]
pub(super) fn look_late(win: Win) {
    if state(win, |s| s.look_by.is_some_and(|t| Instant::now() >= t)) == Some(true) {
        look(win, None);
    }
}

/// How long an X11 window manager may take to show a window until it is asked again.
const AGAIN: Duration = Duration::from_millis(250);

/// It isn't on the screen yet, and should be (`linux::show_again`).
#[cfg(target_os = "linux")]
pub(super) fn show_again(win: Win) {
    let lost = window(win).is_some_and(|w| super::super::linux::show_again(&*w));
    state(win, |s| s.shown_by = s.shown_by.filter(|_| lost).map(|(_, t)| (Instant::now() + 2 * t, 2 * t)));
}

/// winit's window is there: `win` is it from now on. `on`: the screen it was made for.
pub(super) fn opened(win: Win, window: Box<dyn Window>, on: Option<&place::Screen>, other: Option<Other>) {
    let window: Arc<dyn Window> = window.into();
    let waits = wayland(&*window);
    let (scale, dpi) = place::Scale::new(window.scale_factor(), on.filter(|_| waits));
    let size = scale.size(window.surface_size().into());
    let raw = window.rwh_06_display_handle().display_handle().map(|h| h.as_raw());
    let x11 = matches!(raw, Ok(RawDisplayHandle::Xlib(_) | RawDisplayHandle::Xcb(_)));
    state(win, |s| {
        s.id = Some(window.id());
        if size.0 > 0 && size.1 > 0 {
            s.size = place::Size::new(size);
        }
        (s.dpi, s.scale) = (dpi, scale);
        s.scale_by = scale.is_foretold().then(|| (Instant::now() + FORETOLD, FORETOLD));
        s.waits = waits;
        // X11 says when it is on the screen (`Expose`).
        s.ready = !x11;
        s.shown_by = x11.then(|| (Instant::now() + AGAIN, AGAIN));
    });
    OPEN.with_borrow_mut(|all| all.push(Open { win, window, shown: None, other }));
}

/// How long a desktop may take to tell a window the scale that was foretold, until it is looked
/// which screen the window is on.
const FORETOLD: Duration = Duration::from_millis(100);

/// The scale of `win` is only foretold still, and could have been told by now: the screen it is
/// on, and winit's scale. (While it is on none it is asked again, more and more seldom.)
#[cfg(target_os = "linux")]
pub(super) fn scale_late(win: Win) -> Option<(place::Screen, f64)> {
    let now = Instant::now();
    let foretold = state(win, |s| s.scale_by.is_some_and(|t| now >= t.0).then(|| s.scale.is_foretold())).flatten()?;
    let w = window(win)?;
    let on = w.current_monitor().filter(|_| foretold);
    state(win, |s| s.scale_by = s.scale_by.filter(|_| foretold && on.is_none()).map(|(_, t)| (now + 2 * t, 2 * t)));
    let on = measured(w.rwh_06_display_handle(), &[on?]).first().copied()?;
    Some((on, w.scale_factor()))
}

/// The memory it shows; or why there is none.
pub(super) fn show_on(win: Win) -> Result<(), String> {
    let screen = SCREEN.with_borrow(|s| s.clone());
    let screen = match screen {
        Some(s) => s,
        None => {
            let handle = with_loop(|el| el.owned_display_handle()).ok_or("no loop")?;
            let s = Rc::new(shown::Screen::new(handle).map_err(|e| e.to_string())?);
            SCREEN.set(Some(s.clone()));
            s
        }
    };
    let window = window(win).ok_or("no window")?;
    let shown = shown::Shown::new(&screen, window).map_err(|e| e.to_string())?;
    OPEN.with_borrow_mut(|all| {
        if let Some(o) = all.iter_mut().find(|o| o.win == win) {
            o.shown = Some(shown);
        }
    });
    Ok(())
}

/// The window that `win` is a dialog over, if it is one, hears everything again.
pub(super) fn let_go(win: Win) {
    if let Some(over) = other(win, |o| o.over.take()).flatten() {
        state(over, |s| s.disabled = false);
    }
}

/// The dialog over `win` to the front: something was tried behind it.
pub(super) fn dialog_first(win: Win) {
    let dialog = OPEN.with_borrow(|all| all.iter().find(|o| o.other.as_ref().is_some_and(|i| i.over == Some(win))).map(|o| o.window.clone()));
    if let Some(d) = dialog {
        d.focus_window();
    }
}

/// It goes: what is still posted is refused from here on, and nobody waits any more.
pub(super) fn gone(win: Win) {
    let_go(win);
    let state = states().all.remove(&win.0);
    drop(state);
    let window = OPEN.with_borrow_mut(|all| all.iter().position(|o| o.win == win).map(|i| all.remove(i)));
    drop(window);
}

/// Everything goes. (The connection to the screen last.)
pub(super) fn all_gone() {
    wins().into_iter().rev().for_each(gone);
    SCREEN.set(None);
    states().wake = None;
}

impl Win {
    /// It is there, though maybe not on the screen yet.
    pub(super) fn made(self, s: State) {
        states().all.insert(self.0, s);
    }

    fn note(self, f: impl FnOnce(&mut State)) {
        state(self, f);
    }

    /// Have `f` done on the window's thread and wait until it has been: at
    /// once when this is it, else before anything posted. (Not at all when the
    /// window goes first.)
    pub(super) fn on_its_thread(self, f: impl FnOnce() + Send + 'static) {
        if states().thread == Some(std::thread::current().id()) {
            return f();
        }
        let (tell, told) = channel();
        self.note(move |s| s.sent.push_back((Box::new(f), tell)));
        wake();
        let _ = told.recv();
    }

    /// Where it is while it is neither maximised nor in full screen, noted.
    pub(super) fn note_place(self) {
        self.note(|s| s.shifted = false);
        let Some(w) = window(self).filter(|_| state(self, |s| s.full) == Some(false)) else { return };
        let (maximised, at) = (w.is_maximized(), w.outer_position());
        self.note(|s| {
            s.maximised = maximised;
            if !maximised {
                // (Wayland tells nobody: what was read from window.ini stays.)
                let (x, y) = at.map_or_else(|_| s.normal.map_or((0, 0), |r| (r.x, r.y)), |p| (p.x, p.y));
                s.normal = Some(Rect { x, y, w: s.size.client.0, h: s.size.client.1 });
            }
        });
    }

    // ---------------------------------------------- what the viewer asks

    /// Have `msg` handled on the window's thread, after what is waiting
    /// there. False when there is no window, or not any more.
    pub fn post(self, msg: Msg) -> bool {
        self.queue(Posted::Msg(msg))
    }

    fn queue(self, what: Posted) -> bool {
        let there = state(self, |s| s.posted.push_back(what)).is_some();
        wake();
        there
    }

    /// Have `msg` handled on the window's thread and wait until it has been.
    pub fn send(self, msg: Msg) {
        self.on_its_thread(move || app_events::message(self, msg));
    }

    /// Draw this part of the client area again; None: all of it.
    pub fn invalidate(self, part: Option<Rect>) {
        self.note(|s| match part {
            Some(r) if r.w <= 0 || r.h <= 0 => {}
            Some(_) if s.invalid.contains(&None) => {}
            Some(_) => s.invalid.push(part),
            None => s.invalid = vec![None],
        });
        wake();
    }

    /// Have what was invalidated painted before anything else is done.
    pub fn update(self) {
        self.note(|s| s.urgent = !s.invalid.is_empty());
    }

    /// The client area's width and height in pixels; (0, 0) while nothing of it is seen.
    pub fn client(self) -> (i32, i32) {
        state(self, |s| if s.away { (0, 0) } else { s.size.client }).unwrap_or((0, 0))
    }

    /// 96 for a screen at 100%.
    pub fn dpi(self) -> u32 {
        state(self, |s| s.dpi).unwrap_or(96)
    }

    /// Have the viewer's `on_timer(id)` called every `ms` milliseconds.
    pub fn timer(self, id: usize, ms: u32) {
        let next = Instant::now() + Duration::from_millis(ms as u64);
        self.note(|s| {
            s.timers.retain(|t| t.0 != id);
            s.timers.push((id, ms, next));
        });
        wake();
    }

    /// Have it called once, after what is waiting now: sooner than a timer can.
    pub fn timer_now(self, id: usize) {
        self.queue(Posted::Timer(id));
    }

    pub fn stop_timer(self, id: usize) {
        self.note(|s| s.timers.retain(|t| t.0 != id));
    }

    /// The pointer's shape from now on, until it moves and the viewer is
    /// asked again (`app_events::cursor`).
    pub fn cursor(self, shape: Cursor) -> bool {
        // (The first other than the arrow has the desktop's cursors read.)
        if state(self, |s| std::mem::replace(&mut s.cursor, shape) != shape) == Some(true) {
            if let Some(w) = window(self) {
                w.set_cursor(icon(shape).into());
            }
        }
        true
    }

    /// Hear of the pointer outside the window too, while a button is held: the
    /// system does that by itself, so this is only for `events` to know.
    /// (Letting go comes back as `app_events::capture_lost` at once.)
    pub fn capture(self, on: bool) {
        let had = state(self, |s| std::mem::replace(&mut s.captured, on));
        if had == Some(true) && !on {
            app_events::capture_lost();
        }
    }

    /// Hear of it, once, when the pointer leaves the window
    /// (`app_events::left`): always.
    pub fn hear_leave(self) -> bool {
        true
    }

    /// Where the pointer is now, in client pixels.
    pub fn pointer(self) -> Option<(i32, i32)> {
        state(self, |s| s.pointer).flatten()
    }

    /// The text in the clipboard, for the key that pastes it: it was asked for
    /// when that key went down (`events`), as the program that has it may take
    /// its time.
    pub fn clipboard(self) -> Option<String> {
        PASTED.with_borrow(|t| t.clone())
    }

    /// Put `text` into the clipboard. False: it can't be had.
    #[allow(dead_code)] // (until V12)
    pub fn set_clipboard(self, text: &str) -> bool {
        let text = DataTransferSendBuilder::new(text.to_string()).with_type(TypeHint::Plaintext, |t, _| Some(t.clone())).build();
        with_loop(|el| el.set_clipboard(text).is_ok()) == Some(true)
    }

    pub fn title(self, text: &str) {
        self.note(|s| s.title = text.into());
        if let Some(w) = window(self) {
            w.set_title(text);
        }
    }

    /// The title it has now.
    pub fn title_now(self) -> String {
        state(self, |s| s.title.clone()).unwrap_or_default()
    }

    /// To the front, with the keyboard. (Many desktops let only the user do that.)
    pub fn front(self) {
        if let Some(w) = window(self) {
            w.set_minimized(false);
            w.focus_window();
        }
    }

    pub fn is_front(self) -> bool {
        state(self, |s| s.front) == Some(true)
    }

    pub fn maximised(self) -> bool {
        window(self).is_some_and(|w| w.is_maximized())
    }

    /// Into full screen on the screen the window is on, or back to what it
    /// was. The new size is handled (`app_events::sized`) before this returns,
    /// as it will be: the system says it a moment later, and `events` puts it
    /// right when it is another.
    pub fn full_screen(self, on: bool) -> bool {
        let Some(w) = window(self) else { return false };
        // (By the system's own hand it is on its way already.)
        if on && (cfg!(not(target_os = "macos")) || state(self, |s| s.full_by.is_none()) == Some(true)) {
            self.note_place();
        }
        let whole = if on { screen(&*w) } else { None };
        self.note(|s| {
            s.full = on;
            // (Who asks for that sees it, or will.)
            s.away = false;
            let was = s.size.client;
            let to = if on {
                s.before = Some(was);
                whole
            } else {
                s.before.take()
            };
            // (Long enough for a desktop that lets the window grow.)
            s.size.ask(to.unwrap_or(was), Instant::now() + Duration::from_millis(400));
        });
        #[cfg(target_os = "macos")]
        {
            #[cfg(not(test))]
            super::probe_mac::told(format!("wants {}", if on { "in" } else { "out" }));
            ask_full(self);
        }
        #[cfg(not(target_os = "macos"))]
        w.set_fullscreen(on.then_some(Fullscreen::Borderless(None)));
        #[cfg(target_os = "linux")]
        if wayland(&*w) {
            state(self, |s| (s.full_by, s.full_tries) = (Some(Instant::now() + ANSWER), 0));
        }
        // (Nobody there who does it: winit has moved it to the corner, or back.)
        #[cfg(target_os = "linux")]
        if let Some(size) = state(self, |s| s.size.client).filter(|_| !super::super::linux::makes_full(&*w)) {
            let _ = w.request_surface_size(PhysicalSize::new(size.0, size.1).into());
        }
        app_events::sized(self);
        true
    }

    /// In full screen: over the whole of the screen the window is on now. The
    /// system sees to that by itself.
    pub fn cover_screen(self) {}

    /// As the window's own close button: after what is waiting now
    /// `app_events::closing` is asked, and the window goes if that lets it.
    pub fn close(self) {
        self.queue(Posted::Close);
    }

    /// The screen the window is on, in pixels. (How much of it the desktop's
    /// bars take nobody says.)
    #[allow(dead_code)] // (until V10)
    pub fn screen(self) -> (i32, i32) {
        window(self).and_then(|w| screen(&*w)).unwrap_or((0, 0))
    }

    /// A second window, in front of this one and gone with it: with a client
    /// area of `client` pixels, or what the screen has room for. `inside` draws
    /// it and hears its events. (`Win::second` in `win.rs` says more.)
    #[allow(dead_code)] // (until V10)
    pub fn second(self, title: &str, client: (i32, i32), inside: Rc<RefCell<dyn Second>>) -> Option<Win> {
        self.open_second(title, client, inside, None)
    }

    /// The same as a dialog: of a fixed size, and this window hears neither
    /// pointer nor keys until it has gone.
    #[allow(dead_code)] // (until V12)
    pub fn dialog(self, title: &str, client: (i32, i32), inside: Rc<RefCell<dyn Second>>) -> Option<Win> {
        let win = self.open_second(title, client, inside, Some(self))?;
        self.note(|s| (s.disabled, s.captured) = (true, false));
        Some(win)
    }

    fn open_second(self, title: &str, client: (i32, i32), inside: Rc<RefCell<dyn Second>>, over: Option<Win>) -> Option<Win> {
        let owner = window(self)?;
        let (most, dpi) = (self.screen(), self.dpi());
        let fits = |n: i32, most: i32| n.clamp(1, if most > 0 { most } else { i32::MAX });
        let client = (fits(client.0, most.0), fits(client.1, most.1));
        let win = {
            let mut all = states();
            all.given += 1;
            Win(all.given)
        };
        win.made(State::new(client, dpi, title));
        let made = with_loop(|el| {
            el.create_window(looks(el, title, client, dpi as f64 / 96.0, Some(&*owner)).with_resizable(over.is_none())).ok()
        });
        let there = made.flatten().map(|w| {
            #[cfg(target_os = "linux")]
            super::super::linux::belongs_to(&*w, &*owner);
            opened(win, w, None, Some(Other { inside, buf: None, over }));
            show_on(win).is_ok()
        });
        if there != Some(true) {
            gone(win);
            return None;
        }
        Some(win)
    }

    /// What the system's dialogs are to stand over.
    pub fn owner(self) -> Owner {
        let Some(window) = window(self) else { return Owner::None };
        let raw = window.rwh_06_window_handle().window_handle().map(|h| h.as_raw());
        match raw {
            #[cfg(target_os = "linux")]
            Ok(RawWindowHandle::Xlib(h)) => Owner::X11(h.window as u32),
            #[cfg(target_os = "linux")]
            Ok(RawWindowHandle::Xcb(h)) => Owner::X11(h.window.get()),
            #[cfg(target_os = "linux")]
            Ok(RawWindowHandle::Wayland(h)) => match window.rwh_06_display_handle().display_handle().map(|h| h.as_raw()) {
                Ok(RawDisplayHandle::Wayland(d)) => Owner::Wayland { display: d.display.as_ptr(), surface: h.surface.as_ptr() },
                _ => Owner::None,
            },
            #[cfg(target_os = "macos")]
            Ok(RawWindowHandle::AppKit(h)) => Owner::AppKit(h.ns_view.as_ptr()),
            _ => Owner::None,
        }
    }

    /// The window's place, to come back to at the next start.
    pub fn place(self) -> Option<placement::Saved> {
        self.note_place();
        // (Only ever maximised: its size then, for the time it is not.)
        let place = |s: &mut State| placement::Saved {
            normal: s.normal.unwrap_or_else(|| placement::centred(Rect { x: 0, y: 0, w: s.size.client.0, h: s.size.client.1 })),
            maximized: s.maximised,
            dpi: s.dpi,
        };
        state(self, place)
    }

    /// Move what the screen shows of `area`: only over a remote connection of
    /// Windows'. False: the caller presents the whole area.
    pub fn scroll(self, area: Rect, dx: i32, dy: i32) -> bool {
        let _ = (area, dx, dy);
        false
    }

    /// The tooltips are Windows' own.
    pub fn tips(self, chrome: &chrome::Chrome) -> Option<chrome::Tips> {
        let _ = chrome;
        None
    }

    /// Files may be dropped on the window: always.
    pub fn accept_files(self) -> bool {
        true
    }

    /// What the program is and which icon it has the desktop knows from the
    /// `.desktop` file or the bundle.
    pub fn identify(self) -> taskbar::Outcome {
        taskbar::Outcome::default()
    }

    pub fn set_icons(self, icon: &Path, dpi: u32, old: [isize; 2]) -> [isize; 2] {
        let _ = (icon, dpi);
        old
    }

    /// Off the screen though shown: Windows' alone.
    pub fn cloak(self, on: bool) {
        let _ = on;
    }

    /// Nobody tells when the screen is composed the next time.
    pub fn wait_composed(self) {}

    pub fn on_screen(self, part: Rect) -> Option<BackBuffer> {
        let _ = part;
        None
    }

    /// Test pipe: tell the window that its DPI is `dpi` now, with `to` (left,
    /// top, right, bottom) as the rectangle suggested, or the one it has.
    pub fn say_dpi(self, dpi: u32, to: Option<[i32; 4]>) {
        self.on_its_thread(move || {
            let size = to.map(|[left, top, right, bottom]| (right - left, bottom - top));
            super::events::scaled(self, dpi, size);
        });
    }
}

/// A window's screen: its size.
fn screen(w: &dyn Window) -> Option<(i32, i32)> {
    let on = w.current_monitor().or_else(|| w.available_monitors().next())?;
    let all = measured(w.rwh_06_display_handle(), &[on]);
    all.first().map(|s| (s.area.w, s.area.h))
}

/// The system has `win` in full screen now. None: it doesn't say, or not in time.
pub(super) fn is_full(win: Win) -> Option<bool> {
    let w = window(win)?;
    if cfg!(target_os = "macos") || wayland(&*w) {
        // (Wayland: the size and this come with one word of the desktop's.)
        return Some(w.fullscreen().is_some());
    }
    #[cfg(target_os = "linux")]
    return super::super::linux::in_full(&*w);
    #[cfg(not(target_os = "linux"))]
    None
}

/// How long a Wayland desktop may take to answer to full screen.
#[cfg(target_os = "linux")]
const ANSWER: Duration = Duration::from_millis(500);

/// The desktop should have answered by now: where it has `win` otherwise than the viewer,
/// it is asked again, three times at most. (2026-12-25, weston: F11 a moment after F11
/// stayed without an answer, and the window over the whole screen, now and then. What it
/// says of full screen is confirmed as it comes, but holds only with the next picture; it
/// seems to take a wish that comes in between for what it has already.)
#[cfg(target_os = "linux")]
pub(super) fn full_late(win: Win) {
    let Some(full) = state(win, |s| s.full_by.take_if(|t| Instant::now() >= *t).map(|_| s.full)).flatten() else { return };
    let (Some(w), Some(is)) = (window(win), is_full(win)) else { return };
    let again = state(win, |s| {
        let again = is != full && s.full_tries < 3;
        if again {
            s.full_by = Some(Instant::now() + ANSWER);
            s.full_tries += 1;
        }
        again
    });
    if again == Some(true) {
        w.set_fullscreen(full.then_some(Fullscreen::Borderless(None)));
    }
}

/// How long macOS may take for its way into full screen or out (half a second), and until
/// it says that it is on its way: it refuses one while another is under way, or just
/// after it, without a word.
#[cfg(target_os = "macos")]
const FULL: (Duration, Duration) = (Duration::from_secs(3), Duration::from_secs(1));

/// Have the system take `win` where the viewer has it (`State::full`): one at a time, the
/// next when it has arrived. (To winit's own waiting line the first of two that
/// come together is lost.)
#[cfg(target_os = "macos")]
fn ask_full(win: Win) {
    let (Some(w), Some(ns)) = (window(win), ns_window(win)) else { return };
    let is = super::super::mac::is_full(ns);
    let on = state(win, |s| {
        if s.full == is {
            s.full_tries = 0;
        }
        let ask = s.full_by.is_none() && s.full != is;
        ask.then(|| {
            s.full_by = Some(Instant::now() + FULL.1);
            s.full_tries += 1;
            s.full
        })
    });
    #[cfg(not(test))]
    super::probe_mac::told(format!("asked {on:?}, is {is}, winit {}", w.fullscreen().is_some()));
    match on.flatten() {
        // (winit thinks that it is there: from a time when it was refused.)
        Some(on) if w.fullscreen().is_some() == on => super::super::mac::toggle_full(ns),
        Some(on) => w.set_fullscreen(on.then_some(Fullscreen::Borderless(None))),
        None => {}
    }
}

/// The system takes `win` into full screen (`on`) or out, or has done so (`there`): the
/// viewer follows when it hasn't asked for that. When it wants something else by the
/// time it is there, that is asked for next.
#[cfg(target_os = "macos")]
pub(super) fn full_told(win: Win, on: bool, there: bool) {
    let by = (!there).then(|| Instant::now() + FULL.0);
    let was = state(win, |s| (std::mem::replace(&mut s.full_by, by).is_some(), s.full));
    match was {
        Some((_, full)) if full != on && there => ask_full(win),
        Some((false, full)) if full != on => app_events::full_screen_is(win, on),
        _ => {}
    }
}

/// It should have arrived by now: it is asked again, three times in all; then the viewer
/// goes by where it is. False: nothing is late.
#[cfg(target_os = "macos")]
pub(super) fn full_late(win: Win) -> bool {
    let Some(tries) = state(win, |s| s.full_by.take_if(|t| Instant::now() >= *t).map(|_| s.full_tries)).flatten() else { return false };
    if tries < 3 {
        ask_full(win);
    } else if let Some(ns) = ns_window(win) {
        state(win, |s| s.full_tries = 0);
        app_events::full_screen_is(win, super::super::mac::is_full(ns));
    }
    true
}

/// The NSWindow of `win`.
#[cfg(target_os = "macos")]
pub(super) fn ns_window(win: Win) -> Option<usize> {
    match window(win)?.rwh_06_window_handle().window_handle().ok()?.as_raw() {
        RawWindowHandle::AppKit(h) => Some(super::super::mac::window_of(h.ns_view)),
        _ => None,
    }
}

fn icon(shape: Cursor) -> CursorIcon {
    match shape {
        Cursor::Arrow => CursorIcon::Default,
        Cursor::Hand => CursorIcon::Pointer,
        Cursor::Grab => CursorIcon::Grabbing,
        Cursor::Move => CursorIcon::Move,
        Cursor::SizeNwSe => CursorIcon::NwseResize,
        Cursor::SizeNeSw => CursorIcon::NeswResize,
        Cursor::SizeVertical => CursorIcon::NsResize,
        Cursor::SizeHorizontal => CursorIcon::EwResize,
        Cursor::Cross => CursorIcon::Crosshair,
        Cursor::Text => CursorIcon::Text,
    }
}

// ------------------------------------------------------------------ painting

/// Whether `win` is to be painted, and can be. On Wayland the system says when
/// (`RedrawRequested`): it is asked to, once.
pub(super) fn to_paint(win: Win) -> bool {
    let (now, ask) = state(win, |s| {
        let wanted = !s.invalid.is_empty() && s.open();
        let now = wanted && (s.free || !s.waits);
        (now, wanted && !now && s.asked.replace(s.asked.unwrap_or_else(Instant::now)).is_none())
    })
    .unwrap_or_default();
    if ask {
        if let Some(w) = window(win) {
            w.request_redraw();
        }
    }
    now
}

/// One painting of the window, from `begin` to `end`.
pub struct Paint {
    win: Win,
    /// The parts to be painted; None: all of it.
    parts: Option<Vec<Rect>>,
}

impl Paint {
    pub fn begin(win: Win) -> Paint {
        let parts = state(win, |s| {
            s.urgent = false;
            std::mem::take(&mut s.invalid).into_iter().collect()
        });
        Paint { win, parts: parts.flatten() }
    }

    /// The part of a second window to be drawn; None: all of it.
    pub(super) fn part(&self) -> Option<Rect> {
        place::around(self.parts.as_ref()?)
    }

    /// All of it, whatever was asked for.
    pub(super) fn whole(&mut self) {
        self.parts = None;
    }

    /// The back buffer, with `over` (client rectangles and their pixels) on
    /// top of it: only the parts to be painted.
    pub fn show(&self, buf: &BackBuffer, over: &[(Rect, Vec<u8>)]) {
        let dpi = self.win.dpi();
        let told = OPEN.with_borrow_mut(|all| {
            let o = all.iter_mut().find(|o| o.win == self.win)?;
            let (window, shown) = (&o.window, o.shown.as_mut()?);
            // (Wayland's word for the next picture has to be asked for with this one.)
            Some(shown.show(buf, over, self.parts.clone(), dpi, || window.pre_present_notify()))
        });
        state(self.win, |s| {
            s.painted = true;
            s.pictures = (s.pictures.0 + matches!(told, Some(Ok(true))) as u32, trace::now());
            s.free = !matches!(told, Some(Ok(true)));
        });
        if let Some(Err(e)) = told {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| crate::tell(&format!("The picture can't be shown: {e}")));
        }
    }

    /// Before the first frame: nothing. It comes within 30 ms, and on Wayland
    /// the next picture would wait for the one shown now.
    pub fn blank(&self, l: &Layout) {
        let _ = l;
    }

    /// Every pixel is handed over when this returns: by `show`.
    pub fn flush(&self) {}

    pub fn end(self) {}
}

/// Nothing has been shown in `win` yet, and there is time: what its first
/// picture is shown with is made now.
pub(super) fn ready(win: Win) {
    let Some(size) = state(win, |s| (!s.painted).then_some(s.size.client)).flatten() else { return };
    OPEN.with_borrow_mut(|all| {
        if let Some(shown) = all.iter_mut().find(|o| o.win == win).and_then(|o| o.shown.as_mut()) {
            shown.ready(size);
        }
    });
}

/// This thread goes before the others: on Linux only an administrator may ask for
/// that, and the scheduler lets a thread that has slept go first by itself. (macOS has
/// QoS classes for it, not used so far: PHASE6_DESIGN 6.3, P6-N4's notes.)
pub fn come_first(on: bool) {
    let _ = on;
}

/// Have the system's parts that the first show needs loaded by then: Windows' alone.
pub fn preload() {}

/// The names of the system's libraries loaded in this process now.
pub fn loaded_modules() -> Vec<String> {
    #[cfg(target_os = "linux")]
    return super::super::linux::loaded();
    #[cfg(not(target_os = "linux"))]
    Vec::new()
}
