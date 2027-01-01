//! A window that isn't there: it writes down what it is asked, keeps what it
//! was given to show, and the tests post events to the viewer and look at its
//! back buffer. A second window (`Win::second`) is one of these too: `run`
//! serves it with the viewer's own, and a test tells it of the pointer and the
//! keys with `hear`.
#![allow(dead_code)] // (not all of it has a test yet)

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{channel, Sender};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use super::{Answer, Ask, Cursor, Dirs, Event, Msg, Second};
use crate::viewer::render::{BackBuffer, Layout, Rect};
use crate::viewer::ui::access::Parts;
use crate::viewer::ui::style::Wants;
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
    /// The time that `Paint::show` took in all: the test's own, not the viewer's.
    pub showing: Duration,
    pub paints: u32,
    /// `shown` isn't kept: for a measurement, which that would be part of.
    pub blind: bool,
    pub title: String,
    pub cursor: Cursor,
    pub captured: bool,
    /// Where the test says the pointer is.
    pub pointer: Option<(i32, i32)>,
    /// The text in the clipboard: each window's own here, never the user's.
    pub clipboard: Option<String>,
    pub in_front: bool,
    /// It hears neither pointer nor keys: a dialog is over it (`Win::dialog`).
    pub disabled: bool,
    /// It is maximised (its size the test sets, too).
    pub maximised: bool,
    /// How often its place was asked for, to be kept for the next start, and
    /// what it then says. (None: a test writes no window.ini.)
    pub places: u32,
    pub place: Option<placement::Saved>,
    /// It has gone: asked to close, and `app_events::closing` let it.
    pub closed: bool,
    /// The questions asked, and the answers the test has put ready.
    pub asked: Vec<Ask>,
    pub answers: VecDeque<Answer>,
    /// The answer to a question that was answered with `Later`; how often the
    /// viewer gave one up.
    pub late: Option<Answer>,
    pub given_up: u32,
    /// Linux, macOS: the questions go to the system's own dialogs.
    pub real: bool,
    /// What `App::modal` was during the last question; None: a handler had
    /// the viewer's state, and no question may be asked from one.
    pub modal: Option<bool>,
    /// A question's answer comes only when what waits for the window has been done,
    /// as with a system's own box, which runs the window's messages while it is up.
    pub box_runs: bool,
    /// How long each thing took that `run` had this window do, for those who
    /// ask: they put a list here.
    /// (And how many cycles of this thread's own.)
    pub took: Option<Vec<(Duration, u64)>>,
}

impl Seen {
    /// Another thread waits in `Win::send`.
    pub fn waited_for(&self) -> bool {
        !self.sent.is_empty()
    }
}

static WINDOWS: Mutex<BTreeMap<isize, Seen>> = Mutex::new(BTreeMap::new());
static POSTED: Condvar = Condvar::new();

thread_local! {
    /// What `os::wants` says on this thread: the test has set it (never what the user has).
    pub static WANTS: std::cell::Cell<Wants> = const { std::cell::Cell::new(Wants::NOTHING) };
}

pub fn wants() -> Wants {
    WANTS.get()
}

/// What is in a second window.
struct Other {
    win: Win,
    inside: Rc<RefCell<dyn Second>>,
    buf: Option<BackBuffer>,
    /// The window that hears nothing until this one has gone (`Win::dialog`).
    over: Option<Win>,
}

thread_local! {
    /// The second windows open on this thread.
    static SECONDS: RefCell<Vec<Other>> = const { RefCell::new(Vec::new()) };
}

/// The second windows open on this thread.
pub fn seconds() -> Vec<Win> {
    SECONDS.with_borrow(|all| all.iter().map(|o| o.win).collect())
}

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

    /// Whether it is a window that hasn't gone.
    pub fn there(self) -> bool {
        windows().get(&self.0).is_some_and(|s| !s.closed)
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
    /// painted, as a system's message loop does (for the second windows too),
    /// until `done` says so (true), or `limit` is over or the window has gone
    /// (false).
    pub fn run(self, limit: Duration, mut done: impl FnMut() -> bool) -> bool {
        let end = Instant::now() + limit;
        loop {
            if done() {
                return true;
            }
            if Instant::now() >= end || self.seen(|s| s.closed) {
                return false;
            }
            let others = seconds();
            let began = (Instant::now(), cycles());
            if self.step() || others.into_iter().any(|w| w != self && w.step()) {
                self.note(|s| s.took.iter_mut().for_each(|t| t.push((began.0.elapsed(), cycles() - began.1))));
                continue;
            }
            // (A timer is looked at every 5 ms: near enough.)
            let _ = POSTED.wait_timeout(windows(), Duration::from_millis(5));
        }
    }

    /// Handle the next thing that waits for this window. False: nothing does.
    fn step(self) -> bool {
        let sent = self.seen(|s| s.sent.pop_front());
        if let Some((f, tell)) = sent {
            f();
            let _ = tell.send(());
            return true;
        }
        let posted = self.seen(|s| s.posted.pop_front());
        let second = self.inside().is_some();
        if let Some(p) = posted {
            match p {
                Posted::Msg(Msg::Tool) if second => self.hear(Event::Tool),
                Posted::Msg(m) => app_events::message(self, m),
                Posted::Close if second => self.second_gone(),
                Posted::Close if app_events::closing() => {
                    let others = seconds();
                    others.into_iter().for_each(Win::second_gone);
                    self.gone();
                }
                Posted::Close => {}
            }
            return true;
        }
        if self.seen(|s| !s.invalid.is_empty()) {
            self.paint();
            return true;
        }
        let now = Instant::now();
        let due = self.seen(|s| {
            let t = s.timers.iter_mut().find(|t| t.2 <= now)?;
            t.2 = now + Duration::from_millis(t.1 as u64);
            Some(t.0)
        });
        match due {
            Some(id) if second => self.hear(Event::Timer(id)),
            Some(id) => app_events::timer(self, id),
            None => return false,
        }
        true
    }

    // ---------------------------------------------- a second window

    fn inside(self) -> Option<Rc<RefCell<dyn Second>>> {
        SECONDS.with_borrow(|all| all.iter().find(|o| o.win == self).map(|o| o.inside.clone()))
    }

    /// No box is up in front of it.
    pub fn enabled(self) -> bool {
        self.seen(|s| !s.disabled)
    }

    /// What a second window shows, for a screen reader. None: it is none, or busy.
    pub fn parts(self) -> Option<Parts> {
        let mut parts = Parts { of: 1, ..Parts::default() };
        self.inside()?.try_borrow().ok()?.parts(&mut parts);
        Some(parts)
    }

    /// Tell a second window of `event`: a test's pointer, wheel or key.
    pub fn hear(self, event: Event) {
        if let Some(i) = self.inside() {
            i.borrow_mut().hear(event);
        }
    }

    fn second_gone(self) {
        self.hear(Event::Closed);
        let over = SECONDS.with_borrow(|all| all.iter().find(|o| o.win == self).and_then(|o| o.over));
        SECONDS.with_borrow_mut(|all| all.retain(|o| o.win != self));
        if let Some(over) = over {
            over.note(|s| (s.disabled, s.in_front) = (false, true));
        }
        self.gone();
    }

    /// Paint what is to be painted. False: the viewer is busy.
    fn paint(self) -> bool {
        let Some(inside) = self.inside() else { return app_events::paint() };
        let (w, h) = self.client();
        let other = |f: &mut dyn FnMut(&mut Other)| SECONDS.with_borrow_mut(|all| all.iter_mut().filter(|o| o.win == self).for_each(f));
        let mut kept = None;
        other(&mut |o| kept = o.buf.take().filter(|b| (b.w, b.h) == (w, h)));
        let mut paint = Paint::begin(self);
        if kept.is_none() {
            paint.parts = None;
        }
        // (One rectangle around all, as Windows gives it.)
        let part = paint.parts.iter().flatten().copied().reduce(|a, b| {
            let (x, y) = (a.x.min(b.x), a.y.min(b.y));
            Rect { x, y, w: (a.x + a.w).max(b.x + b.w) - x, h: (a.y + a.h).max(b.y + b.h) - y }
        });
        if let Some(mut buf) = kept.or_else(|| BackBuffer::new(w, h)) {
            inside.borrow_mut().draw(&mut buf, part.unwrap_or(Rect { x: 0, y: 0, w, h }));
            paint.show(&buf, &[]);
            let mut buf = Some(buf);
            other(&mut |o| o.buf = buf.take());
        }
        paint.end();
        true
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

    /// Back as soon as the window's thread has looked: how long it lets one wait.
    pub fn ping(self) {
        self.on_its_thread(|| ());
    }

    /// Have `msg` handled on the window's thread and wait until it has been.
    pub fn send(self, msg: Msg) {
        self.on_its_thread(move || app_events::message(self, msg));
    }

    /// Draw this part of the client area again; None: all of it.
    pub fn invalidate(self, part: Option<Rect>) {
        assert!(self.0 != 0, "of no window: Windows would have every one on the screen drawn anew");
        self.note(|s| s.invalid.push(part));
    }

    /// Paint what was invalidated before this returns (nothing when nothing
    /// was): with the viewer's state free, as the paint needs it.
    pub fn update(self) {
        if self.0 != 0 && self.seen(|s| !s.invalid.is_empty()) && !self.paint() {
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
        windows().get(&self.0).and_then(|s| s.clipboard.clone())
    }

    /// Put `text` into the clipboard. False: it can't be had.
    pub fn set_clipboard(self, text: &str) -> bool {
        self.note(|s| s.clipboard = Some(text.into()));
        true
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
        windows().get(&self.0).is_some_and(|s| s.maximised)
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

    /// What the system's dialogs are to stand over.
    #[cfg(unix)]
    pub fn owner(self) -> super::dialogs::Owner {
        super::dialogs::Owner::None
    }

    /// How much of the screen the window is on a window may fill (all but
    /// the taskbar), in pixels.
    pub fn screen(self) -> (i32, i32) {
        windows().get(&self.0).map_or((0, 0), |s| s.screen)
    }

    /// A second window, in front of this one and gone with it: with a client
    /// area of `client` pixels, or what the screen has room for. `inside` draws
    /// it and hears its events. (`Win::second` in `win.rs` says more.)
    pub fn second(self, title: &str, client: (i32, i32), inside: Rc<RefCell<dyn Second>>) -> Option<Win> {
        let screen = self.screen();
        let win = Win::open((client.0.min(screen.0), client.1.min(screen.1)), self.dpi());
        win.seen(|s| {
            s.screen = screen;
            s.title = title.into();
            s.in_front = true;
            s.invalid.push(None);
        });
        self.note(|s| s.in_front = false);
        SECONDS.with_borrow_mut(|all| all.push(Other { win, inside, buf: None, over: None }));
        Some(win)
    }

    /// The same as a dialog: this window hears neither pointer nor keys until
    /// it has gone.
    pub fn dialog(self, title: &str, client: (i32, i32), inside: Rc<RefCell<dyn Second>>) -> Option<Win> {
        let win = self.second(title, client, inside)?;
        self.note(|s| s.disabled = true);
        SECONDS.with_borrow_mut(|all| all.iter_mut().filter(|o| o.win == win).for_each(|o| o.over = Some(self)));
        Some(win)
    }

    /// The window's place, to come back to at the next start.
    pub fn place(self) -> Option<placement::Saved> {
        let mut place = None;
        self.note(|s| {
            s.places += 1;
            place = s.place;
        });
        place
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
    /// top, right, bottom) as the rectangle suggested, or the one it has. (A
    /// second window: it draws itself anew, as `win.rs` has it do.)
    pub fn say_dpi(self, dpi: u32, to: Option<[i32; 4]>) {
        self.on_its_thread(move || {
            self.note(|s| s.dpi = dpi);
            if self.inside().is_some() {
                return self.note(|s| {
                    s.client = to.map_or(s.client, |[left, top, right, bottom]| (right - left, bottom - top));
                    s.invalid.push(None);
                });
            }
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
        if self.win.seen(|s| s.blind) {
            return;
        }
        let began = Instant::now();
        let whole = [Rect { x: 0, y: 0, w: buf.w, h: buf.h }];
        let size = buf.w as usize * buf.h as usize * 4;
        self.win.note(|s| {
            let mut now = s.shown.take().filter(|p| p.len() == size).unwrap_or_else(|| vec![0; size]);
            let parts = self.parts.as_deref().unwrap_or(&whole).iter();
            for r in parts.map(|r| chrome::clip(*r, whole[0])).filter(|r| r.w > 0) {
                // (Row by row: a system needs no copy of it all, which may be
                // refused when the memory runs out.)
                for y in r.y..r.y + r.h {
                    let mut line = buf.copy_rect(Rect { x: 0, y, w: buf.w, h: 1 });
                    for (o, px) in over.iter().filter(|(o, _)| (o.y..o.y + o.h).contains(&y)) {
                        let (to, n) = (o.x as usize * 4, o.w as usize * 4);
                        line[to..to + n].copy_from_slice(&px[(y - o.y) as usize * n..][..n]);
                    }
                    let (from, n) = (r.x as usize * 4, r.w as usize * 4);
                    now[y as usize * buf.w as usize * 4 + from..][..n].copy_from_slice(&line[from..from + n]);
                }
            }
            s.shown = Some(now);
            s.showing += began.elapsed();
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

/// What this thread has had of a CPU, by the time-stamp counter.
#[cfg(windows)]
pub fn cycles() -> u64 {
    #[link(name = "kernel32", kind = "raw-dylib")]
    extern "system" {
        fn GetCurrentThread() -> *mut core::ffi::c_void;
        fn QueryThreadCycleTime(thread: *mut core::ffi::c_void, cycles: *mut u64) -> i32;
    }
    let mut n = 0;
    // SAFETY: this thread's own pseudo-handle and a u64 to write.
    unsafe { QueryThreadCycleTime(GetCurrentThread(), &mut n) };
    n
}

#[cfg(not(windows))]
pub fn cycles() -> u64 {
    0
}

/// This thread gives way to every other from now on. (On Linux the tests
/// look whether it does.)
pub fn give_way() {
    #[cfg(target_os = "linux")]
    super::linux::give_way();
}

thread_local! {
    static FIRST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// This thread goes before the others from now on, or no longer. (Off Windows
/// it is only remembered: `winit::window::come_first`.)
pub fn come_first(on: bool) {
    FIRST.set(on);
    #[cfg(windows)]
    super::win::come_first(on);
}

/// Whether this thread was told to, and on Windows does.
pub fn comes_first() -> bool {
    #[cfg(windows)]
    assert_eq!(super::win::comes_first(), FIRST.get());
    FIRST.get()
}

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
    let (mut real, mut runs) = (false, false);
    win.note(|s| {
        s.modal = modal;
        s.asked.push(question.clone());
        (real, runs) = (s.real, s.box_runs);
    });
    if runs {
        // (A timer may be due again and again: no longer than that.)
        win.run(Duration::from_millis(50), || {
            let mut all = seconds();
            all.push(win);
            all.into_iter().all(|w| w.seen(|s| s.posted.is_empty() && s.invalid.is_empty()))
        });
    }
    win.note(|s| {
        if let Some(a) = s.answers.pop_front() {
            answer = a;
        }
    });
    #[cfg(unix)]
    if real {
        return super::dialogs::ask(win, question);
    }
    answer
}

/// What came of a question that was answered with `Later`.
#[cfg(test)]
pub fn answer(win: Win) -> Option<Answer> {
    #[cfg(unix)]
    if win.seen(|s| s.real) {
        return super::dialogs::answer(win);
    }
    win.seen(|s| s.late.take())
}

/// What is open is a file dialog: here the last question asked, unless it is a box.
#[cfg(test)]
pub fn file_dialog(win: Win) -> bool {
    #[cfg(unix)]
    if win.seen(|s| s.real) {
        return super::dialogs::file_dialog(win);
    }
    win.seen(|s| matches!(s.asked.last(), Some(Ask::Open { .. } | Ask::Folder { .. } | Ask::Save { .. })))
}

#[cfg(test)]
pub fn give_up(win: Win) {
    win.seen(|s| s.given_up += 1);
    #[cfg(unix)]
    if win.seen(|s| s.real) {
        return super::dialogs::give_up(win);
    }
    win.seen(|s| s.late = Some(Answer::Cancelled));
    win.post(Msg::Tool);
}

/// What was to be started outside the viewer, by all tests: each looks for its
/// own path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Started {
    Folder(PathBuf),
    Viewer(PathBuf),
    Program(PathBuf),
}

pub static STARTED: Mutex<Vec<Started>> = Mutex::new(Vec::new());

/// (A file that isn't there can't be opened, as with a system's own.)
fn start(what: fn(PathBuf) -> Started, path: &Path) -> Result<(), String> {
    // (Looked at first: a test that sees it started may take the file away.)
    let there = std::fs::metadata(path).map(drop).map_err(|_| "No such file".into());
    STARTED.lock().unwrap_or_else(|p| p.into_inner()).push(what(path.into()));
    there
}

pub fn reveal(path: &Path) -> Result<(), String> {
    start(Started::Folder, path)
}

pub fn open_in_viewer(path: &Path) -> Result<(), String> {
    start(Started::Viewer, path)
}

pub fn open_with_default(path: &Path) -> Result<(), String> {
    start(Started::Program, path)
}
