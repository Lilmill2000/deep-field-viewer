//! The viewer's start and end, the same on every system (PHASE3_DESIGN §3.1;
//! P6-V1). The system's part (`win32::run`) makes the window and shows it, and
//! calls these in between, in this order: `Traced::begin`, `Start::read`,
//! `Start::make_app`, `Start::created`, `Start::before_show`, `Start::shown`,
//! its message loop, `Start::end`.

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use super::app_events::update;
use super::opener::{Opener, Trigger};
use super::os::{self, Win};
use super::render::Layout;
use super::tools::slot::Tools;
use super::trace::{Clock, Tracer};
use super::view::View;
use super::{
    arrows, base_name, cache, chrome, env_is, first, fullscreen, opener, placement, region, remote, steps, title,
    trace, with_app, words, App, Request, Startup, ACTIVATE_MS, ACTIVATE_TIMER, APP, FIRST_MS, FIRST_TIMER,
    UNCLOAK_MS, UNCLOAK_TIMER,
};

/// What the start-up steps are written down for (P4-1).
#[derive(Default)]
pub(super) struct Traced {
    /// `DFV_TRACE`: only the name; the file is opened by the trace thread
    /// after the first paint.
    path: Option<OsString>,
    /// `DFV_SIM_EXIT_AT` (`sim_exit`).
    exit_at: Option<steps::Step>,
}

impl Traced {
    /// The first thing of all: the steps are stamped only when traced (or a
    /// floor run).
    pub(super) fn begin() -> Traced {
        let path: Option<OsString> = std::env::var_os("DFV_TRACE").filter(|v| !v.is_empty());
        let exit_at = std::env::var("DFV_SIM_EXIT_AT").ok().and_then(|v| steps::Step::exit_point(&v));
        steps::init(path.is_some() || exit_at.is_some());
        steps::stamp(steps::Step::Main);
        let traced = Traced { path, exit_at };
        traced.sim_exit(steps::Step::Main);
        traced
    }

    /// `DFV_SIM_EXIT_AT=main|created|shown` (P4-1, PHASE4_DESIGN 3.1): at that
    /// step, write the steps line (when traced) and end the process at once:
    /// the floor of start-up for this exe.
    fn sim_exit(&self, here: steps::Step) {
        if self.exit_at != Some(here) {
            return;
        }
        if let Some(p) = &self.path {
            let list = steps::list();
            let main = list.first().map_or(f64::NAN, |s| s.t);
            let name = match here {
                steps::Step::ShowEnd => "shown",
                s => s.name(),
            };
            let line = trace::steps_line(trace::process_created(), main, Some(name), &steps::json(&list), &steps::show_messages_json());
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
                use std::io::Write;
                let _ = f.write_all(line.as_bytes());
            }
        }
        std::process::exit(0);
    }
}

/// What is known before there is a window: the file named, the switches, the
/// settings; its decoding is under way.
pub(super) struct Start {
    traced: Traced,
    /// The file named on the command line (§2.1).
    path: Option<PathBuf>,
    main_entered: f64,
    process_created: f64,
    clock: Clock,
    started: Instant,
    /// `FIRST_MS`, but for a test that wants the whole picture in the first frame.
    first_ms: f64,
    opener: &'static Opener,
    cache: &'static cache::Cache,
    request: Option<Request>,
    test_mode: bool,
    test_dpi: Option<u32>,
    remote: remote::Remote,
    /// `DFV_TEST_SIZE` (test mode only): the client size asked for.
    pub(super) test_size: Option<(i32, i32)>,
    /// The window's place the last time (not with `test_size`).
    pub(super) saved: Option<placement::Saved>,
    /// Windows' fade-in is turned off.
    pub(super) fade_off: bool,
    /// Enlarged pictures are smooth.
    smooth: bool,
    /// The file that came later, and when (`name`).
    #[cfg(any(test, target_os = "macos"))]
    named: std::cell::OnceCell<(PathBuf, Request, Instant)>,
}

/// `DFV_TEST_SIZE=WxH`: a client size of at least 1 x 1.
fn test_size() -> Option<(i32, i32)> {
    let v = std::env::var("DFV_TEST_SIZE").ok()?;
    let (w, h) = v.trim().split_once(['x', 'X'])?;
    let (w, h) = (w.trim().parse::<i32>().ok()?, h.trim().parse::<i32>().ok()?);
    (w > 0 && h > 0 && w <= 16384 && h <= 16384).then_some((w, h))
}

impl Start {
    /// Steps 2 and 3 of §3.1: the decode thread at once, then window.ini.
    pub(super) fn read(traced: Traced, path: Option<PathBuf>) -> Start {
        let main_entered = trace::now();
        let clock = Clock::new();
        let started = Instant::now();
        // P4-2: the small-PC CPU cap (DFV_SIM_CPU, hidden; one variable read)
        // before any picture is drawn, a preview included.
        dfv_engine::budget::apply_sim_cpu();
        // 2. The decode thread (the opener's), at once.
        let opener = opener::get();
        let test_mode = env_is("DFV_TEST", "1");
        if first::show_variant() == first::Show::Preload {
            // Show variant c (P4-5): the show's DLLs mapped before it needs them.
            os::preload();
        }
        if test_mode {
            // DFV_TEST_BAND_MS (test mode only): bands in order, each one late (bands.rs).
            if let Some(ms) =
                std::env::var("DFV_TEST_BAND_MS").ok().and_then(|v| v.trim().parse::<u64>().ok()).filter(|&ms| ms > 0 && ms <= 10_000)
            {
                opener.set_band_ms(ms);
            }
            // DFV_TEST_SPREAD=1 (test mode only): band-by-band pictures of any
            // size load in the spread order (PHASE4_DESIGN 8.1).
            if env_is("DFV_TEST_SPREAD", "1") {
                opener.set_spread(true);
            }
            // DFV_TEST_HOLD_RAW=1 (test mode only): a RAW's real decode waits
            // until the pipe's `hold_raw` releases it, so the preview can be looked at.
            if env_is("DFV_TEST_HOLD_RAW", "1") {
                opener.set_hold_raw(true);
            }
        }
        let request = path.as_ref().map(|p| Request {
            token: opener.want(p.clone()),
            trigger: Trigger::Argv,
            file: p.to_string_lossy().into_owned(),
            at: main_entered,
        });
        let process_created = trace::process_created();
        // 3. window.ini: the place and the fade switch.
        let settings = placement::read();
        steps::stamp(steps::Step::Ini);
        // Decision 7 (2026-12-13): no fade by default. DFV_NO_FADE=0 or
        // `fade=windows` keeps Windows' fade; DFV_NO_FADE=1 wins over window.ini.
        let fade_off = if env_is("DFV_NO_FADE", "1") {
            true
        } else if env_is("DFV_NO_FADE", "0") {
            false
        } else {
            !settings.fade_on
        };
        // The next-picture cache (§9).
        let prefetch_on = !settings.prefetch_off && !env_is("DFV_NO_PREFETCH", "1");
        let test_size = if test_mode { test_size() } else { None };
        // DFV_TEST_DPI=n (test mode only): the layout and fonts at n dpi (the
        // port of the colour test's QT_SCALE_FACTOR=1.5 run).
        let test_dpi = if test_mode {
            std::env::var("DFV_TEST_DPI").ok().and_then(|v| v.trim().parse::<u32>().ok()).filter(|d| (48..=480).contains(d))
        } else {
            None
        };
        // The Remote Desktop rule (§12a): one user32 call; DFV_TEST_REMOTE=1
        // (test mode only) forces it on.
        let remote = remote::Remote::new(test_mode && env_is("DFV_TEST_REMOTE", "1"));
        Start {
            traced,
            path,
            main_entered,
            process_created,
            clock,
            started,
            first_ms: FIRST_MS,
            opener,
            cache: cache::get(opener, prefetch_on),
            request,
            test_mode,
            test_dpi,
            remote,
            test_size,
            saved: if test_size.is_some() { None } else { settings.saved },
            fade_off,
            smooth: !settings.smooth_off,
            #[cfg(any(test, target_os = "macos"))]
            named: Default::default(),
        }
    }

    /// The file named, what was asked for with it, and since when it is waited for: by
    /// the command line, or else by `name`.
    fn named(&self) -> (Option<&PathBuf>, Option<&Request>, Instant) {
        #[cfg(any(test, target_os = "macos"))]
        if let Some((path, request, at)) = self.named.get() {
            return (Some(path), Some(request), *at);
        }
        (self.path.as_ref(), self.request.as_ref(), self.started)
    }

    /// Finder names its file only once the event loop runs, though before there is a window:
    /// from here on all is as if it had been on the command line.
    #[cfg(any(test, target_os = "macos"))]
    pub(super) fn name(&self, path: PathBuf) {
        let token = self.opener.want(path.clone());
        let request = Request { token, trigger: Trigger::Argv, file: path.to_string_lossy().into_owned(), at: trace::now() };
        if self.named.set((path, request, Instant::now())).is_ok() {
            self.make_app();
        }
    }

    /// The viewer's state, before there is a window; the line says
    /// `Opening …` when a file is named.
    pub(super) fn make_app(&self) {
        APP.with(|a| *a.borrow_mut() = Some(App::new(self)));
        if let Some(p) = self.named().0 {
            // `open_path` (1861-1863): drawn once text may be (§3.5).
            with_app(|a| {
                a.say(words::opening(&base_name(p)));
                a.chrome.texts.bar = chrome::LoadBar { visible: true, busy: true, value: 0, phase: 0, still: false };
                a.goes_first();
            });
        }
    }

    /// 5. What the window is titled when it is made.
    pub(super) fn title(&self) -> String {
        title(self.named().0.map(|p| p.as_path()))
    }

    /// The window exists (hidden).
    pub(super) fn created(&self, win: Win) {
        let window_created = trace::now();
        steps::stamp(steps::Step::Created);
        self.traced.sim_exit(steps::Step::Created);
        with_app(|a| {
            a.win = win;
            a.startup.window_created = window_created;
        });
    }

    /// P4-5: the first frame is drawn off this thread while the show runs, for
    /// the client area the window will have once shown. (Once: on Linux and
    /// macOS it is known before there is a window, and this called then.)
    pub(super) fn draw_first(&self, win: Win, client: impl FnOnce() -> (i32, i32)) {
        let (path, _, since) = self.named();
        if path.is_none() || self.traced.exit_at.is_some() || with_app(|a| a.first.is_some()) == Some(true) {
            return;
        }
        let (w, h) = client();
        let dpi = with_app(|a| {
            a.win = win;
            a.dpi()
        });
        let f = first::start(self.opener, first::Target::new(w, h, dpi.unwrap_or(96)), win, since, self.first_ms);
        with_app(|a| a.first = f);
    }

    /// The last before the show. `client`: the client area's size the window
    /// will have once shown.
    pub(super) fn before_show(&self, win: Win, client: impl FnOnce() -> (i32, i32)) {
        if self.test_mode && self.traced.path.is_some() {
            // The DLLs Windows loads during the show are the difference (P4-1).
            let m = os::loaded_modules();
            with_app(|a| a.modules_before_show = Some(m));
        }
        self.draw_first(win, client);
        if first::lost_variant() == first::Lost::Cloak {
            // Lost-paint variant b: shown cloaked, uncloaked by the first frame's paint.
            win.cloak(true);
            with_app(|a| a.cloaked = true);
            win.timer(UNCLOAK_TIMER, UNCLOAK_MS);
        }
        steps::show_begin();
    }

    /// The window is on the screen (`activated`: with the keyboard).
    pub(super) fn shown(&self, win: Win, activated: bool) {
        let window_shown = trace::now();
        steps::show_end();
        self.traced.sim_exit(steps::Step::ShowEnd);
        with_app(|a| {
            a.startup.window_shown = window_shown;
            if !activated {
                a.activate_pending = true;
            }
        });
        if !activated {
            win.timer(ACTIVATE_TIMER, ACTIVATE_MS);
        }
        // 8. The decode thread may post now; the 30 ms rule from main_entered.
        self.opener.publish(win);
        steps::stamp(steps::Step::Published);
        // P4-5: the first frame, if the `dfv-first` thread has it, presented now.
        update(win, with_app(|a| a.on_first()));
        let (path, _, since) = self.named();
        if path.is_none() {
            // The empty canvas is the first frame (§6.6; its text comes with P3-4).
            update(win, with_app(|a| a.first_frame()));
        } else {
            let left = self.first_ms - since.elapsed().as_secs_f64() * 1e3;
            if left >= 10.0 {
                win.timer(FIRST_TIMER, left.ceil() as u32);
            } else {
                // A timer would come a whole tick late (10 ms at the least,
                // and Windows' 15.6 ms clock): look now, once the queue's
                // messages before it are handled.
                win.timer_now(FIRST_TIMER);
            }
        }
    }

    /// The window is gone and its message loop over.
    pub(super) fn end(&self) {
        // The process ends right after.
        let tracer = put_away().and_then(|mut app| {
            let t = app.tracer.take();
            // The pictures are left for the OS to free.
            std::mem::forget(app);
            t
        });
        if let Some(mut t) = tracer {
            // The steps line (P4-1): every step stamped, after the pictures' lines.
            t.raw(trace::steps_line(
                self.process_created,
                self.main_entered,
                None,
                &steps::json(&steps::list()),
                &steps::show_messages_json(),
            ));
            t.finish(Duration::from_millis(500));
        }
    }
}

/// The viewer's state, taken out for good: its tools have gone (`Drop`: they
/// stop their threads), and a load still running is told to stop.
fn put_away() -> Option<App> {
    // (Nothing is borrowed while they go; the topmost first.)
    while let Some(Some(tool)) = with_app(|a| a.tools.open.pop()) {
        drop(tool);
    }
    let mut app = APP.with(|a| a.borrow_mut().take())?;
    if let Some(p) = app.picture.take() {
        app.retire_picture(p);
    }
    Some(app)
}

impl App {
    /// The viewer as it is before its window exists.
    fn new(start: &Start) -> App {
        let (path, request, _) = start.named();
        let path = path.map(|p| std::path::absolute(p).unwrap_or_else(|_| p.clone()));
        App {
            win: Win::default(),
            smooth: start.smooth,
            smooth_here: None,
            clock: start.clock,
            startup: Startup { process_created: start.process_created, main_entered: start.main_entered, ..Default::default() },
            fade_off: start.fade_off,
            test_mode: start.test_mode,
            picture: None,
            open_error: None,
            opened: None,
            loaded: None,
            ahead: None,
            opener: start.opener,
            cache: start.cache,
            hit_after: None,
            pending_path: path.clone(),
            paging_from: path,
            page_asked: 0,
            page_key: None,
            looking: Default::default(),
            request: request.cloned(),
            loaded_note: String::new(),
            fail_text: None,
            shot: None,
            next_seq: 0,
            arrows: [arrows::Arrow::new(-1), arrows::Arrow::new(1)],
            arrow_hot: None,
            arrow_down: None,
            rest_timer: false,
            fade_timer: false,
            in_canvas_last: false,
            last_pointer: None,
            pointer_override: None,
            pointer_real: false,
            want_dialog: false,
            drop_on: false,
            view: View::default(),
            buf: None,
            spare: None,
            layout: Layout::new(0, 0, 96),
            tools: Tools::default(),
            drawn: Vec::new(),
            resets_seen: 0,
            frame_made: false,
            complete: false,
            bands_timer: false,
            first_due: false,
            first_paint_done: None,
            full_paint_done: None,
            last_paint: None,
            // (Paints are lost only on Windows.)
            repaint_asked: cfg!(not(any(windows, test))),
            first: None,
            first_adopted: false,
            first_miss: "",
            activate_pending: false,
            cloaked: false,
            scale_ms: 0.0,
            modules: None,
            modules_before_show: None,
            mem_peak: Vec::new(),
            tracer: start.traced.path.clone().map(Tracer::new),
            test_size: start.test_size,
            pending_boxes: Vec::new(),
            boxes: Vec::new(),
            pipe: false,
            dumps: 0,
            drag: None,
            levels_cleared: 0,
            full_draws: 0,
            shifts: 0,
            fallback_rows: 0,
            fallback: Vec::new(),
            last_render_ms: 0.0,
            pan_log: Vec::new(),
            chrome: chrome::Chrome::new(),
            text_ready: false,
            styled: super::ui::style::wanted().0,
            tracking: false,
            busy_timer: false,
            empty_text: None,
            hovers: 0,
            regions: region::Regions::default(),
            region_drawn: false,
            after_first_done: false,
            late_boxes: Vec::new(),
            test_dpi: start.test_dpi,
            pending_preview: None,
            waiting: None,
            preview_rows: Vec::new(),
            filled: Vec::new(),
            fill_changed: Vec::new(),
            coarse_for: None,
            colour_override: None,
            full: false,
            bar: fullscreen::Bar::new(),
            want_full: false,
            watch_timer: false,
            slide_timer: false,
            foreground_override: false,
            modal: false,
            remote: start.remote,
            scrolls: 0,
            held_rows: None,
            rows_presented: None,
            cap_timer: false,
            last_tick: None,
            row_presents: Vec::new(),
            dpi_seen: None,
            dpi_changes: 0,
            taskbar: None,
            icons: [0, 0],
            ctrl_override: false,
        }
    }
}

#[cfg(test)]
impl Start {
    /// As `read`, for a test: an opener and a (closed) cache of its own, no
    /// window.ini, no switches.
    pub(super) fn of_test(path: Option<PathBuf>) -> Start {
        let opener: &'static Opener = Box::leak(Box::new(Opener::new()));
        let main_entered = trace::now();
        let request = path.as_ref().map(|p| Request {
            token: opener.want(p.clone()),
            trigger: Trigger::Argv,
            file: p.to_string_lossy().into_owned(),
            at: main_entered,
        });
        Start {
            traced: Traced::default(),
            path,
            main_entered,
            process_created: main_entered,
            clock: Clock::new(),
            started: Instant::now(),
            first_ms: FIRST_MS,
            opener,
            cache: Box::leak(Box::new(cache::Cache::new(opener, false))),
            request,
            test_mode: false,
            test_dpi: None,
            remote: remote::Remote { on: false, forced: false, checks: 0 },
            test_size: None,
            saved: None,
            fade_off: true,
            // (Where a test says where the settings are: `FOLDER`.)
            smooth: !placement::read().smooth_off,
            named: Default::default(),
        }
    }
}

/// The viewer on a null window, this test thread's until it is dropped. One at
/// a time: `bands::POSTED` and `PREVIEWS_IN` are the process's.
#[cfg(test)]
pub(super) struct Viewer {
    pub(super) win: Win,
    start: Start,
    _alone: std::sync::MutexGuard<'static, ()>,
}

#[cfg(test)]
impl Viewer {
    /// The whole start, as `win32::run` does it, with this client area at 96 dpi.
    pub(super) fn open(path: Option<PathBuf>, client: (i32, i32)) -> Viewer {
        Viewer::open_at(path, client, 96)
    }

    /// The same, reading ahead.
    pub(super) fn open_ahead(path: PathBuf, client: (i32, i32)) -> Viewer {
        let read = || {
            let start = Start::of_test(Some(path));
            Start { cache: Box::leak(Box::new(cache::Cache::new(start.opener, true))), ..start }
        };
        Viewer::start(read, client, 96, true, || ())
    }

    pub(super) fn open_at(path: Option<PathBuf>, client: (i32, i32), dpi: u32) -> Viewer {
        Viewer::start(|| Start::of_test(path), client, dpi, true, || ())
    }

    /// The same at 96 dpi; `showing` is what happens while the system shows
    /// the window, which then has the keyboard or not (`activated`). The first
    /// frame waits for the whole picture: after 30 ms it would have only what
    /// is in by then, as much as a busy PC has read.
    pub(super) fn show(path: PathBuf, client: (i32, i32), activated: bool, showing: impl FnOnce()) -> Viewer {
        Viewer::start(|| Start { first_ms: 1e6, ..Start::of_test(Some(path)) }, client, 96, activated, showing)
    }

    /// The same with the file named only once the viewer is there, as Finder does it.
    pub(super) fn named(path: PathBuf, client: (i32, i32)) -> Viewer {
        let read = || {
            let start = Start::of_test(None);
            start.make_app();
            start.name(path);
            start
        };
        Viewer::start(read, client, 96, true, || ())
    }

    fn start(read: impl FnOnce() -> Start, client: (i32, i32), dpi: u32, activated: bool, showing: impl FnOnce()) -> Viewer {
        static ALONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let alone = ALONE.lock().unwrap_or_else(|p| p.into_inner());
        let start = read();
        start.make_app();
        let win = Win::open(client, dpi);
        win.title(&start.title());
        start.created(win);
        start.before_show(win, || client);
        showing();
        start.shown(win, activated);
        Viewer { win, start, _alone: alone }
    }

    /// What `win32::run` does last. (What is left of the viewer is never freed.)
    pub(super) fn run_out(self) {
        self.start.end();
    }

    /// The viewer's state, between two events.
    pub(super) fn app<R>(&self, f: impl FnOnce(&mut App) -> R) -> R {
        with_app(f).expect("no handler runs")
    }

    /// The window's messages, until `done`; no longer than 20 s (the threads that
    /// read ahead get the least of a busy PC: `tries`).
    pub(super) fn until(&self, what: &str, mut done: impl FnMut(&mut App) -> bool) {
        self.until_so(what, || with_app(&mut done) == Some(true));
    }

    fn until_so(&self, what: &str, mut done: impl FnMut() -> bool) {
        let began = std::time::Instant::now();
        while !self.win.run(Duration::from_millis(100), &mut done) {
            let over = self.win.seen(|s| s.closed) || crate::tries::over_for_one_that_gives_way(began, Duration::from_secs(20));
            assert!(!over, "never came: {what}, after {:?}", began.elapsed());
        }
    }

    /// Until the picture `name` is loaded and on screen, and nothing waits.
    pub(super) fn until_shown(&self, name: &str) {
        self.until(name, |a| {
            let here = a.picture.as_ref().is_some_and(|p| base_name(&p.store.header().path) == name);
            here && a.loaded.is_some() && a.complete && a.after_first_done && a.hit_after.is_none()
        });
        let win = self.win;
        self.until_so("nothing waits", || win.seen(|s| s.posted.is_empty() && s.invalid.is_empty()));
    }

    /// The viewer is closed, and `dir` goes (its pictures were in use till now).
    pub(super) fn end(self, dir: PathBuf) {
        drop(self);
        // (Within 2 s; the threads that read them come to their end when the PC lets them:
        // what was being read ahead is let go of when its thread has its next turn.)
        let began = std::time::Instant::now();
        while std::fs::remove_dir_all(&dir).is_err() {
            assert!(!crate::tries::over_for_one_that_gives_way(began, Duration::from_secs(2)), "something still has {} open after {:?}", dir.display(), began.elapsed());
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// The colour the window shows at client (x, y): red, green, blue.
    pub(super) fn colour_at(&self, x: i32, y: i32) -> [u8; 3] {
        self.win.seen(|s| {
            let px = s.shown.as_ref().expect("a frame shown");
            let i = (y as usize * s.client.0 as usize + x as usize) * 4;
            [px[i + 2], px[i + 1], px[i]]
        })
    }
}

#[cfg(test)]
impl Drop for Viewer {
    fn drop(&mut self) {
        // Its threads' messages are refused from here on.
        self.win.gone();
        // (As `Start::end`, but its pictures' files are to be free.)
        if let Some(app) = put_away() {
            app.cache.drop_all();
            let (opener, began) = (app.opener, std::time::Instant::now());
            drop(app);
            // (A picture handed over as the window went, or still on its way to it.)
            loop {
                let now = opener.counts();
                let none = opener.take().is_empty();
                opener.taken();
                if none && !now.running || now.hold || now.hold_raw || began.elapsed() > Duration::from_secs(10) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        super::bands::POSTED.store(false, std::sync::atomic::Ordering::Release);
        super::PREVIEWS_IN.lock().unwrap_or_else(|p| p.into_inner()).clear();
    }
}

/// A folder of the test's own with the pictures named, each `w` x `h` of one
/// colour.
#[cfg(test)]
pub(super) fn pictures(test: &str, of: &[(&str, u32, u32, [u8; 3])]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("dfv-null-{test}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for &(name, w, h, colour) in of {
        std::fs::write(dir.join(name), tiff(w, h, |_, _| colour)).unwrap();
    }
    dir
}

/// A TIFF file, not compressed: read by the engine itself.
#[cfg(test)]
pub(super) fn tiff(w: u32, h: u32, pixel: impl Fn(u32, u32) -> [u8; 3]) -> Vec<u8> {
    let mut t = b"II*\0\x08\0\0\0\x09\0".to_vec();
    let mut tag = |id: u16, kind: u16, n: u32, v: u32| {
        t.extend([id.to_le_bytes(), kind.to_le_bytes()].concat());
        t.extend([n.to_le_bytes(), v.to_le_bytes()].concat());
    };
    // The bits' three numbers are at 122, after the tags; the rows at 128.
    tag(256, 4, 1, w);
    tag(257, 4, 1, h);
    tag(258, 3, 3, 122);
    tag(259, 3, 1, 1);
    tag(262, 3, 1, 2);
    tag(273, 4, 1, 128);
    tag(277, 3, 1, 3);
    tag(278, 4, 1, h);
    tag(279, 4, 1, w * h * 3);
    t.extend([0, 0, 0, 0, 8, 0, 8, 0, 8, 0]);
    assert_eq!(t.len(), 128);
    t.extend((0..h).flat_map(|y| (0..w).map(move |x| (x, y))).flat_map(|(x, y)| pixel(x, y)));
    t
}
