//! What the window hears, and the loop: `win32::run` and its window procedure
//! on winit. The viewer's part of it is `app_start` and `app_events`; here
//! winit's events become their calls, in the order Windows gives its messages.
//!
//! winit hands over all that has come since the last time, then asks what to
//! wait for (`about_to_wait`): there everything that was posted meanwhile, the
//! painting and the timers have their turn (`settle`). So ten turns of the wheel
//! that came at once are one picture.

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use ::winit::application::ApplicationHandler;
use ::winit::data_transfer::{DataTransferId, TypeHint, TypedData};
use ::winit::dpi::{PhysicalPosition, PhysicalSize};
use ::winit::event::{DeviceEvent, DeviceId, ElementState, KeyEvent, MouseButton, StartCause, WindowEvent};
use ::winit::event_loop::{ActiveEventLoop, AsyncRequestSerial, ControlFlow, DeviceEvents, DndAction, EventLoop};
use ::winit::keyboard::ModifiersState;
use ::winit::window::WindowId;

use super::super::{Cursor, Event, Key, Mods, Msg, Pointer};
use super::hands::{self, Clicks, Turns};
use super::place;
#[cfg(target_os = "macos")]
use super::system;
use super::window::{self, other, state, window, wins, with_loop, within, Paint, Posted, State, Win};
use crate::viewer::app_start::{Start, Traced};
use crate::viewer::render::{BackBuffer, Rect};
#[cfg(target_os = "macos")]
use crate::viewer::env_is;
use crate::viewer::{app_events, steps, with_app};

/// The viewer from its start to its end, with the file named if one was: the
/// exit code.
pub fn run(path: Option<PathBuf>) -> i32 {
    // The same order as on Windows: the decode thread first of all.
    let traced = Traced::begin();
    #[cfg(target_os = "linux")]
    super::super::text_linux::warm(|| {
        FIRST.on_its_thread(|| {
            with_app(|a| a.font_came());
        })
    });
    // (Without it the first words wait for the font: a test looks how long.)
    #[cfg(target_os = "macos")]
    if !(env_is("DFV_TEST", "1") && env_is("DFV_TEST_NO_WARM", "1")) {
        super::super::mac_text::warm();
    }
    let start = Rc::new(Start::read(traced, path));
    let event_loop = match connect() {
        Ok(l) => l,
        Err(why) => {
            crate::tell(&crate::words::no_screen(&why));
            return crate::EXIT_NO_WINDOW;
        }
    };
    steps::stamp(steps::Step::Class);
    window::begin(event_loop.create_proxy());
    STARTED.set(Some(start.clone()));
    #[cfg(target_os = "linux")]
    {
        super::super::linux::when_lost(&event_loop.owned_display_handle(), x11_lost);
        sctk_adwaita::when_told(window::wake);
    }
    #[cfg(target_os = "macos")]
    system::begin();
    start.make_app();
    let failed = Rc::new(RefCell::new(None));
    let ran = event_loop.run_app(Box::new(Handler::new(start.clone(), failed.clone())));
    window::all_gone();
    #[cfg(all(target_os = "macos", not(test)))]
    super::probe_mac::told("the loop is over".into());
    end();
    let said = match (failed.take(), ran) {
        (Some(why), _) => crate::words::no_window(&why),
        (None, Err(e)) => crate::words::screen_lost(&words_of(e)),
        (None, Ok(())) => return 0,
    };
    crate::tell(&said);
    1
}

thread_local! {
    static STARTED: RefCell<Option<Rc<Start>>> = const { RefCell::new(None) };
}

/// What comes after the loop, once: also where the process ends without going back to `run`.
pub(super) fn end() {
    if let Some(start) = STARTED.take() {
        start.end();
    }
    #[cfg(all(target_os = "macos", not(test)))]
    super::probe_mac::last_words();
}

/// The X server has gone, and the process ends after this (`linux::when_lost`): what
/// `run` does after the loop, so that a save under way is told to stop.
#[cfg(target_os = "linux")]
fn x11_lost() {
    if STARTED.with_borrow(|s| s.is_none()) {
        return;
    }
    // (It was a call of the viewer's own: that can't be broken off for this.)
    if with_app(|_| ()).is_some() {
        end();
    }
    crate::tell(&crate::words::screen_lost("the X server has gone"));
}

/// The screen's server: Wayland's where there is one, else X11's.
#[cfg(target_os = "linux")]
fn connect() -> Result<EventLoop, String> {
    use super::super::linux::has_keyboard;
    use ::winit::platform::x11::EventLoopBuilderExtX11;

    let set = |name: &str| std::env::var_os(name).is_some_and(|v| !v.is_empty());
    let wayland = set("WAYLAND_DISPLAY") || set("WAYLAND_SOCKET");
    let first = match has_keyboard(!wayland).and_then(|()| EventLoop::new().map_err(words_of)) {
        Err(why) if wayland && set("DISPLAY") => why,
        done => return done,
    };
    // (Wayland is named, but nobody answers: after `sudo`, from a session that
    // has ended, or without its library.)
    let x11 = has_keyboard(true).and_then(|()| EventLoop::builder().with_x11().build().map_err(words_of));
    x11.map_err(|e| format!("{first}; {e}"))
}

/// (Without winit's own menu, which it would hang in place of ours.)
#[cfg(target_os = "macos")]
fn connect() -> Result<EventLoop, String> {
    use ::winit::platform::macos::EventLoopBuilderExtMacOS;
    EventLoop::builder().with_default_menu(false).build().map_err(words_of)
}

/// What went wrong, without the place in winit's own code ("os error at
/// /…/event_loop.rs:234: …") it puts before it.
fn words_of(e: impl std::fmt::Display) -> String {
    let all = e.to_string();
    let words = all.rsplit_once(".rs:").and_then(|(_, rest)| rest.split_once(": ")).map_or(&*all, |(_, words)| words);
    words.trim_end_matches('.').to_string()
}

/// What the user's hand does over one window.
#[derive(Default)]
struct Hand {
    /// The buttons held, a bit for each.
    down: u8,
    /// It let go of the window while a button was held: the viewer hears of
    /// that after the release.
    outside: bool,
    clicks: Clicks,
    wheel: Turns,
}

struct Handler {
    start: Rc<Start>,
    /// Why there is no window.
    failed: Rc<RefCell<Option<String>>>,
    held: ModifiersState,
    hands: BTreeMap<isize, Hand>,
    /// Where the pointer moved to last, not told yet: of many moves that come
    /// together the viewer hears the last.
    moved: Option<(Win, i32, i32)>,
    /// What was dropped, asked for and not here yet.
    dropped: Option<(Win, DataTransferId)>,
    /// Ctrl+V asked for the clipboard, and until when that is waited for;
    /// the keys since then wait in their order.
    pasting: Option<(AsyncRequestSerial, Instant)>,
    keys: VecDeque<(Win, Key, Mods, bool)>,
    /// The screen the first window was planned for, while its true scale hasn't been
    /// told (Wayland).
    planned: Option<place::Screen>,
    /// winit has told us why it woke.
    heard: bool,
    /// When to look for what it has no word for (X11).
    look_by: Option<Instant>,
}

/// The viewer's own window. (A second one has the next number.)
pub(super) const FIRST: Win = Win(1);

/// How long everything but the user's hands may go on before winit is asked
/// for what they did.
const TURN: Duration = Duration::from_millis(8);

/// How long a window that is minimised while the viewer is at work may go unnoticed.
const LOOK: Duration = Duration::from_millis(100);

/// How long a paste waits for the program that has the text.
const PASTE: Duration = Duration::from_secs(1);

impl Handler {
    fn new(start: Rc<Start>, failed: Rc<RefCell<Option<String>>>) -> Handler {
        Handler {
            start,
            failed,
            held: ModifiersState::empty(),
            hands: BTreeMap::new(),
            moved: None,
            dropped: None,
            pasting: None,
            keys: VecDeque::new(),
            planned: None,
            heard: true,
            look_by: None,
        }
    }

    /// Where the window goes and how large it is, on one of `screens`.
    fn plan(&self, screens: &[place::Screen], places: bool) -> place::Plan {
        let mut plan = place::plan(self.start.saved, screens, places);
        if let Some(size) = self.start.test_size {
            (plan.client, plan.at) = (size, None);
        }
        // (Maximised it isn't seen so large, but goes back to it.)
        let (w, h) = plan.client;
        state(FIRST, |s| s.normal = self.start.saved.map(|s| Rect { w, h, ..s.normal }));
        plan
    }

    /// The first window's true DPI is there: the size it is to have, if it was planned
    /// with another. Only once: later it is the user who changes it.
    /// (None as well where the scale of the screen was certain, and is this one: `place::Scale`.)
    fn told_scale(&mut self, dpi: u32) -> Option<(i32, i32)> {
        let on = self.planned.take().filter(|s| s.dpi != dpi)?;
        Some(self.plan(&[place::Screen { dpi, ..on }], false).client)
    }

    /// The window. The first frame is drawn by its own thread meanwhile, for the
    /// size asked for: nearly always it is the one that comes.
    fn open(&mut self, el: &dyn ActiveEventLoop) -> Result<(), String> {
        let start = self.start.clone();
        let (screens, x11) = (window::screens(el), window::x11(el));
        FIRST.made(State::new((0, 0), 96, &start.title()));
        let plan = self.plan(&screens, x11);
        state(FIRST, |s| (s.size, s.dpi) = (place::Size::new(plan.client), plan.on.dpi));
        start.draw_first(FIRST, || plan.client);
        let later = plan.maximised && x11;
        let mut look = window::looks(el, &start.title(), plan.client, plan.on.scale(), None).with_maximized(plan.maximised && !later).with_visible(!later);
        if let Some((x, y)) = plan.at {
            look = look.with_position(PhysicalPosition::new(x, y));
        }
        let made = el.create_window(look).map_err(words_of)?;
        #[cfg(target_os = "linux")]
        if later {
            super::super::linux::maximised_at_once(&*made);
            made.set_visible(true);
        }
        window::opened(FIRST, made, Some(&plan.on), None);
        if !x11 && (FIRST.dpi() != plan.on.dpi || state(FIRST, |s| s.scale.is_foretold()) == Some(true)) {
            self.planned = Some(plan.on);
            // (100% is what it has until it is told.)
            if let Some(size) = Some(FIRST.dpi()).filter(|d| *d != 96 && *d != plan.on.dpi).and_then(|d| self.told_scale(d)) {
                ask_size(FIRST, size);
                state(FIRST, |s| s.size = place::Size::new(s.size.real));
            }
        }
        start.created(FIRST);
        // (It may have another size already: maximised, on Wayland.)
        app_events::sized(FIRST);
        window::show_on(FIRST)?;
        steps::stamp(steps::Step::Dwm);
        start.before_show(FIRST, || FIRST.client());
        start.shown(FIRST, true);
        Ok(())
    }

    fn mods(&self) -> Mods {
        hands::mods(self.held)
    }

    fn hand(&mut self, win: Win) -> &mut Hand {
        self.hands.entry(win.0).or_default()
    }

    fn hear(&mut self, win: Win, event: WindowEvent) {
        if by_hand(&event) && state(win, |s| s.disabled) == Some(true) {
            let tried = match &event {
                WindowEvent::PointerButton { state, .. } => *state == ElementState::Pressed,
                WindowEvent::KeyboardInput { event, is_synthetic, .. } => event.state == ElementState::Pressed && !is_synthetic && !event.repeat,
                e => matches!(e, WindowEvent::CloseRequested | WindowEvent::DragDropped { .. }),
            };
            if tried {
                window::dialog_first(win);
            }
            return;
        }
        if !matches!(event, WindowEvent::PointerMoved { .. }) {
            self.tell_move();
            // (What the hand does is meant for the size it sees.)
            if by_hand(&event) {
                settled(win);
            }
        }
        match event {
            WindowEvent::RedrawRequested => {
                redraw(win);
                at_once(win);
            }
            WindowEvent::SurfaceResized(size) => {
                if !second(win) && state(win, |s| s.size.real != s.scale.size(size.into())) == Some(true) {
                    self.planned = None;
                }
                resized(win, size);
                at_once(win);
            }
            WindowEvent::Moved(_) => {
                state(win, |s| s.shifted = true);
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                let dpi = place::dpi_of(scale_factor);
                state(win, |s| s.scale.told());
                let size = if second(win) { None } else { self.told_scale(dpi) };
                if win.dpi() != dpi || size.is_some() {
                    scaled(win, dpi, size);
                }
            }
            WindowEvent::Occluded(hidden) => {
                state(win, |s| s.covered = hidden);
                #[cfg(target_os = "macos")]
                window::look(win, None);
            }
            WindowEvent::Focused(front) => {
                state(win, |s| s.front = front);
                // (It comes with a window that is shown again, too.)
                #[cfg(target_os = "linux")]
                window::look(win);
                if !front {
                    self.hand(win).clicks.forget();
                }
                if !second(win) {
                    app_events::front_changed();
                }
            }
            WindowEvent::CloseRequested => close(win),
            WindowEvent::ModifiersChanged(m) => self.held = m.state(),
            WindowEvent::KeyboardInput { event, is_synthetic: false, .. } if event.state == ElementState::Pressed => {
                #[cfg(all(target_os = "macos", not(test)))]
                super::probe_mac::told("key".into());
                self.key(win, &event);
            }
            WindowEvent::PointerMoved { position, primary: true, .. } => {
                let (x, y) = pixel(win, position);
                state(win, |s| s.pointer = Some((x, y)));
                if self.moved.is_some_and(|m| m.0 != win) {
                    self.tell_move();
                }
                self.moved = Some((win, x, y));
            }
            WindowEvent::PointerEntered { position, primary: true, .. } => {
                let at = pixel(win, position);
                state(win, |s| s.pointer = Some(at));
                self.hand(win).outside = false;
            }
            WindowEvent::PointerLeft { primary: true, .. } => self.left(win),
            WindowEvent::PointerButton { state: is, position, button, primary: true, .. } => {
                if let Some(b) = button.mouse_button() {
                    self.button(win, is == ElementState::Pressed, pixel(win, position), b);
                }
            }
            WindowEvent::MouseWheel { delta, .. } => self.wheel(win, hands::turned(delta, win.dpi() as f64 / 96.0)),
            WindowEvent::PinchGesture { delta, .. } => self.wheel(win, hands::pinched(delta)),
            WindowEvent::DragEntered { id, .. } => {
                with_loop(|el| el.set_valid_dnd_actions(id, &[DndAction::Copy]));
            }
            WindowEvent::DragDropped { id, .. } => {
                let asked = with_loop(|el| el.fetch_data_transfer(id, &TypeHint::UriList).is_ok());
                self.dropped = (asked == Some(true)).then_some((win, id));
            }
            WindowEvent::DataTransferReceived { id, serial, value } => self.received(id, serial, &*value),
            _ => {}
        }
    }

    // -------------------------------------------------------------- the pointer

    fn tell_move(&mut self) {
        let Some((win, x, y)) = self.moved.take() else { return };
        settled(win);
        let (mods, buttons) = (self.mods(), self.hand(win).down != 0);
        if second(win) {
            tell(win, Event::Pointer { what: Pointer::Move, x, y, mods });
        } else {
            app_events::moved(win, x, y, buttons, mods);
        }
        shape(win);
    }

    fn button(&mut self, win: Win, down: bool, at: (i32, i32), button: MouseButton) {
        let bit = match button {
            MouseButton::Left => 1,
            MouseButton::Right => 2,
            MouseButton::Middle => 4,
            _ => return,
        };
        let (left, mods, dpi, (x, y)) = (bit == 1, self.mods(), win.dpi(), at);
        state(win, |s| s.pointer = Some(at));
        let hand = self.hand(win);
        hand.down = if down { hand.down | bit } else { hand.down & !bit };
        let again = down && left && hand.clicks.press(Instant::now(), at, dpi);
        if !left {
            hand.clicks.forget();
        }
        if second(win) {
            if !left {
                return;
            }
            state(win, |s| s.captured = down);
            let what = match (down, again) {
                (true, false) => Pointer::Press,
                (true, true) => Pointer::DoubleClick,
                (false, _) => Pointer::Release,
            };
            tell(win, Event::Pointer { what, x, y, mods });
        } else if again {
            app_events::double_clicked(win, x, y, mods);
        } else if down {
            app_events::pressed(win, x, y, left, mods);
        } else {
            app_events::released(win, x, y, left, mods);
        }
        if self.hand(win).outside && state(win, |s| s.captured) != Some(true) {
            self.left(win);
        } else {
            shape(win);
        }
    }

    /// The pointer left the window. While a button is held it still tells where
    /// it is, and the viewer hears of this only after the release. (But Wayland
    /// says it then only when it took the pointer away, and no release comes.)
    fn left(&mut self, win: Win) {
        let (held, taken) = state(win, |s| (s.captured, s.waits)).unwrap_or_default();
        let hand = self.hand(win);
        hand.outside = held && hand.down != 0 && !taken;
        if hand.outside {
            return;
        }
        if taken {
            hand.down = 0;
        }
        if held && second(win) {
            state(win, |s| s.captured = false);
        } else if held {
            win.capture(false);
        }
        state(win, |s| s.pointer = None);
        if second(win) {
            tell(win, Event::Left);
        } else {
            app_events::left();
        }
    }

    fn wheel(&mut self, win: Win, turned: f64) {
        let delta = self.hand(win).wheel.add(turned);
        let (mods, at) = (self.mods(), state(win, |s| s.pointer).flatten());
        let Some((x, y)) = at.filter(|_| delta != 0) else { return };
        if second(win) {
            tell(win, Event::Wheel { x, y, delta, mods });
        } else {
            app_events::wheel(win, x, y, delta, mods);
        }
    }

    // -------------------------------------------------------------- the keys

    fn key(&mut self, win: Win, event: &KeyEvent) {
        let mut mods = self.mods();
        // (Test only: `modifiers` says Ctrl is down.)
        mods.ctrl |= with_app(|a| a.ctrl_override) == Some(true);
        for key in hands::keys(event, self.held, mods.ctrl) {
            if key == Key::Char('v') && mods.ctrl && self.pasting.is_none() {
                let asked = with_loop(|el| el.fetch_data_transfer(el.clipboard().ok()??, &TypeHint::Plaintext).ok());
                self.pasting = asked.flatten().map(|serial| (serial, Instant::now() + PASTE));
            }
            self.keys.push_back((win, key, mods, event.repeat));
        }
        if self.pasting.is_none() {
            self.tell_keys(None);
        }
    }

    /// The keys that waited, the first of them with the clipboard's text.
    fn tell_keys(&mut self, mut text: Option<String>) {
        while let Some((win, key, mods, repeat)) = self.keys.pop_front() {
            window::PASTED.set(text.take());
            if second(win) {
                tell(win, Event::Key { key, mods, repeat });
            } else {
                app_events::key(win, key, mods, repeat);
            }
            window::PASTED.set(None);
        }
    }

    /// What was asked for is here: the clipboard's text or the files dropped.
    fn received(&mut self, id: DataTransferId, serial: AsyncRequestSerial, value: &dyn TypedData) {
        // (Not all of it yet: this comes again.)
        let waits = |e: &std::io::Error| e.kind() == std::io::ErrorKind::WouldBlock;
        if self.pasting.is_some_and(|p| p.0 == serial) {
            let text = value.try_as_string();
            if !text.as_ref().is_err_and(waits) {
                self.pasting = None;
                self.tell_keys(text.ok());
            }
        } else if let Some((win, _)) = self.dropped.filter(|d| d.1 == id) {
            let uris = value.try_as_uris();
            if !uris.as_ref().is_err_and(waits) {
                self.dropped = None;
                let files = hands::files(&uris.unwrap_or_default());
                if !second(win) && !files.is_empty() {
                    app_events::dropped(files);
                }
            }
        }
    }

    // -------------------------------------------------------------- the loop

    /// Is a window minimised, or on another desktop? X11 says so, but winit has no word
    /// for it, and nothing can be seen of that but that it woke for no reason. While it
    /// wakes for others the question is asked now and then, and once after the last.
    #[cfg(target_os = "linux")]
    fn look(&mut self) {
        let heard = std::mem::replace(&mut self.heard, true);
        if !wins().into_iter().any(|w| state(w, |s| s.waits) == Some(false)) {
            return;
        }
        let now = Instant::now();
        match self.look_by {
            None if heard => self.look_by = Some(now + LOOK),
            Some(t) if heard && now < t => {}
            _ => {
                self.look_by = None;
                wins().into_iter().for_each(window::look);
            }
        }
    }

    /// A window that opened on another screen than it was planned for, and wasn't told a scale, has
    /// that screen's: `place::Scale::found`.
    #[cfg(target_os = "linux")]
    fn scale_late(&mut self) {
        for win in wins() {
            let Some((on, is)) = window::scale_late(win) else { continue };
            let Some(dpi) = state(win, |s| s.scale.found(is, &on)).flatten() else { continue };
            // (Planned again, unless it has been given another size since.)
            let size = if second(win) { None } else { self.planned.take().map(|_| self.plan(&[on], false).client) };
            scaled(win, dpi, size);
        }
    }

    /// All that waits, before the user's next word: the window's size, what other threads
    /// wait for, what was posted, the painting, the timers; then what to wait for.
    fn settle(&mut self, el: &dyn ActiveEventLoop) {
        #[cfg(target_os = "linux")]
        {
            self.look();
            self.scale_late();
        }
        self.tell_move();
        let end = Instant::now() + TURN;
        let mut more = true;
        while more && Instant::now() < end {
            more = wins().into_iter().any(turn);
        }
        if self.pasting.is_some_and(|p| Instant::now() >= p.1) {
            self.pasting = None;
            self.tell_keys(None);
            more = true;
        }
        if wins().is_empty() {
            return el.exit();
        }
        for win in wins() {
            if state(win, |s| s.shifted) == Some(true) {
                win.note_place();
            }
            if !more {
                window::ready(win);
            }
        }
        let next = wins().into_iter().filter_map(|w| state(w, |s| s.next()).flatten());
        let next = next.chain(self.pasting.map(|p| p.1)).chain(self.look_by).min();
        el.set_control_flow(match next {
            _ if more => ControlFlow::Poll,
            Some(t) => ControlFlow::WaitUntil(t),
            None => ControlFlow::Wait,
        });
    }
}

impl ApplicationHandler for Handler {
    fn new_events(&mut self, _: &dyn ActiveEventLoop, cause: StartCause) {
        self.heard = !matches!(cause, StartCause::WaitCancelled { .. });
    }

    fn proxy_wake_up(&mut self, _: &dyn ActiveEventLoop) {
        self.heard = true;
    }

    fn device_event(&mut self, _: &dyn ActiveEventLoop, _: Option<DeviceId>, _: DeviceEvent) {
        self.heard = true;
    }

    fn can_create_surfaces(&mut self, el: &dyn ActiveEventLoop) {
        if !wins().is_empty() {
            return;
        }
        // (Every move of the mouse a second time, also outside of the window.)
        el.listen_device_events(DeviceEvents::Never);
        #[cfg(target_os = "macos")]
        if let Some(file) = system::first_file() {
            self.start.name(file);
        }
        if let Err(why) = within(el, || self.open(el)) {
            *self.failed.borrow_mut() = Some(why);
            wins().into_iter().for_each(window::gone);
            return el.exit();
        }
        // (macOS goes about its own business for 130 ms before it calls again:
        // with the picture in it already the window appears with it.)
        self.about_to_wait(el);
    }

    fn window_event(&mut self, el: &dyn ActiveEventLoop, id: WindowId, event: WindowEvent) {
        self.heard = true;
        if let Some(win) = window::win_of(id) {
            within(el, || self.hear(win, event));
        }
    }

    fn about_to_wait(&mut self, el: &dyn ActiveEventLoop) {
        within(el, || self.settle(el));
    }
}

// ------------------------------------------------------------------ one window

/// `win` is not the viewer's own.
fn second(win: Win) -> bool {
    win != FIRST
}

/// What the user does to a window with pointer and keys.
fn by_hand(event: &WindowEvent) -> bool {
    use WindowEvent::*;
    matches!(
        event,
        CloseRequested
            | KeyboardInput { .. }
            | PointerMoved { .. }
            | PointerEntered { .. }
            | PointerButton { .. }
            | MouseWheel { .. }
            | PinchGesture { .. }
            | DragEntered { .. }
            | DragDropped { .. }
    )
}

/// Tell a second window. (A call that is under way hears of nothing else.)
fn tell(win: Win, event: Event) {
    let Some(inside) = other(win, |o| o.inside.clone()) else { return };
    if let Ok(mut s) = inside.try_borrow_mut() {
        s.hear(event);
    };
}

fn pixel(win: Win, p: PhysicalPosition<f64>) -> (i32, i32) {
    let p = state(win, |s| s.scale).unwrap_or_default().pixels((p.x, p.y));
    (p.0.floor() as i32, p.1.floor() as i32)
}

/// The pointer's shape where it is now. (While a button is held the viewer
/// sees to it by itself.)
fn shape(win: Win) {
    if state(win, |s| s.captured) == Some(true) {
        return;
    }
    let shape = match other(win, |o| o.inside.clone()) {
        Some(inside) => inside.try_borrow().map_or(Cursor::Arrow, |s| s.cursor()),
        None => app_events::cursor().unwrap_or(Cursor::Arrow),
    };
    win.cursor(shape);
}

/// The system wants the window painted: it has come onto the screen (X11), or
/// the next picture may be shown (Wayland, which is asked: `to_paint`).
fn redraw(win: Win) {
    state(win, |s| {
        s.asked = None;
        s.free = true;
        s.put_away = false;
        s.shown_by = None;
        if !std::mem::replace(&mut s.ready, true) || cfg!(target_os = "linux") && !s.waits {
            // (What X11 had of it is lost.)
            s.invalid = vec![None];
        } else if s.invalid.is_empty() {
            // Its title bar has changed, and is shown with the window's next
            // picture: so there is one.
            s.invalid.push(Some(Rect { x: 0, y: 0, w: 1, h: 1 }));
        }
    });
}

/// The client area has a new size: the viewer hears of it when all has been read that
/// came with this (`settled`). X11 tells of every size on the way while the window is
/// pulled larger, and to draw for one takes longer than the hand to the next.
pub(super) fn resized(win: Win, size: PhysicalSize<u32>) {
    let Some(real) = state(win, |s| s.scale.size(size.into())) else { return };
    if real.0 <= 0 || real.1 <= 0 {
        return;
    }
    let asked = state(win, |s| s.size.by().map(|_| (s.size.client, s.full))).flatten();
    let done = asked.is_some_and(|(thought, full)| place::near(real, thought) || window::is_full(win) == Some(full));
    state(win, |s| {
        s.size.told(real, done);
        s.shifted = true;
    });
}

/// Ask for another size; where it is there at once it is told of like any other.
pub(super) fn ask_size(win: Win, size: (i32, i32)) {
    let (w, h) = state(win, |s| s.scale).unwrap_or_default().theirs(size);
    if let Some(size) = window(win).and_then(|x| x.request_surface_size(PhysicalSize::new(w, h).into())) {
        resized(win, size);
    }
}

/// The viewer hears of the window's size if it is a new one.
fn settled(win: Win) -> bool {
    let new = state(win, |s| s.size.settle(Instant::now())) == Some(true);
    if new {
        sized(win);
    }
    new
}

fn sized(win: Win) {
    if second(win) {
        win.invalidate(None);
    } else {
        app_events::sized(win);
    }
}

/// The window's DPI is another one, and it is to have `size` with it, or has one already.
pub(super) fn scaled(win: Win, dpi: u32, size: Option<(i32, i32)>) {
    state(win, |s| s.dpi = dpi);
    let fit = || {
        match (size.filter(|s| s.0 > 0 && s.1 > 0), window(win)) {
            (Some(size), _) => ask_size(win, size),
            (None, Some(w)) => resized(win, w.surface_size()),
            _ => {}
        }
        settled(win);
    };
    if second(win) {
        fit();
        win.invalidate(None);
    } else {
        app_events::dpi_changed(win, dpi, fit);
    }
}

/// Asked to close: a second window goes, the viewer's when it lets it, and the
/// others with it.
pub(super) fn close(win: Win) {
    #[cfg(all(target_os = "macos", not(test)))]
    super::probe_mac::told("asked to close".into());
    if !second(win) {
        if !app_events::closing() {
            return;
        }
        wins().into_iter().filter(|w| second(*w)).for_each(close);
    } else {
        window::let_go(win);
        tell(win, Event::Closed);
    }
    window::gone(win);
    #[cfg(all(target_os = "macos", not(test)))]
    super::probe_mac::told("closed".into());
}

/// macOS puts a window's new size and the picture of that size on the screen together when
/// the picture comes before this event is over; `settle` comes after that.
fn at_once(win: Win) {
    #[cfg(target_os = "macos")]
    {
        while !second(win) && system::turn() {}
        settled(win);
        paint(win);
    }
    let _ = win;
}

/// The next thing that waits for `win`. False: nothing does.
fn turn(win: Win) -> bool {
    #[cfg(target_os = "macos")]
    if !second(win) && system::turn() || window::full_late(win) {
        return true;
    }
    #[cfg(target_os = "macos")]
    window::look_late(win);
    #[cfg(target_os = "linux")]
    window::full_late(win);
    // (And a picture of that size at once: the next size may be there already.)
    if settled(win) {
        paint(win);
        return true;
    }
    if let Some((f, told)) = state(win, |s| s.sent.pop_front()).flatten() {
        f();
        let _ = told.send(());
        return true;
    }
    let now = Instant::now();
    #[cfg(target_os = "linux")]
    if state(win, |s| s.shown_by.is_some_and(|t| now >= t.0)) == Some(true) {
        window::show_again(win);
        return true;
    }
    // Nobody asks for its next picture (Wayland): nobody sees it.
    if state(win, |s| s.unwanted().is_some_and(|t| now >= t)) == Some(true) {
        state(win, |s| s.put_away = true);
    }
    if state(win, |s| s.turned()) == Some(true) {
        sized(win);
        return true;
    }
    if state(win, |s| s.urgent) == Some(true) && paint(win) {
        return true;
    }
    if let Some(p) = state(win, |s| s.posted.pop_front()).flatten() {
        match p {
            Posted::Msg(Msg::Tool) if second(win) => tell(win, Event::Tool),
            Posted::Msg(m) => app_events::message(win, m),
            Posted::Timer(id) => timer(win, id),
            Posted::Close => close(win),
        }
        return true;
    }
    if paint(win) {
        return true;
    }
    let due = state(win, |s| {
        let t = s.timers.iter_mut().filter(|t| t.2 <= now).min_by_key(|t| t.2)?;
        t.2 = now + Duration::from_millis(t.1.max(1) as u64);
        Some(t.0)
    });
    match due.flatten() {
        Some(id) => timer(win, id),
        None => return false,
    }
    true
}

fn timer(win: Win, id: usize) {
    if second(win) {
        tell(win, Event::Timer(id));
    } else {
        app_events::timer(win, id);
    }
}

/// Paint what is to be painted. False: nothing is, or it can't be now.
fn paint(win: Win) -> bool {
    if !window::to_paint(win) {
        return false;
    }
    if !second(win) {
        if !app_events::paint() {
            // (Busy, or gone: Windows takes such a paint for done, too.)
            drop(Paint::begin(win));
        }
        return true;
    }
    let mut paint = Paint::begin(win);
    let ((w, h), inside) = (win.client(), other(win, |o| (o.inside.clone(), o.buf.take())));
    let Some((inside, kept)) = inside else { return true };
    let kept = kept.filter(|b| (b.w, b.h) == (w, h));
    if kept.is_none() {
        paint.whole();
    }
    let part = paint.part().unwrap_or(Rect { x: 0, y: 0, w, h });
    if let (Some(mut buf), Ok(mut s)) = (kept.or_else(|| BackBuffer::new(w, h)), inside.try_borrow_mut()) {
        s.draw(&mut buf, part);
        paint.show(&buf, &[]);
        other(win, |o| o.buf = Some(buf));
    }
    true
}
