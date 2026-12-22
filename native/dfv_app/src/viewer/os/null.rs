//! A window that isn't there: it writes down what it is asked, keeps what it
//! was given to show, and the tests post events to the viewer and look at its
//! back buffer. It has what the seam's own tests need (P6-V1); item V1b goes
//! on from here. Linux and macOS compile with it until L1.

use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::sync::mpsc::{channel, Sender};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use super::{Answer, Ask, Cursor, Dirs, Msg};
use crate::viewer::render::{BackBuffer, Layout, Rect};
use crate::viewer::{app_events, chrome, placement, taskbar, with_app};

/// The viewer's window: a number that any thread may keep and post to; 0
/// while there is none.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Win(pub isize);

/// What waits in the window's queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Posted {
    Msg(Msg),
    /// Its close button's (`Win::close`).
    Close,
}

/// What a window was asked for, and what it is.
#[derive(Default)]
pub struct Seen {
    /// The thread that made it: its own.
    thread: Option<ThreadId>,
    /// Its client area and its DPI; the test changes them, then says so
    /// (`app_events::sized`, `app_events::dpi_changed`).
    pub client: (i32, i32),
    pub dpi: u32,
    /// The screen it is on, which full screen fills, and its own size meanwhile.
    pub screen: (i32, i32),
    pub before: Option<(i32, i32)>,
    /// Posted and not taken yet.
    pub posted: VecDeque<Posted>,
    /// Another thread waits until these have been done (`Win::send`).
    sent: VecDeque<(Box<dyn FnOnce() + Send>, Sender<()>)>,
    /// The timers running: id, how often, when next.
    pub timers: Vec<(usize, u32, Instant)>,
    /// The parts to be painted (None: all of it).
    pub invalid: Vec<Option<Rect>>,
    /// What it shows (BGRX, `client` wide): what the paints gave it, each
    /// only where the window was to be painted. None: the strips and the
    /// canvas, before the first frame.
    pub shown: Option<Vec<u8>>,
    pub paints: u32,
    pub title: String,
    pub cursor: Cursor,
    pub captured: bool,
    /// Where the test says the pointer is.
    pub pointer: Option<(i32, i32)>,
    pub in_front: bool,
    /// How often its place was asked for, to be kept for the next start.
    pub places: u32,
    /// It has gone: asked to close, and `app_events::closing` let it.
    pub closed: bool,
    /// The questions asked, and the answers the test has put ready.
    pub asked: Vec<Ask>,
    pub answers: VecDeque<Answer>,
    /// What `App::modal` was during the last question; None: a handler had
    /// the viewer's state, and no question may be asked from one.
    pub modal: Option<bool>,
}

impl Seen {
    /// Another thread waits in `Win::send`.
    pub fn waited_for(&self) -> bool {
        !self.sent.is_empty()
    }
}

static WINDOWS: Mutex<BTreeMap<isize, Seen>> = Mutex::new(BTreeMap::new());
static POSTED: Condvar = Condvar::new();

fn windows() -> MutexGuard<'static, BTreeMap<isize, Seen>> {
    WINDOWS.lock().unwrap_or_else(|p| p.into_inner())
}

impl Win {
    /// A window with this client area, at `dpi`.
    pub fn open(client: (i32, i32), dpi: u32) -> Win {
        let mut all = windows();
        // (No number a real window has: the tests hand it to Windows' own
        // calls too, which refuse it.)
        let id = all.keys().last().map_or(0x7FFF_0001, |k| k + 2);
        let thread = Some(std::thread::current().id());
        all.insert(id, Seen { thread, client, dpi, screen: (1920, 1080), ..Default::default() });
        Win(id)
    }

    /// Look at what it was asked, or change what it is.
    pub fn seen<R>(self, f: impl FnOnce(&mut Seen) -> R) -> R {
        f(windows().get_mut(&self.0).expect("a window made by `open`"))
    }

    fn note(self, f: impl FnOnce(&mut Seen)) {
        if let Some(s) = windows().get_mut(&self.0) {
            f(s);
        }
    }

    /// It has gone: what its threads tell it from here on is refused, and
    /// none waits for it any more.
    pub fn gone(self) {
        self.note(|s| {
            s.closed = true;
            s.posted.clear();
            s.sent.clear();
        });
    }

    /// Have `f` done on the window's thread and wait until it has been: at
    /// once when this is it, else by its `run`, before anything posted. (Not
    /// at all when the window goes first.)
    fn on_its_thread(self, f: impl FnOnce() + Send + 'static) {
        let here = Some(std::thread::current().id());
        if windows().get(&self.0).is_some_and(|s| s.thread == here) {
            return f();
        }
        let (tell, told) = channel();
        self.note(move |s| {
            if !s.closed {
                s.sent.push_back((Box::new(f), tell));
            }
        });
        POSTED.notify_all();
        let _ = told.recv();
    }

    /// Handle what is posted, what the timers bring and what is to be
    /// painted, as a system's message loop does, until `done` says so (true),
    /// or `limit` is over or the window has gone (false).
    pub fn run(self, limit: Duration, mut done: impl FnMut() -> bool) -> bool {
        let end = Instant::now() + limit;
        loop {
            if done() {
                return true;
            }
            let now = Instant::now();
            if now >= end || self.seen(|s| s.closed) {
                return false;
            }
            let sent = self.seen(|s| s.sent.pop_front());
            if let Some((f, tell)) = sent {
                f();
                let _ = tell.send(());
                continue;
            }
            let posted = self.seen(|s| s.posted.pop_front());
            if let Some(p) = posted {
                match p {
                    Posted::Msg(m) => app_events::message(self, m),
                    Posted::Close if app_events::closing() => self.gone(),
                    Posted::Close => {}
                }
                continue;
            }
            if self.seen(|s| !s.invalid.is_empty()) {
                app_events::paint();
                continue;
            }
            let due = self.seen(|s| {
                let t = s.timers.iter_mut().find(|t| t.2 <= now)?;
                t.2 = now + Duration::from_millis(t.1 as u64);
                Some(t.0)
            });
            if let Some(id) = due {
                app_events::timer(self, id);
                continue;
            }
            // (A timer is looked at every 5 ms: near enough.)
            let _ = POSTED.wait_timeout(windows(), Duration::from_millis(5));
        }
    }

    // ---------------------------------------------- what the viewer asks

    /// Have `msg` handled on the window's thread, after what is waiting
    /// there. False when there is no window, or not any more.
    pub fn post(self, msg: Msg) -> bool {
        self.queue(Posted::Msg(msg))
    }

    fn queue(self, what: Posted) -> bool {
        let there = windows().get_mut(&self.0).filter(|s| !s.closed).map(|s| s.posted.push_back(what)).is_some();
        POSTED.notify_all();
        there
    }

    /// Have `msg` handled on the window's thread and wait until it has been.
    pub fn send(self, msg: Msg) {
        self.on_its_thread(move || app_events::message(self, msg));
    }

    /// Draw this part of the client area again; None: all of it.
    pub fn invalidate(self, part: Option<Rect>) {
        self.note(|s| s.invalid.push(part));
    }

    /// Paint what was invalidated before this returns (nothing when nothing
    /// was): with the viewer's state free, as the paint needs it.
    pub fn update(self) {
        if self.0 != 0 && self.seen(|s| !s.invalid.is_empty()) && !app_events::paint() {
            // (Busy: Windows takes such a paint for done, too.)
            self.note(|s| s.invalid.clear());
        }
    }

    /// The client area's width and height in pixels.
    pub fn client(self) -> (i32, i32) {
        windows().get(&self.0).map_or((0, 0), |s| s.client)
    }

    /// 96 for a screen at 100%.
    pub fn dpi(self) -> u32 {
        windows().get(&self.0).map_or(96, |s| s.dpi)
    }

    /// Have the viewer's `on_timer(id)` called every `ms` milliseconds.
    pub fn timer(self, id: usize, ms: u32) {
        let next = Instant::now() + Duration::from_millis(ms as u64);
        self.note(|s| {
            s.timers.retain(|t| t.0 != id);
            s.timers.push((id, ms, next));
        });
    }

    /// Have it called once, after what is waiting now: sooner than a timer can.
    pub fn timer_now(self, id: usize) {
        self.timer(id, 0);
    }

    pub fn stop_timer(self, id: usize) {
        self.note(|s| s.timers.retain(|t| t.0 != id));
    }

    /// The pointer's shape from now on, until it moves and the viewer is
    /// asked again (`app_events::cursor`). False when the system has no such
    /// cursor: it stays what it was.
    pub fn cursor(self, shape: Cursor) -> bool {
        self.note(|s| s.cursor = shape);
        true
    }

    /// Hear of the pointer outside the window too, while a button is held.
    /// (Letting go comes back as `app_events::capture_lost` at once.)
    pub fn capture(self, on: bool) {
        let mut had = false;
        self.note(|s| had = std::mem::replace(&mut s.captured, on));
        if had && !on {
            app_events::capture_lost();
        }
    }

    /// Hear of it, once, when the pointer leaves the window
    /// (`app_events::left`). False when that can't be had.
    pub fn hear_leave(self) -> bool {
        true
    }

    /// Where the pointer is now, in client pixels.
    pub fn pointer(self) -> Option<(i32, i32)> {
        windows().get(&self.0).and_then(|s| s.pointer)
    }

    /// The text in the clipboard.
    pub fn clipboard(self) -> Option<String> {
        None
    }

    pub fn title(self, text: &str) {
        self.note(|s| s.title = text.into());
    }

    /// The title it has now.
    pub fn title_now(self) -> String {
        windows().get(&self.0).map_or_else(String::new, |s| s.title.clone())
    }

    /// To the front, with the keyboard.
    pub fn front(self) {
        self.note(|s| s.in_front = true);
    }

    pub fn is_front(self) -> bool {
        windows().get(&self.0).is_some_and(|s| s.in_front)
    }

    pub fn maximised(self) -> bool {
        false
    }

    /// Into full screen on the screen the window is on, or back to what it
    /// was. The new size is handled (`app_events::sized`) before this
    /// returns. False, with nothing done, when it can't be.
    pub fn full_screen(self, on: bool) -> bool {
        self.note(|s| {
            if on {
                s.before = Some(s.client);
                s.client = s.screen;
            } else if let Some(c) = s.before.take() {
                s.client = c;
            }
        });
        app_events::sized(self);
        true
    }

    /// In full screen: over the whole of the screen the window is on now
    /// (the screens or their scale have changed).
    pub fn cover_screen(self) {
        let mut sized = false;
        self.note(|s| sized = std::mem::replace(&mut s.client, s.screen) != s.screen);
        if sized {
            app_events::sized(self);
        }
    }

    /// As the window's own close button: after what is waiting now
    /// `app_events::closing` is asked, and the window goes if that lets it.
    pub fn close(self) {
        self.queue(Posted::Close);
    }

    /// The window's place, to come back to at the next start. (None: a test
    /// writes no window.ini.)
    pub fn place(self) -> Option<placement::Saved> {
        self.note(|s| s.places += 1);
        None
    }

    /// Move what the screen shows of `area` by (`dx`, `dy`), and invalidate
    /// what that could not fill. False, with nothing done, when it can't: the
    /// caller then presents the whole area.
    pub fn scroll(self, area: Rect, dx: i32, dy: i32) -> bool {
        let _ = (area, dx, dy);
        false
    }

    /// The tooltips of the toolbar, the status bar, the arrows and the
    /// full-screen bar.
    pub fn tips(self, chrome: &chrome::Chrome) -> Option<chrome::Tips> {
        let _ = chrome;
        None
    }

    /// Files may be dropped on the window from now on. False when not.
    pub fn accept_files(self) -> bool {
        false
    }

    /// What the taskbar is told of the program, and the icon file for `set_icons`.
    pub fn identify(self) -> taskbar::Outcome {
        taskbar::Outcome { icon: Some("icon.ico".into()), ..Default::default() }
    }

    /// The window's icons from `icon` at `dpi`, in place of `old`. (Here
    /// their numbers are the DPI they are for.)
    pub fn set_icons(self, icon: &Path, dpi: u32, old: [isize; 2]) -> [isize; 2] {
        let _ = (icon, old);
        [dpi as isize; 2]
    }

    /// Off the screen though shown, or on it again.
    pub fn cloak(self, on: bool) {
        let _ = on;
    }

    /// Wait until the screen is composed the next time.
    pub fn wait_composed(self) {}

    /// What the screen shows now where `part` of the client area is (test mode).
    pub fn on_screen(self, part: Rect) -> Option<BackBuffer> {
        let _ = part;
        None
    }

    /// Test pipe: tell the window that its DPI is `dpi` now, with `to` (left,
    /// top, right, bottom) as the rectangle suggested, or the one it has.
    pub fn say_dpi(self, dpi: u32, to: Option<[i32; 4]>) {
        self.on_its_thread(move || {
            self.note(|s| s.dpi = dpi);
            app_events::dpi_changed(self, dpi, || {
                if let Some([left, top, right, bottom]) = to {
                    self.note(|s| s.client = (right - left, bottom - top));
                    app_events::sized(self);
                }
            });
        });
    }
}

/// One painting of the window, from `begin` to `end`: what it is given to
/// show is kept (`Seen::shown`).
pub struct Paint {
    win: Win,
    /// The parts to be painted; None: all of it.
    parts: Option<Vec<Rect>>,
}

impl Paint {
    pub fn begin(win: Win) -> Paint {
        let mut parts = None;
        win.note(|s| {
            parts = std::mem::take(&mut s.invalid).into_iter().collect();
            s.paints += 1;
        });
        Paint { win, parts }
    }

    /// The back buffer, with `over` (client rectangles and their pixels) on
    /// top of it: only in the parts to be painted, as a system clips it. (A
    /// part forgotten keeps what it showed; in a new size it is black.)
    pub fn show(&self, buf: &BackBuffer, over: &[(Rect, Vec<u8>)]) {
        let mut all = buf.copy_rect(Rect { x: 0, y: 0, w: buf.w, h: buf.h });
        for (r, px) in over {
            for y in 0..r.h as usize {
                let to = ((r.y as usize + y) * buf.w as usize + r.x as usize) * 4;
                let n = r.w as usize * 4;
                all[to..to + n].copy_from_slice(&px[y * n..(y + 1) * n]);
            }
        }
        let whole = [Rect { x: 0, y: 0, w: buf.w, h: buf.h }];
        self.win.note(|s| {
            let mut now = s.shown.take().filter(|p| p.len() == all.len()).unwrap_or_else(|| vec![0; all.len()]);
            for r in self.parts.as_deref().unwrap_or(&whole) {
                let (x0, x1) = (r.x.clamp(0, buf.w), (r.x + r.w).clamp(0, buf.w));
                for y in r.y.max(0)..(r.y + r.h).min(buf.h) {
                    let at = |x: i32| (y as usize * buf.w as usize + x as usize) * 4;
                    now[at(x0)..at(x1)].copy_from_slice(&all[at(x0)..at(x1)]);
                }
            }
            s.shown = Some(now);
        });
    }

    /// Before the first frame: the strips and the canvas, no text.
    pub fn blank(&self, l: &Layout) {
        let _ = l;
        self.win.note(|s| s.shown = None);
    }

    /// Every pixel is handed over when this returns.
    pub fn flush(&self) {}

    pub fn end(self) {}
}

/// A folder of the test's own.
pub fn dirs() -> Option<Dirs> {
    None
}

/// This thread gives way to every other from now on.
pub fn give_way() {}

/// Have the system's parts that the first show needs loaded by then.
pub fn preload() {}

/// The names of the system's libraries loaded in this process now.
pub fn loaded_modules() -> Vec<String> {
    Vec::new()
}

/// The answer the test has put ready for this question.
pub fn ask(win: Win, question: &Ask) -> Answer {
    let mut answer = Answer::Cancelled;
    let modal = with_app(|a| a.modal);
    win.note(|s| {
        s.modal = modal;
        s.asked.push(question.clone());
        if let Some(a) = s.answers.pop_front() {
            answer = a;
        }
    });
    answer
}

pub fn reveal(path: &Path) -> bool {
    let _ = path;
    false
}

pub fn open_with_default(path: &Path) -> bool {
    let _ = path;
    false
}
