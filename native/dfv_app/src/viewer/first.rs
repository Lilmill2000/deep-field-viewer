//! The first frame drawn off the window's thread while the show runs, and
//! the ways of showing the window (PHASE4_DESIGN §3.5 and §3.7, task P4-5).
//!
//! `ShowWindow` takes the window's thread for 20 to 45 ms (activation,
//! focus, Windows' text-input DLLs). Until P4-5 the first frame was drawn
//! only after it returned, so a picture decoded before then waited for it.
//! Now, for the picture named at start, a `dfv-first` thread started just
//! before the show waits for the opener to hand the picture over, applies
//! the first frame's rule of §3.3 (the whole picture in, or the bands in at
//! 30 ms from `main`), and draws the fitted first frame into a back buffer
//! of its own, of the size the client area will have after the show. The
//! window's thread takes that buffer as its own when the show returns (or
//! when the thread says it is ready, `Msg::First`) and presents it: one
//! `SetDIBitsToDevice`. If the client area, the DPI or the store's resets
//! differ from what the frame was drawn for, the window draws it again
//! itself, as before. The pixels are the ones `App::render` draws for a
//! first frame (level 0 standing in for the level the view will draw from,
//! the screen colour conversion), by the same functions.
//!
//! Variants, chosen by measurement (P4-5; the commit body has the table).
//! `DFV_SHOW` and `DFV_LOST_PAINT` (read once, any mode) choose another one
//! for the bench, like `DFV_WORKERS`:
//! - `DFV_SHOW=activate` (a): `SetWindowPlacement` / `ShowWindow` with
//!   activation, as before; `noactivate` (b): shown without activation, the
//!   first frame presented, then `SetForegroundWindow`; `preload` (c): (a)
//!   with the DLLs Windows loads during the show loaded at `main` on a
//!   helper thread.
//! - `DFV_LOST_PAINT=repaint` (a): a repaint after the first composition
//!   (`DwmFlush`) puts a lost first paint on screen one composition later;
//!   `cloak` (b): the window is cloaked (`DWMWA_CLOAK`) from creation until
//!   its first frame is presented, so it appears with its picture;
//!   `present` (the default since FIX 1): (a), and until that composition
//!   the first frame presented again every `PRESENT_TICK`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use dfv_engine::{Frame, Store};

use super::colour::Screen;
use super::drawn::OnFrame;
use super::opener::Opener;
use super::os::{Msg, Win};
use super::render::{self, BackBuffer, Layout, CANVAS, WINDOW};
use super::ui::style;
use super::view::{Geom, View};

/// How the window is shown (`DFV_SHOW`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Show {
    Activate,
    NoActivate,
    Preload,
}

/// How a lost first paint is kept off the screen (`DFV_LOST_PAINT`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lost {
    Repaint,
    Cloak,
    Present,
}

/// The kept variants (P4-5's measurement, 20 local runs each on photo.jpg
/// and screenshot.png): shown without activation and activated after the
/// first frame, with the repaint after the first composition. Its show takes
/// 2.6 to 2.9 ms of the window's thread against 26 to 29 ms with activation,
/// so the first paint comes 10 to 22 ms earlier; foreground, active and
/// focused in 40 of 40, no lost paint. The preloaded DLLs (c) shortened the
/// show by 3 to 7 ms only and lost one paint in 20; the cloak put the window
/// on screen at 50 to 57 ms, past the 15 ms window target (3.7).
///
/// FIX 1 went back to (a), the activated show, by the bench's own samples
/// (12 runs each way locally, photo.jpg and screenshot.png maximised, with
/// `Lost::Present`): the show now takes about 10 ms, not 26 to 29, so the
/// first paint is the same for photo.jpg (35.8 against 34.5 ms) and 6 ms
/// later for screenshot.png, and the picture is on screen at the same time
/// (67.8 against 68.6, 67.9 against 66.0 ms, medians); with activation the
/// first paint itself survives the bench's read more often (lost 3 of 12
/// against 12 of 12 for photo.jpg). Shown without activation by a program
/// that is not in the foreground (the bench), a normal (not maximised)
/// window could not be put on top at all: the bench's `SetWindowPos(
/// HWND_TOPMOST)` never took, every photo.jpg run at 1366 x 768 ended
/// covered (as 45 of the 75 runs of P4-14's `--window` A/B, `p4-14-ab-pool2`
/// and `-pool4`, had).
pub const SHOW_DEFAULT: Show = Show::Activate;

/// FIX 1 (after Gate 4, GATE4.md 5.1). The first paint was lost under the
/// bench: its first read of the window's drawing surface (`GetDC(hwnd)` +
/// `BitBlt` from its own process, made as soon as the window is visible)
/// waits 15 to 30 ms after any viewer's show, and Windows drops what the
/// window paints while that read waits; the window keeps its first look
/// until a later paint. P4-5's paint, 10 ms after the show, falls inside
/// the read; Gate 3's, 25 ms or more after it, mostly did not. `Present`
/// presents the first frame again every `PRESENT_TICK` until the first
/// composition after the paint, so the picture is back as soon as the read
/// lets go (measured with the bench's own sampling; numbers in the commit
/// body and in `tests_native/test_viewer_first_on_screen.py`).
pub const LOST_DEFAULT: Lost = Lost::Present;

/// How often `Lost::Present` presents the first frame again.
pub const PRESENT_TICK: Duration = Duration::from_millis(12);

/// `PRESENT_TICK`, or `DFV_PRESENT_TICK_MS` (1 to 50, read once, any mode)
/// for the bench.
pub fn present_tick() -> Duration {
    static V: OnceLock<Duration> = OnceLock::new();
    *V.get_or_init(|| {
        std::env::var("DFV_PRESENT_TICK_MS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|ms| (1..=50).contains(ms))
            .map_or(PRESENT_TICK, Duration::from_millis)
    })
}

/// Longest `Lost::Present` goes on if the composition never comes
/// (`DwmFlush` fails at once without composition, so this is a backstop).
pub const PRESENT_FOR: Duration = Duration::from_millis(250);

/// `Lost::Present`: `repaint()` every `PRESENT_TICK` until `composed`
/// (set when `DwmFlush` returns after the first picture paint), or
/// `PRESENT_FOR`. The window coalesces the repaints it cannot take at once.
pub fn present_until(composed: &AtomicBool, repaint: impl Fn()) {
    let t = Instant::now();
    while !composed.load(Ordering::Acquire) && t.elapsed() < PRESENT_FOR {
        std::thread::sleep(present_tick());
        if composed.load(Ordering::Acquire) {
            break;
        }
        repaint();
    }
}

fn show_from(v: Option<&str>) -> Show {
    match v.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("activate") => Show::Activate,
        Some("noactivate") => Show::NoActivate,
        Some("preload") => Show::Preload,
        _ => SHOW_DEFAULT,
    }
}

fn lost_from(v: Option<&str>) -> Lost {
    match v.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("repaint") => Lost::Repaint,
        Some("cloak") => Lost::Cloak,
        Some("present") => Lost::Present,
        _ => LOST_DEFAULT,
    }
}

/// `DFV_SHOW`, read once.
pub fn show_variant() -> Show {
    static V: OnceLock<Show> = OnceLock::new();
    *V.get_or_init(|| show_from(std::env::var("DFV_SHOW").ok().as_deref()))
}

/// `DFV_LOST_PAINT`, read once.
pub fn lost_variant() -> Lost {
    static V: OnceLock<Lost> = OnceLock::new();
    *V.get_or_init(|| lost_from(std::env::var("DFV_LOST_PAINT").ok().as_deref()))
}

/// The variants' names, for the trace and the pipe.
pub fn variant_name() -> String {
    let s = match show_variant() {
        Show::Activate => "activate",
        Show::NoActivate => "noactivate",
        Show::Preload => "preload",
    };
    let l = match lost_variant() {
        Lost::Repaint => "repaint",
        Lost::Cloak => "cloak",
        Lost::Present => "present",
    };
    format!("{s}+{l}")
}

/// What the first frame is drawn for: the client area after the show and its DPI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub w: i32,
    pub h: i32,
    pub dpi: u32,
    /// The strips' own dpi and colour, as the user has set them.
    pub strips: (u32, [u8; 3]),
}

impl Target {
    /// Asked on the window's thread, which knows what the user has set.
    pub fn new(w: i32, h: i32, dpi: u32) -> Target {
        Target { w, h, dpi, strips: (style::strip_dpi(w, dpi), style::strips(WINDOW)) }
    }
}

impl Target {
    /// The canvas for the view maths, without a picture.
    fn geom(&self) -> Geom {
        let c = Layout::new(self.w, self.h, self.dpi).canvas;
        super::cache::Canvas { w: c.w, h: c.h, dpi: self.dpi }.geom(0, 0)
    }
}

/// A first frame drawn off the window's thread.
pub struct Drawn {
    pub token: u64,
    pub target: Target,
    pub layout: Layout,
    pub buf: BackBuffer,
    pub view: View,
    /// Canvas rows drawn, and those drawn from a stand-in level
    /// (`App::fallback`; none since P4-6: the level itself is drawn).
    pub drawn: Vec<bool>,
    pub fallback: Vec<bool>,
    /// Canvas rows drawn from the load's coarse look (PHASE4_DESIGN 6.7):
    /// not `drawn`, the window's `preview_rows`.
    pub under: Vec<bool>,
    /// Per canvas row, the row it holds by nearest-row fill (PHASE4_DESIGN
    /// 8.2), or `render::NOT_FILLED`: the window's `filled`.
    pub filled: Vec<u32>,
    /// The store's resets when the rows were read.
    pub resets: u64,
    /// The resampling time (ms), for the trace's `scale_ms`.
    pub ms: f64,
}

enum State {
    /// The thread waits for the picture, or for the first frame's rule.
    Waiting,
    /// The thread draws: the window waits for `Msg::First`.
    Drawing,
    Ready(Box<Drawn>),
    /// Taken, given up, or the window drew the first frame itself.
    Over,
}

/// What `claim` gives the window.
pub enum Claim {
    /// The frame, drawn: present it (or draw again if it does not fit).
    Ready(Box<Drawn>),
    /// Being drawn: `Msg::First` comes when it is.
    Pending,
    /// The window draws the first frame itself (the thread was stopped, or
    /// gave up, or never started).
    Mine,
}

pub struct First {
    state: Mutex<State>,
    target: Mutex<Target>,
    /// The window drew the first frame itself: the thread stops.
    over: AtomicBool,
    /// The thread has the picture and draws its rows as they come.
    painting: AtomicBool,
    /// The window wants the frame now: the thread draws what is in and hands it over.
    asap: AtomicBool,
    /// Why the thread gave up ("" while it has not).
    why: Mutex<&'static str>,
}

impl First {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The window has another size or DPI than it was asked for with: the
    /// frame is drawn for that. (Linux and macOS, where a window is made larger
    /// by the desktop, and only after it was made. Windows says it before.)
    #[cfg(any(test, not(windows)))]
    pub fn aim(&self, opener: &Opener, target: Target) {
        opener.canvas.tell(&target.geom());
        *self.target.lock().unwrap_or_else(|p| p.into_inner()) = target;
    }

    fn aimed(&self) -> Target {
        *self.target.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Why the thread gave up ("" while it has not).
    pub fn why(&self) -> &'static str {
        *self.why.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Ready to be presented now.
    pub fn ready(&self) -> bool {
        matches!(*self.lock(), State::Ready(_))
    }

    /// The thread gave up (or its frame was taken): the window draws.
    pub fn over(&self) -> bool {
        matches!(*self.lock(), State::Over)
    }

    /// The window wants the first frame now. A thread that has the picture
    /// and is drawing its rows is asked to hand over what is in at once (it
    /// keeps the same rule as the window, so it is awake now or within the
    /// next band); one that has not got the picture yet is stopped, and the
    /// window draws the first frame itself.
    pub fn claim(&self, opener: &Opener) -> Claim {
        let mut g = self.lock();
        match std::mem::replace(&mut *g, State::Over) {
            State::Ready(d) => Claim::Ready(d),
            State::Drawing => {
                *g = State::Drawing;
                Claim::Pending
            }
            State::Waiting if self.painting.load(Ordering::Acquire) => {
                *g = State::Waiting;
                self.asap.store(true, Ordering::Release);
                Claim::Pending
            }
            // The picture is handed over and the thread is about to paint
            // it (its buffer may still be in the making): it hands over at
            // once, or gives up and posts; either way `Msg::First` comes.
            State::Waiting if opener.first_handed(opener.token()) => {
                *g = State::Waiting;
                self.asap.store(true, Ordering::Release);
                Claim::Pending
            }
            State::Waiting => {
                self.over.store(true, Ordering::Release);
                drop(g);
                opener.wake();
                Claim::Mine
            }
            State::Over => Claim::Mine,
        }
    }
}

/// Start the `dfv-first` thread for the picture named at start: it tells
/// `win` (`Msg::First`) once its frame is ready (or it gave up). `started` is
/// `main`'s instant, `first_ms` the 30 ms rule.
pub fn start(opener: &'static Opener, target: Target, win: Win, started: Instant, first_ms: f64) -> Option<Arc<First>> {
    if target.w <= 0 || target.h <= 0 {
        return None;
    }
    opener.canvas.tell(&target.geom());
    let first = Arc::new(First {
        state: Mutex::new(State::Waiting),
        target: Mutex::new(target),
        over: AtomicBool::new(false),
        painting: AtomicBool::new(false),
        asap: AtomicBool::new(false),
        why: Mutex::new(""),
    });
    let f = first.clone();
    opener.arm_first();
    let spawned = std::thread::Builder::new().name("dfv-first".into()).spawn(move || {
        let made = run(opener, &f, started, first_ms);
        opener.disarm_first();
        let mut g = f.lock();
        // A thread that gave up while waiting says so too (`Over`), so a
        // window that asked for its frame (`Claim::Pending`) draws it
        // itself on `Msg::First` instead of waiting for nothing.
        if matches!(*g, State::Drawing | State::Waiting) {
            *g = match made {
                Some(d) => State::Ready(Box::new(d)),
                None => State::Over,
            };
        }
        drop(g);
        win.post(Msg::First);
    });
    match spawned {
        Ok(_) => {
            super::steps::spawned();
            Some(first)
        }
        Err(_) => {
            opener.disarm_first();
            None
        }
    }
}

/// The thread gave up: why (the pipe's `first_miss`).
fn gave(f: &First, why: &'static str) -> Option<Drawn> {
    *f.why.lock().unwrap_or_else(|p| p.into_inner()) = why;
    None
}

fn run(opener: &Opener, f: &First, started: Instant, first_ms: f64) -> Option<Drawn> {
    let stop = || f.over.load(Ordering::Acquire);
    let mut target = f.aimed();
    // The buffer, its strips and canvas first: they need only the target,
    // and its pages are faulted in while the picture is opened.
    let Some(blank) = Blank::new(target) else { return gave(f, "buffer") };
    let Some((token, store, frame, colour)) = opener.wait_handed(Duration::from_secs(10), &stop) else { return gave(f, "not handed") };
    let mut p = {
        // Painting from here on: the window asks for the frame instead of
        // drawing it itself (`claim`).
        let g = f.lock();
        if !matches!(*g, State::Waiting) {
            return gave(f, "taken before painting");
        }
        let p = Painter::new(&store, blank, target);
        f.painting.store(true, Ordering::Release);
        drop(g);
        p
    };
    // The first frame's rule (§3.3): the whole picture in, or at `first_ms`
    // from main the bands in by then. Meanwhile the rows whose picture rows
    // are in are drawn as they come (at most every `PASS_MS`), so that once
    // the rule is met only the last bands are left to draw.
    let mut seen = 0;
    let mut drawn_at = 0;
    let mut last = Instant::now() - Duration::from_secs(1);
    loop {
        if stop() {
            return gave(f, "stopped");
        }
        let now = f.aimed();
        if now != target {
            let Some(blank) = Blank::new(now) else { return gave(f, "buffer") };
            (p, target, drawn_at) = (Painter::new(&store, blank, now), now, 0);
        }
        let st = store.status();
        let elapsed = started.elapsed().as_secs_f64() * 1e3;
        // A coarse look at the whole picture (a progressive JPEG's DC look,
        // PHASE4_DESIGN 6.7) is shown as soon as it is in; a spread load
        // (8.1) once its first pass is in (`Status::look_in`).
        if st.done()
            || (elapsed >= first_ms && st.look_in())
            || st.coarse().is_some()
            || f.asap.load(Ordering::Acquire)
        {
            break;
        }
        let version = st.version();
        let since = last.elapsed().as_secs_f64() * 1e3;
        if version != drawn_at && st.bands_left() < st.bands() && since >= PASS_MS {
            p.pass(&store, &frame, colour.as_deref());
            drawn_at = version;
            last = Instant::now();
            continue;
        }
        let mut wait = if elapsed < first_ms { first_ms - elapsed } else { 50.0 };
        if version != drawn_at {
            wait = wait.min(PASS_MS - since);
        }
        seen = st.wait_change(seen, Duration::from_secs_f64(wait.max(0.1) / 1e3));
        if started.elapsed() > Duration::from_secs(10) {
            return gave(f, "10 s");
        }
    }
    {
        let mut g = f.lock();
        if !matches!(*g, State::Waiting) {
            return gave(f, "taken before drawing");
        }
        *g = State::Drawing;
    }
    p.pass(&store, &frame, colour.as_deref());
    super::steps::stamp(super::steps::Step::FirstFrameDrawn);
    Some(p.finish(token, target))
}

/// The least time between two passes of the first frame while the picture
/// comes in (ms).
const PASS_MS: f64 = 0.5;

/// The fitted first frame of a store for a target, drawn in passes: the
/// strips and the canvas in their colours, then the canvas rows whose
/// picture rows are in, each once, as `App::first_frame` and
/// `App::draw_new_rows` draw them before any level is built (the level the
/// view draws from, made from level 0 as it is drawn: `App::render`, P4-6).
pub struct Painter {
    layout: Layout,
    buf: BackBuffer,
    view: View,
    /// Which of its pixels are drawn from.
    on: OnFrame,
    done: Vec<AtomicBool>,
    /// Rows drawn from the load's coarse look (not `done`).
    under: Vec<AtomicBool>,
    /// Rows filled from the nearest drawn row (a spread load, 8.2).
    filled: Vec<u32>,
    resets: u64,
    ms: f64,
}

/// A back buffer for a target with its strips and canvas in their colours.
pub struct Blank {
    layout: Layout,
    buf: BackBuffer,
}

impl Blank {
    pub fn new(target: Target) -> Option<Blank> {
        let (dpi, colour) = target.strips;
        let layout = Layout::new(target.w, target.h, dpi);
        let mut buf = BackBuffer::new(target.w, target.h)?;
        buf.fill(layout.toolbar, colour);
        buf.fill(layout.status, colour);
        buf.fill(layout.canvas, CANVAS);
        Some(Blank { layout, buf })
    }
}

impl Painter {
    pub fn new(store: &Store, blank: Blank, target: Target) -> Painter {
        let Blank { layout, buf } = blank;
        let header = store.header();
        let c = layout.canvas;
        let g = super::cache::Canvas { w: c.w, h: c.h, dpi: target.dpi }.geom_of(header);
        let view = View::fitted(&g);
        let on = OnFrame::new(header, &view, (g.cw, g.ch));
        let done = (0..c.h.max(0)).map(|_| AtomicBool::new(false)).collect();
        let under = (0..c.h.max(0)).map(|_| AtomicBool::new(false)).collect();
        let filled = vec![render::NOT_FILLED; c.h.max(0) as usize];
        Painter { layout, buf, view, on, done, under, filled, resets: store.status().resets(), ms: 0.0 }
    }

    /// Draw the canvas rows not drawn yet whose picture rows are in. A road
    /// that gave up and draws its rows again (the store's resets) starts
    /// the canvas again, as `App::draw_new_rows` does.
    pub fn pass(&mut self, store: &Store, frame: &Frame, colour: Option<&Screen>) {
        let t = Instant::now();
        let status = store.status();
        let c = self.layout.canvas;
        let resets = status.resets();
        if resets != self.resets {
            self.resets = resets;
            self.buf.fill(c, CANVAS);
            for d in self.done.iter().chain(&self.under) {
                d.store(false, Ordering::Relaxed);
            }
            self.filled.fill(render::NOT_FILLED);
        }
        let todo: Vec<AtomicBool> = self.done.iter().map(|d| AtomicBool::new(!d.load(Ordering::Relaxed))).collect();
        let rows = todo.iter().filter(|t| t.load(Ordering::Relaxed)).count();
        if rows > 0 {
            let cols = c.w.max(0) as usize;
            // Level k (`level_for`) made from level 0 as it is drawn: the
            // stored level's pixels, with no level built (P4-6).
            // (A picture shown from its file's mapping lets go of the rows
            // drawn: `draw_from_level0`, PHASE4_DESIGN 6.1.)
            let on = self.on;
            let workers = dfv_engine::work::draw_workers(rows, cols, on.zoom);
            let stride = self.buf.stride();
            render::draw_from_level0(frame, status, on.halved, false, &on.view, self.buf.pixels(), stride, c, (0, cols), &todo, &self.done, workers, colour);
        }
        // The rows not in yet: the load's coarse look underneath, once each
        // (`App::render` draws it so too).
        if let Some(look) = status.coarse() {
            let wanted: Vec<AtomicBool> = self
                .done
                .iter()
                .zip(&self.under)
                .map(|(d, u)| AtomicBool::new(!d.load(Ordering::Relaxed) && !u.load(Ordering::Relaxed)))
                .collect();
            if wanted.iter().any(|w| w.load(Ordering::Relaxed)) {
                let stride = self.buf.stride();
                render::draw_coarse(&look, &self.view, self.buf.pixels(), stride, c, &wanted, &self.under, colour);
            }
        }
        // A spread load (8.2): the rows not in from the nearest that is
        // (`App::render` fills so too).
        if status.spread() && !status.done() {
            let drawn: Vec<bool> = self.done.iter().map(|d| d.load(Ordering::Relaxed)).collect();
            let under: Vec<bool> = self.under.iter().map(|u| u.load(Ordering::Relaxed)).collect();
            let stride = self.buf.stride();
            let h = store.header().height;
            render::fill_rows(self.buf.pixels(), stride, c, &self.view, h, &drawn, &under, &mut self.filled);
        }
        self.ms += t.elapsed().as_secs_f64() * 1e3;
    }

    pub fn finish(self, token: u64, target: Target) -> Drawn {
        let drawn: Vec<bool> = self.done.iter().map(|d| d.load(Ordering::Relaxed)).collect();
        // Drawn from level k itself (halved on the fly): no row stands in.
        let fallback: Vec<bool> = vec![false; drawn.len()];
        let under: Vec<bool> = self.under.iter().map(|u| u.load(Ordering::Relaxed)).collect();
        let filled = self.filled;
        Drawn { token, target, layout: self.layout, buf: self.buf, view: self.view, drawn, fallback, under, filled, resets: self.resets, ms: self.ms }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variant_switches() {
        assert_eq!(show_from(None), SHOW_DEFAULT);
        assert_eq!(show_from(Some("activate")), Show::Activate);
        assert_eq!(show_from(Some(" NoActivate ")), Show::NoActivate);
        assert_eq!(show_from(Some("preload")), Show::Preload);
        assert_eq!(show_from(Some("junk")), SHOW_DEFAULT);
        assert_eq!(lost_from(None), LOST_DEFAULT);
        assert_eq!(lost_from(Some("cloak")), Lost::Cloak);
        assert_eq!(lost_from(Some("repaint")), Lost::Repaint);
        assert_eq!(lost_from(Some("present")), Lost::Present);
        assert_eq!(LOST_DEFAULT, Lost::Present);
        assert_eq!(lost_from(Some("")), LOST_DEFAULT);
    }

    /// The desktop gives the window another size than it was asked for with,
    /// and says so while the picture is opened: the frame is for that size.
    #[test]
    fn a_new_size_before_the_frame() {
        let dir = super::super::app_start::pictures("first_aim", &[("1.tif", 2000, 1000, [200, 30, 40])]);
        let opener: &'static Opener = Box::leak(Box::new(Opener::new()));
        let win = Win::open((900, 641), 96);
        opener.set_hold(true);
        opener.want(dir.join("1.tif"));
        let f = start(opener, Target::new(900, 641, 96), win, Instant::now(), 1e6).unwrap();
        let to = Target::new(700, 500, 144);
        f.aim(opener, to);
        opener.set_hold(false);
        let end = Instant::now() + Duration::from_secs(20);
        while !f.ready() {
            assert!(Instant::now() < end && !f.over(), "{}", f.why());
            std::thread::sleep(Duration::from_millis(1));
        }
        let Claim::Ready(d) = f.claim(opener) else { panic!("not ready") };
        assert_eq!((d.target, d.buf.w, d.buf.h, d.layout), (to, 700, 500, Layout::new(700, 500, 144)));
        assert!(d.drawn.len() == d.layout.canvas.h as usize && d.drawn.iter().all(|r| *r));
        drop(d);
        let _ = std::fs::remove_dir_all(dir);
    }
}

// ------------------------------------------------------------------ the lost-paint check (test mode)

/// The screen at the composition after the first picture paint against
/// what that paint presented.
#[derive(Clone, Copy)]
struct Check {
    /// Canvas px whose colour differs at all, and by more than `FAR` in a
    /// channel (a lost paint leaves the colour of what was there before:
    /// far off; a later paint of the same picture from a zoom level
    /// differs by a level or two).
    differ: u64,
    far: u64,
    px: u64,
    /// Paints of the window between the first one and the capture.
    paints_between: u64,
    painted: f64,
    flushed: f64,
    captured: f64,
}

static CHECK: Mutex<Option<Check>> = Mutex::new(None);

/// A channel this far off is not the picture (`Check::far`).
pub const FAR: u8 = 24;

/// The window's paints that presented the back buffer (the check's `paints_between`).
pub static PAINTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Test mode (P4-5, PHASE4_DESIGN §12 item 1): right after the first
/// `DwmFlush` that follows the first picture paint, and before the repaint
/// that would hide a lost paint, the canvas as the screen shows it
/// (`Win::on_screen`) is compared with `want`, the canvas the paint
/// presented (BGRX rows, `c.w` px each). Runs on the repaint thread.
pub fn check_screen(win: Win, c: render::Rect, want: &[u8], painted: f64, paints: u64) {
    let flushed = super::trace::now();
    if c.w <= 0 || c.h <= 0 {
        return;
    }
    let Some(mut cap) = win.on_screen(c) else { return };
    let captured = super::trace::now();
    let paints_between = PAINTS.load(Ordering::Acquire).saturating_sub(paints);
    let got = cap.pixels();
    let n = (c.w as usize * c.h as usize).min(want.len() / 4).min(got.len() / 4);
    let (mut differ, mut far) = (0u64, 0u64);
    for i in 0..n {
        let (a, b) = (&got[i * 4..i * 4 + 3], &want[i * 4..i * 4 + 3]);
        if a != b {
            differ += 1;
            if a.iter().zip(b).any(|(x, y)| x.abs_diff(*y) > FAR) {
                far += 1;
            }
        }
    }
    *CHECK.lock().unwrap_or_else(|p| p.into_inner()) =
        Some(Check { differ, far, px: n as u64, paints_between, painted, flushed, captured });
}

/// The pipe's `first_on_screen`: null until checked.
pub fn check_json() -> String {
    match *CHECK.lock().unwrap_or_else(|p| p.into_inner()) {
        None => "null".into(),
        Some(c) => format!(
            r#"{{"differ":{},"far":{},"px":{},"paints_between":{},"painted":{:.6},"flushed":{:.6},"captured":{:.6}}}"#,
            c.differ, c.far, c.px, c.paints_between, c.painted, c.flushed, c.captured
        ),
    }
}
