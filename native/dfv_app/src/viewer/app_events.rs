//! What the window hears (P6-V1): one function for each thing the system tells
//! it, called with nothing of the viewer borrowed. On Windows the window
//! procedure (`win32.rs`) turns its messages into these calls, on Linux and
//! macOS winit's events do (L1), in the tests the test. The handlers of `App`
//! run inside `with_app`; whatever makes the system call back at once (a paint
//! asked for now, the mouse let go, full screen, a dialog) runs here, after them.
//!
//! P6-V3: the open tools (`app_tools`) are asked before the viewer acts itself,
//! but after what lies over the picture: the full-screen bar and the arrows.

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::Instant;

use super::folder::READ_EXTS;
use super::opener::Trigger;
use super::os::{self, Answer, Ask, Buttons, Cursor, Filter, Key, Mods, Msg, Pointer, Win};
use super::tools::pages::Turn;
use super::tools::slot::News;
use super::ui::access::{self, Asked, Parts};
use super::ui::style;
use super::words::{self, APP_NAME};
use super::{bands, testctl, with_app, App, TOOL_TIMER};

/// A handler's answer: Some(true), paint what it changed before going on.
pub(super) fn update(win: Win, now: Option<bool>) {
    if now == Some(true) {
        win.update();
    }
}

// ------------------------------------------------------------------ the window

/// The window is to be painted. False when the viewer is busy (or gone):
/// nothing was.
pub(super) fn paint() -> bool {
    with_app(|a| a.paint()).is_some()
}

/// Ask the tools; none is open: false, at once. What they changed is painted
/// before this returns. (Not for a film's sake when it was asked in vain: with
/// a key held that would be one paint more for each picture.)
#[inline(never)]
fn tools(win: Win, f: &mut dyn FnMut(&mut App) -> bool) -> bool {
    let asked = with_app(|a| {
        (a.tools.any() || a.tools.holding()).then(|| {
            let took = f(a);
            (took, a.tools.any() && (took || a.tools.draw()) && !a.tools.stale.borrow().is_empty())
        })
    });
    let Some(Some((took, new))) = asked else { return false };
    update(win, Some(new));
    took
}

/// The client area has a new size (not when minimised), or is back from there.
pub(super) fn sized(win: Win) {
    update(
        win,
        with_app(|a| {
            let styled = a.restyle();
            let new = a.on_size();
            if !new && !styled {
                a.tell(News::Layout);
            }
            new || styled
        }),
    );
}

/// §10.3: the window's DPI is `dpi` from now on; then `take_place` gives it the
/// place the system suggests (in full screen it covers its screen again
/// instead). The size that brings (`sized`), and on_size here when the size
/// stayed, lay out the strips, the font and the bar at the new DPI and refit
/// when fitted (else keep zoom and centre, then clamp).
pub(super) fn dpi_changed(win: Win, dpi: u32, take_place: impl FnOnce()) {
    let full = with_app(|a| {
        if (48..=960).contains(&dpi) {
            a.dpi_seen = Some(dpi);
            // The icons at the new DPI.
            if let Some(icon) = a.taskbar.as_ref().and_then(|t| t.icon.clone()) {
                a.icons = win.set_icons(&icon, dpi, a.icons);
            }
        }
        a.dpi_changes += 1;
        a.check_remote();
        a.full
    });
    if full == Some(true) {
        win.cover_screen();
    } else {
        take_place();
    }
    update(
        win,
        with_app(|a| {
            a.on_size();
            a.fit_bar();
            a.invalidate(None);
            a.tell(News::Dpi);
            true
        }),
    );
}

/// The user has perhaps set other colours, or another size of the text, for all
/// programs. True: it is so.
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn wants(win: Win) -> bool {
    let new = style::want(os::wants());
    let styled = with_app(|a| a.restyle());
    if new && styled.is_none() {
        // (The viewer is busy: its next paint looks.)
        win.invalidate(None);
    }
    update(win, styled);
    new
}

// ------------------------------------------------------------------ a screen reader

/// What the window shows. None: the viewer is busy.
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn parts() -> Option<Parts> {
    with_app(|a| a.parts())
}

/// A reader wants `what` done with the part `key`: as if it were clicked, or typed.
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn asked(win: Win, key: access::Key, what: Asked) {
    if held(win) {
        return;
    }
    let Some(Some((x, y))) = with_app(|a| a.asked(key, what)) else { return after(win) };
    let free = |a: &mut App| !a.tools.holding() && a.drag.is_none();
    if with_app(|a| free(a) && (a.on_bar_press(x, y) || a.on_button_press(x, y) || a.on_arrow_press(x, y))) == Some(true) {
        released(win, x, y, true, Mods::default());
    }
}

/// The screens have changed (one came or went, a new resolution).
pub(super) fn screens_changed(win: Win) {
    if with_app(|a| {
        a.check_remote();
        a.full
    }) == Some(true)
    {
        win.cover_screen();
    }
}

/// The program came to the front, or went from there.
pub(super) fn front_changed() {
    with_app(|a| {
        a.check_remote();
        a.tell(News::Front);
    });
}

/// The timer `id` (`Win::timer`).
pub(super) fn timer(win: Win, id: usize) {
    if id == TOOL_TIMER {
        tick(win, true);
    } else {
        update(win, with_app(|a| a.on_timer(id)));
    }
}

fn tick(win: Win, timed: bool) {
    tools(win, &mut |a| {
        a.tools_tick(timed);
        true
    });
}

/// The window is asked to close (its close button, `Win::close`). True: it
/// goes, by the system's hand, right after this; false: it stays, because a
/// tool is not done yet. What that tool has to ask comes after this (`after`),
/// and it may close the window then or later. §10.1: the place is saved (not
/// in full screen, not under DFV_TEST_SIZE).
pub(super) fn closing() -> bool {
    #[cfg(any(test, unix))]
    if super::asked::closing() {
        return false;
    }
    with_app(|a| a.may_close()) != Some(false)
}

/// `Win::post`'s messages, and the test pipe's.
pub(super) fn message(win: Win, msg: Msg) {
    match msg {
        Msg::Opened => {
            update(win, with_app(|a| a.on_opened()));
            after(win);
        }
        Msg::Loaded { token } => {
            update(win, with_app(|a| a.on_loaded(token)));
            after(win);
        }
        Msg::First => {
            update(win, with_app(|a| a.on_first()));
            after(win);
        }
        Msg::Activate => {
            with_app(|a| a.activate());
        }
        // The back buffer is kept: it is presented again, no resample.
        Msg::Repaint => win.invalidate(None),
        Msg::AfterFirst => {
            // §3.5: the test pipe and a waiting box now; fonts and text, the
            // band watcher, drag and drop, the taskbar identity come here
            // with their tasks.
            with_app(|a| a.after_first());
            after(win);
        }
        Msg::Bands => {
            bands::POSTED.store(false, Ordering::Release);
            update(win, with_app(|a| a.on_bands()));
            if with_app(|a| a.tell_lost()) == Some(true) {
                after(win);
            }
        }
        Msg::Preview => update(win, with_app(|a| a.on_preview())),
        Msg::Region => update(win, with_app(|a| a.on_region())),
        Msg::Hit => {
            with_app(|a| a.after_hit());
        }
        Msg::Tool => {
            tick(win, false);
            after(win);
        }
        Msg::Test { job } => testctl::answer_job(job, |op| with_app(|a| a.test_op(op))),
        Msg::Sync { n } => testctl::synced(n),
    }
}

// ------------------------------------------------------------------ the pointer

// `mods` are for the tools: the viewer itself does the same with any of them held.

/// A dialog of the system's is open and this window lives on under it (Linux and
/// macOS; Windows' tells it nothing meanwhile): it hears neither pointer nor keys.
fn held(win: Win) -> bool {
    #[cfg(any(test, unix))]
    return super::asked::open(win);
    #[cfg(not(any(test, unix)))]
    {
        let _ = win;
        false
    }
}

/// The pointer moved to client (x, y); `buttons`: one is held.
pub(super) fn moved(win: Win, x: i32, y: i32, buttons: bool, mods: Mods) {
    if held(win) {
        return;
    }
    if tools(win, &mut |a| a.tools_move(x, y, buttons, mods)) {
        return;
    }
    let t0 = Instant::now();
    let dragged = with_app(|a| {
        if a.drag.is_some() {
            a.on_move(x, y)
        } else {
            a.on_pointer(x, y, buttons);
            false
        }
    });
    if dragged == Some(true) {
        win.update();
        let total = t0.elapsed().as_secs_f64() * 1e3;
        with_app(|a| {
            if a.test_mode && a.pan_log.len() < 10_000 {
                a.pan_log.push((total, a.last_render_ms));
            }
        });
    }
    // (A film goes on while the picture is dragged.)
    if with_app(|a| a.tools.overdue()) == Some(true) {
        tick(win, true);
    }
}

/// A button went down (`left`: the left one; the others only pan, and nothing
/// while a tool has the pointer).
pub(super) fn pressed(win: Win, x: i32, y: i32, left: bool, mods: Mods) {
    if held(win) {
        return;
    }
    if with_app(|a| {
        a.tools_elsewhere(x, y);
        !a.tools.holding()
            && (left && (a.on_bar_press(x, y) || a.on_button_press(x, y) || a.on_arrow_press(x, y))
                || a.tools_press(Pointer::Press, x, y, left, mods)
                || a.on_press(x, y))
    }) == Some(true)
    {
        win.capture(true);
    }
    tools(win, &mut |_| true);
}

/// A button came up.
pub(super) fn released(win: Win, x: i32, y: i32, left: bool, mods: Mods) {
    if held(win) {
        return;
    }
    if left && tools(win, &mut |a| a.tools_release(x, y, mods)) {
        win.capture(false);
        return;
    }
    if left {
        if let Some(Some(now)) =
            with_app(|a| a.on_bar_release(x, y).or_else(|| a.on_button_release(x, y)).or_else(|| a.on_arrow_release(x, y)))
        {
            win.capture(false);
            update(win, Some(now));
            after(win);
            return;
        }
    }
    if with_app(|a| a.on_release()) == Some(true) {
        win.capture(false);
    }
}

/// The left button went down a second time.
pub(super) fn double_clicked(win: Win, x: i32, y: i32, mods: Mods) {
    if held(win) {
        return;
    }
    // Qt's buttons take a double-click as a second press (QWidget's
    // mouseDoubleClickEvent), and the full-screen bar is not the
    // canvas: only a double-click on the canvas itself zooms.
    if with_app(|a| {
        a.tools_elsewhere(x, y);
        a.on_bar_press(x, y) || a.on_button_press(x, y) || a.on_arrow_press(x, y) || a.tools_press(Pointer::DoubleClick, x, y, true, mods)
    }) == Some(true)
    {
        win.capture(true);
        tools(win, &mut |_| true);
        return;
    }
    update(win, with_app(|a| a.on_double_click(x, y)));
}

/// The wheel turned by `delta` (120 a notch, away from the user) over client (x, y).
pub(super) fn wheel(win: Win, x: i32, y: i32, delta: i32, mods: Mods) {
    if !held(win) && !tools(win, &mut |a| a.tools_wheel(x, y, delta, mods)) {
        update(win, with_app(|a| a.on_wheel(x, y, delta)));
    }
}

/// Another window took the mouse: the drag ends there.
pub(super) fn capture_lost() {
    with_app(|a| {
        a.on_release();
        if a.chrome.texts.down.take().is_some() {
            a.refresh_chrome(false);
        }
        if a.arrow_down.take().is_some() {
            a.invalidate_arrows();
        }
        if a.bar.down.take().is_some() {
            a.redraw_bar();
        }
        a.tools_lost();
    });
}

/// The pointer left the window (`Win::hear_leave`).
pub(super) fn left() {
    with_app(|a| {
        a.on_leave();
        a.tools_under(None);
    });
}

/// The pointer's shape over the client area; None: the usual arrow.
pub(super) fn cursor() -> Option<Cursor> {
    with_app(|a| a.cursor()).flatten()
}

/// Files were dropped on the window. One is opened whatever its name is; of several,
/// the first with the name of a picture that opens (folder::READ_EXTS), if any has one.
pub(super) fn dropped(files: Vec<PathBuf>) {
    #[cfg(any(test, unix))]
    let Some(files) = super::asked::dropped(files) else { return };
    if with_app(|a| a.win).is_some_and(|win| tools(win, &mut |a| a.tools_drop(&files))) {
        return;
    }
    let picture = |f: &PathBuf| super::folder::READ_EXTS.contains(&dfv_engine::sniff::extension(f).as_str());
    let first = files.iter().position(picture).unwrap_or(0);
    if let Some(first) = files.into_iter().nth(first) {
        with_app(|a| a.open_path(first, Trigger::Drop));
    }
}

// ------------------------------------------------------------------ the keys

/// A key went down, or with `repeat` it is still held and the system sends it
/// again. False when it does nothing here.
///
/// With Ctrl held a letter or a digit is `Char` of the key (lower case);
/// without it, `Char` is what was typed.
#[inline(never)] // (one copy, not one for each message)
pub(super) fn key(win: Win, key: Key, mods: Mods, repeat: bool) -> bool {
    #[cfg(any(test, unix))]
    if held(win) {
        return key == Key::Escape && !repeat && super::asked::give_up(win);
    }
    let ctrl = mods.ctrl;
    if ctrl || mods.shift {
        // Another page of the file: first, as PgUp and PgDn go to other files
        // wherever the keyboard is. (Home and End are for what is typed in the panel.)
        let turn = match key {
            Key::PageUp => Some(Turn::Back),
            Key::PageDown => Some(Turn::On),
            Key::Home if ctrl => Some(Turn::First),
            Key::End if ctrl => Some(Turn::Last),
            _ => None,
        };
        let ends = matches!(key, Key::Home | Key::End);
        if turn.is_some_and(|t| with_app(|a| !a.tools.popup() && !(ends && a.tools.keys.is_some()) && a.turn_page(t)) == Some(true)) {
            return true;
        }
    }
    if tools(win, &mut |a| a.tools_key(key, mods, repeat)) {
        return true;
    }
    match key {
        // PgDn / PgUp, held too: each press asks; only the newest is opened.
        Key::PageDown | Key::PageUp => {
            let step = if key == Key::PageDown { 1 } else { -1 };
            // A cache hit is presented before the handler returns (§9).
            update(win, with_app(|a| a.open_neighbour(step, Trigger::Key)));
            true
        }
        Key::Char('s') if ctrl => {
            // Ctrl+S: Save as (waits for a RAW's real data, §12b).
            update(win, with_app(|a| a.act(words::Act::SaveAs)));
            true
        }
        Key::Char('o') if ctrl => {
            with_app(|a| a.want_dialog = true);
            after(win);
            true
        }
        Key::Char(',') if ctrl => settings(win),
        // F11 toggles full screen; Esc leaves it (`keyPressEvent`, 2186-2195).
        Key::F11 => full_screen_key(win),
        Key::Escape if with_app(|a| a.full) == Some(true) => full_screen_key(win),
        // Then a save that runs, then the crop tool (2186-2195): one for each
        // press, however long it is held.
        Key::Escape => tools(win, &mut |a| repeat || a.tools_escape()),
        Key::Tab => tools(win, &mut |a| a.tools_tab(mods.shift)),
        Key::Left | Key::Right | Key::Up | Key::Down => handled(win, with_app(|a| a.on_arrow(key, mods.shift))),
        // (A switch: once for each press.)
        Key::Char('s' | 'S') if !ctrl && repeat => with_app(|a| a.smoothable()) == Some(true),
        Key::Char(ch) if !ctrl => handled(win, with_app(|a| a.on_char(ch))),
        _ => false,
    }
}

/// The settings, by their key or from the window's menu.
pub(super) fn settings(win: Win) -> bool {
    // (Under a box of the system's or of ours it is not the turn of another.)
    #[cfg(windows)]
    if !win.enabled() {
        return false;
    }
    let opened = with_app(|a| a.settings()) == Some(true);
    if opened {
        after(win);
    }
    opened
}

fn full_screen_key(win: Win) -> bool {
    with_app(|a| a.want_full = true);
    after(win);
    true
}

/// A key's handler: None when it did nothing (or the viewer was busy), else
/// whether to paint now.
fn handled(win: Win, got: Option<Option<bool>>) -> bool {
    let Some(Some(now)) = got else { return false };
    update(win, Some(now));
    true
}

// ------------------------------------------------------------------ afterwards

/// After a handler, with no borrow of the window's state: the message boxes
/// it asked for, the tools' questions and second windows (`Desk::outside`), and
/// the open dialog (all but the windows run modal loops that paint this one);
/// the dialog's choice is opened.
pub(super) fn after(win: Win) {
    with_app(|a| a.tell_lost());
    if with_app(|a| std::mem::take(&mut a.want_full)) == Some(true) {
        toggle_full_screen(win);
    }
    #[cfg(any(test, unix))]
    if !super::asked::over(win) {
        // (What is to be asked next waits for its answer.)
        return;
    }
    while let Some(Some(text)) = with_app(|a| (!a.late_boxes.is_empty()).then(|| a.late_boxes.remove(0))) {
        // `QMessageBox.critical`: the app's name as title, the error icon, OK.
        ask(win, &Ask::Message { title: APP_NAME.into(), text, buttons: Buttons::Ok, error: true });
        if held(win) {
            return;
        }
    }
    while let Some(Some((id, job))) = with_app(|a| a.next_job()) {
        let told = job(win);
        #[cfg(any(test, unix))]
        if super::asked::later(win, id, &told) {
            return;
        }
        with_app(|a| a.job_done(id, told));
    }
    if with_app(|a| std::mem::take(&mut a.want_dialog) && !a.tools.busy()) == Some(true) {
        if let Some(folder) = with_app(|a| a.dialog_folder()) {
            if let Answer::File { path, .. } = ask(win, &which_image(folder)) {
                with_app(|a| a.open_path(path, Trigger::Open));
            }
        }
    }
}

/// `os::ask`, the viewer knowing meanwhile that a box or a dialog is up.
fn ask(win: Win, question: &Ask) -> Answer {
    // (A box of the viewer's may come while a tool's question is up.)
    let before = with_app(|a| std::mem::replace(&mut a.modal, true));
    let answer = os::ask(win, question);
    #[cfg(any(test, unix))]
    if answer == Answer::Later {
        use super::asked::{wait, For};
        wait(win, if matches!(question, Ask::Message { .. }) { For::Nobody } else { For::Open });
        return answer;
    }
    with_app(|a| {
        a.modal = before == Some(true);
        if !a.tools.jobs.is_empty() {
            // (Those of the tools waited meanwhile.)
            win.post(Msg::Tool);
        }
    });
    answer
}

/// `choose_image` (deep_field_viewer.py:1823-1832): which picture to open,
/// starting in `folder`: `Images (*.ext ...)` with every extension of
/// `READ_EXTS`, then `All files (*.*)`.
fn which_image(folder: std::path::PathBuf) -> Ask {
    let patterns: Vec<String> = READ_EXTS.iter().map(|e| format!("*{e}")).collect();
    let images = Filter { label: words::open_filter(&patterns.join(" ")), patterns };
    let all = Filter { label: words::ALL_FILES.into(), patterns: vec!["*.*".into()] };
    Ask::Open { title: words::OPEN_TITLE.into(), folder, filters: vec![images, all] }
}

/// `toggle_fullscreen` (2197-2210), outside every handler: the window's
/// style and size change here, and the new size is handled at once.
fn toggle_full_screen(win: Win) {
    // In full screen from here on: the new size lays out with no strips.
    let Some(on) = with_app(|a| {
        a.full = !a.full;
        if !a.full {
            a.bar.hide();
        }
        a.full
    }) else {
        return;
    };
    if !win.full_screen(on) {
        with_app(|a| a.full = !on);
        return;
    }
    update(win, with_app(|a| a.full_changed()));
}

/// The system has taken the window into full screen, or out, by a hand of its own: a Mac's
/// green button, its menu. The viewer is there with it.
#[cfg(any(test, target_os = "macos"))]
pub(super) fn full_screen_is(win: Win, on: bool) {
    if with_app(|a| a.full) == Some(!on) {
        toggle_full_screen(win);
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::super::app_start::{pictures, Viewer};
    use super::super::os::null::Posted;
    use super::super::render::{CANVAS, WINDOW};
    use super::super::view::View;
    use super::super::{
        cache, fullscreen, previews, region, ACTIVATE_TIMER, BANDS_TIMER, FIRST_TIMER, REST_TIMER, SLIDE_TIMER, WATCH_TIMER,
    };
    use super::*;

    const RED: [u8; 3] = [200, 30, 40];
    const GREEN: [u8; 3] = [20, 180, 60];
    const BLUE: [u8; 3] = [10, 60, 220];
    const NONE: Mods = Mods { shift: false, ctrl: false };
    const CTRL: Mods = Mods { shift: false, ctrl: true };
    const SHIFT: Mods = Mods { shift: true, ctrl: false };
    /// The middle of the canvas of a 900 x 641 window.
    const MIDDLE: (i32, i32) = (450, 325);

    /// The viewer with `1.tif` (red) on screen, `2.tif` (green) and `3.tif`
    /// (blue) beside it.
    fn viewer(test: &str) -> (Viewer, PathBuf) {
        let dir = pictures(test, &[("1.tif", 2000, 1000, RED), ("2.tif", 300, 200, GREEN), ("3.tif", 1200, 1500, BLUE)]);
        let v = Viewer::open(Some(dir.join("1.tif")), (900, 641));
        v.until_shown("1.tif");
        (v, dir)
    }

    fn timer_runs(win: Win, id: usize) -> bool {
        win.seen(|s| s.timers.iter().any(|t| t.0 == id))
    }

    /// The middle of the toolbar's button for `act`, and its number.
    fn button(v: &Viewer, act: words::Act) -> (usize, i32, i32) {
        let i = words::TOOLBAR.iter().position(|b| b.act == Some(act)).unwrap();
        v.app(|a| {
            let y = a.layout.toolbar.h / 2;
            let xs: Vec<i32> = (0..a.layout.toolbar.w).filter(|&x| a.chrome.button_at(x, y) == Some(i)).collect();
            (i, xs[xs.len() / 2], y)
        })
    }

    /// P6-V1's mark: the viewer made, a picture opened and paged from, with
    /// no window class, no window procedure and no window.
    #[test]
    fn the_viewer_runs_without_a_window() {
        let (v, dir) = viewer("run");
        assert_eq!(v.win.seen(|s| s.title.clone()), "1.tif \u{2013} Deep Field Viewer");
        assert_eq!(v.colour_at(MIDDLE.0, MIDDLE.1), RED);
        assert_eq!(v.colour_at(2, MIDDLE.1), CANVAS, "the 10 px beside a fitted picture");
        // The steps after the first frame, and its repaint, have come.
        assert!(v.app(|a| a.text_ready && a.repaint_asked) && v.win.seen(|s| s.paints) >= 2);
        let pages = [(Key::PageDown, "2.tif", GREEN), (Key::PageDown, "3.tif", BLUE), (Key::PageDown, "1.tif", RED), (Key::PageUp, "3.tif", BLUE), (Key::PageUp, "2.tif", GREEN)];
        for (k, name, colour) in pages {
            assert!(key(v.win, k, NONE, false));
            v.until_shown(name);
            assert_eq!(v.colour_at(MIDDLE.0, MIDDLE.1), colour, "{name}");
            assert_eq!(v.win.seen(|s| s.title.clone()), format!("{name} \u{2013} Deep Field Viewer"));
        }
        // A new size: laid out and drawn before `sized` returns.
        v.win.seen(|s| s.client = (500, 400));
        sized(v.win);
        assert_eq!(v.app(|a| a.buf.as_ref().map(|b| (b.w, b.h))), Some((500, 400)));
        assert_eq!(v.colour_at(250, 200), GREEN);
        // The close button: asked after what waits, the place kept, and gone.
        v.win.close();
        assert!(v.win.post(Msg::Repaint) && !v.win.seen(|s| s.closed));
        assert!(!v.win.run(Duration::from_secs(20), || false));
        assert_eq!(v.win.seen(|s| (s.closed, s.places)), (true, 1));
        assert!(!v.win.post(Msg::Repaint));
        v.end(dir);
        assert!(with_app(|_| ()).is_none() && !paint(), "gone");
    }

    /// The ten old kinds (P6-F1, F2) are paged onto and shown as any other is.
    #[test]
    fn a_folder_of_old_kinds() {
        let dir = pictures("old", &[("1.tif", 300, 200, RED)]);
        let from = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/fixtures");
        let names = ["blp", "dcx", "icns", "im", "msp", "pcd", "ras", "sgi", "xbm", "xpm"].map(|kind| format!("old_{kind}.{kind}"));
        for name in &names {
            std::fs::copy(from.join(name), dir.join(name)).expect("dfv_engine/tests/fixtures/make.py makes it");
        }
        let v = Viewer::open(Some(dir.join("1.tif")), (900, 641));
        v.until_shown("1.tif");
        for name in &names {
            assert!(key(v.win, Key::PageDown, NONE, false));
            v.until_shown(name);
            assert_ne!(v.colour_at(MIDDLE.0, MIDDLE.1), RED, "{name}");
        }
        assert!(v.win.seen(|s| s.asked.is_empty()), "no box");
        v.end(dir);
    }

    /// A folder with a picture of each kind that opens is paged through whole (P6-F4),
    /// and files beside them that don't open are passed over.
    #[test]
    fn a_folder_of_every_kind() {
        use dfv_engine::kinds::KINDS;
        let dir = pictures("kinds", &[]);
        let from = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/fixtures");
        let made: Vec<String> = ["", "more/", "pdf/"].iter().flat_map(|sub| std::fs::read_dir(from.join(sub)).unwrap().map(move |e| format!("{sub}{}", e.unwrap().file_name().into_string().unwrap()))).collect();
        let heic = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../dfv-bench-data/corpus/open/photo_heic/photo.heic");
        let mut names = Vec::new();
        for k in KINDS.iter().filter(|k| k.ready()) {
            let name = format!("{}{}", k.key, k.exts[0]);
            let to = dir.join(&name);
            // The smallest fixture that opens as this kind.
            let mut all: Vec<_> = made.iter().filter(|n| k.exts.contains(&dfv_engine::sniff::extension(std::path::Path::new(n)).as_str())).map(|n| from.join(n)).collect();
            all.sort_by_key(|p| std::fs::metadata(p).unwrap().len());
            all.extend((k.key == "heif").then_some(heic.clone()));
            let opens = |p: &std::path::PathBuf| {
                let store = dfv_engine::Store::open(p, dfv_engine::Budget::now()).ok()?;
                (store.header().kind.as_str() == k.key && store.load(&store.frame().ok()?).is_ok()).then_some(())
            };
            match all.iter().find(|p| p.exists() && opens(p).is_some()) {
                Some(p) => _ = std::fs::copy(p, &to).unwrap(),
                None if k.key == "raw" => std::fs::write(&to, crate::viewer::raw_tests::raw((600, 400), (600, 400))).unwrap(),
                None if k.key == "svg" => {
                    std::fs::write(&to, "<svg xmlns='http://www.w3.org/2000/svg' width='90' height='60'><rect width='50' height='60' fill='#406080'/></svg>").unwrap();
                }
                // (No fixture is made of it, and the benchmark's picture isn't on every machine.)
                None if k.key == "heif" => {
                    eprintln!("no HEIC here");
                    continue;
                }
                None => panic!("no picture of {}", k.key),
            }
            names.push(name);
        }
        for name in ["a.txt", "b.zip", "notes", "z.docx"] {
            std::fs::write(dir.join(name), b"no picture").unwrap();
        }
        names.sort_by_key(|n| n.to_lowercase());
        eprintln!("{} kinds: {}", names.len(), names.join(" "));
        let v = Viewer::open(Some(dir.join(&names[0])), (900, 641));
        v.until_shown(&names[0]);
        for name in names[1..].iter().chain(&names[..1]) {
            assert!(key(v.win, Key::PageDown, NONE, false));
            v.until_shown(name);
        }
        assert!(v.win.seen(|s| s.asked.is_empty()), "no box");
        // Of several files dropped, the first that has a picture's name.
        super::dropped(vec![dir.join("a.txt"), dir.join(&names[3]), dir.join(&names[1])]);
        v.until_shown(&names[3]);
        v.end(dir);
    }

    /// Wait until the first frame's own thread has drawn it.
    fn first_drawn() {
        let end = Instant::now() + Duration::from_secs(20);
        while !with_app(|a| a.first.as_ref().is_some_and(|f| f.ready())).unwrap() {
            assert!(Instant::now() < end, "no first frame");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// The first frame is drawn beside the show (`first.rs`): it is on the
    /// screen when the show is over, before any message is handled.
    #[test]
    fn the_first_frame_is_there_when_the_window_is() {
        let dir = pictures("first", &[("1.tif", 2000, 1000, RED)]);
        let v = Viewer::show(dir.join("1.tif"), (900, 641), false, first_drawn);
        assert!(v.app(|a| a.first_adopted));
        assert_eq!((v.win.seen(|s| s.paints), v.colour_at(MIDDLE.0, MIDDLE.1)), (1, RED));
        // The 30 ms rule is looked at all the same, for a picture that is late.
        assert!(timer_runs(v.win, FIRST_TIMER));
        // Shown without the keyboard: it is asked for now, or by a timer.
        assert!(v.win.seen(|s| !s.in_front && s.posted.contains(&Posted::Msg(Msg::Activate))));
        assert!(timer_runs(v.win, ACTIVATE_TIMER));
        message(v.win, Msg::Activate);
        assert!(v.win.seen(|s| s.in_front) && !timer_runs(v.win, ACTIVATE_TIMER));
        v.until_shown("1.tif");
        v.end(dir);
    }

    /// Its thread is done only once the window is there: its message brings it.
    #[test]
    fn the_first_frame_comes_after_the_window() {
        let dir = pictures("first_late", &[("1.tif", 2000, 1000, RED)]);
        let mut late = None;
        let v = Viewer::show(dir.join("1.tif"), (900, 641), true, || {
            first_drawn();
            late = with_app(|a| a.first.take()).unwrap();
        });
        assert!(v.app(|a| !a.frame_made) && v.win.seen(|s| s.paints == 0));
        v.app(|a| a.first = late);
        message(v.win, Msg::First);
        assert!(v.app(|a| a.first_adopted));
        assert_eq!((v.win.seen(|s| s.paints), v.colour_at(MIDDLE.0, MIDDLE.1)), (1, RED));
        v.until_shown("1.tif");
        v.end(dir);
    }

    /// Its thread is later than the load and the 30 ms (a busy PC): the load is
    /// over, so nobody would stop the timer that waits for more rows.
    #[test]
    fn no_timer_waits_for_rows_after_the_load() {
        let (v, dir) = viewer("first_later");
        v.app(|a| a.frame_made = false);
        timer(v.win, FIRST_TIMER);
        assert!(v.app(|a| a.frame_made && a.complete) && !timer_runs(v.win, BANDS_TIMER));
        v.end(dir);
    }

    #[test]
    fn without_a_picture_the_canvas_says_so() {
        let v = Viewer::open(None, (900, 641));
        assert_eq!(v.win.seen(|s| s.title.clone()), APP_NAME);
        v.until("the words on the canvas", |a| a.empty_text.is_some());
        for k in [Key::PageDown, Key::PageUp] {
            assert!(key(v.win, k, NONE, false), "paging is this window's also when there is nothing to page to");
        }
        assert!(key(v.win, Key::Left, NONE, false) && !key(v.win, Key::Escape, NONE, false));
    }

    /// What each key did in the window procedure before the seam (WM_KEYDOWN
    /// and WM_CHAR at 28aaf0b), and which it left to Windows.
    #[test]
    fn the_keys() {
        let (v, dir) = viewer("keys");
        let win = v.win;
        let zoom = || v.app(|a| a.view.zoom);
        let fit = zoom();
        for (ch, want) in [('1', 1.0), ('+', 1.5), ('=', 2.25), ('-', 1.5), ('f', fit), ('1', 1.0), ('0', fit), ('1', 1.0), ('F', fit)] {
            assert!(key(win, Key::Char(ch), NONE, false), "{ch}");
            assert!((zoom() - want).abs() < 1e-9, "{ch}: {}", zoom());
        }
        // The arrows: a tenth of the canvas, half with Shift; with Ctrl as without.
        let at = |z: f64| v.app(|a| a.apply_view(View { zoom: z, cx: 1000.0, cy: 500.0, fitted: false }));
        for (k, mods, dx, dy) in [
            (Key::Left, NONE, -90.0, 0.0),
            (Key::Right, SHIFT, 450.0, 0.0),
            (Key::Up, NONE, 0.0, -90.0),
            (Key::Down, CTRL, 0.0, 90.0),
        ] {
            at(1.0);
            assert!(key(win, k, mods, false), "{k:?}");
            let (cx, cy) = v.app(|a| (a.view.cx, a.view.cy));
            assert!((cx - 1000.0 - dx).abs() < 1e-9 && (cy - 500.0 - dy).abs() < 1e-9, "{k:?}: {cx} {cy}");
        }
        // Left to the system: every other key, a letter with Ctrl (its
        // WM_CHAR is a control character), Esc outside full screen.
        let others = [Key::Enter, Key::Tab, Key::Backspace, Key::Delete, Key::Home, Key::End, Key::Escape];
        for k in others.into_iter().chain(['s', 'o', 'x', ' '].map(Key::Char)) {
            assert!(!key(win, k, NONE, false), "{k:?}");
        }
        for ch in ['f', '1', '0', 'c', 'x'] {
            assert!(!key(win, Key::Char(ch), CTRL, false), "Ctrl+{ch}");
        }
        // F11 into full screen and out, Esc only out.
        for (k, full) in [(Key::F11, true), (Key::Escape, false), (Key::F11, true), (Key::F11, false)] {
            assert!(key(win, k, NONE, false), "{k:?}");
            assert_eq!(v.app(|a| (a.full, a.layout.toolbar.h > 0)), (full, !full), "{k:?}");
            assert_eq!(v.app(|a| a.buf.as_ref().map(|b| (b.w, b.h))), Some(if full { (1920, 1080) } else { (900, 641) }));
        }
        assert!(!key(win, Key::Escape, NONE, false));
        // Ctrl+S asks where to, C brings the panel; no other program is started.
        assert!(key(win, Key::Char('s'), CTRL, false));
        v.until("the question", |_| win.seen(|s| matches!(s.asked[..], [Ask::Save { .. }])));
        assert!(v.app(|a| a.layout.panel.w == 0));
        for open in [true, false] {
            assert!(key(win, Key::Char('c'), NONE, false));
            assert_eq!(v.app(|a| (a.layout.panel.w > 0, a.chrome.texts.checked)), (open, open));
        }
        v.end(dir);
    }

    /// Ctrl+O: the question as the dialog had it before the seam, asked with
    /// nothing borrowed; its answer is opened.
    #[test]
    fn the_open_dialog() {
        let (v, dir) = viewer("dialog");
        assert!(key(v.win, Key::Char('o'), CTRL, false));
        let asked = v.win.seen(|s| std::mem::take(&mut s.asked));
        let [Ask::Open { title, folder, filters }] = &asked[..] else { panic!("{asked:?}") };
        assert_eq!(v.win.seen(|s| s.modal), Some(true), "known to the viewer meanwhile");
        assert_eq!((title.as_str(), folder), ("Open image", &dir));
        let [images, all] = &filters[..] else { panic!("{filters:?}") };
        assert!(images.label.starts_with("Images (*.jpg *.jpeg *.jpe "), "{images:?}");
        assert_eq!(images.patterns.len(), READ_EXTS.len());
        assert_eq!(images.label, format!("Images ({})", images.patterns.join(" ")));
        assert!(["*.tif", "*.jp2", "*.mpo", "*.wbmp"].iter().all(|ext| images.patterns.iter().any(|e| e == ext)), "{images:?}");
        assert_eq!((all.label.as_str(), &all.patterns[..]), ("All files (*.*)", &["*.*".to_string()][..]));
        // Cancelled: nothing changed. Answered: opened.
        assert!(v.app(|a| a.pending_path.is_none() && !a.modal));
        v.win.seen(|s| s.answers.push_back(Answer::File { path: dir.join("2.tif"), filter: 0 }));
        assert!(key(v.win, Key::Char('o'), CTRL, false));
        v.until_shown("2.tif");
        v.end(dir);
    }

    /// A file Finder names before there is a window: the window comes with it, not empty.
    #[test]
    fn a_file_named_before_the_window() {
        let dir = pictures("named", &[("1.tif", 2000, 1000, RED), ("2.tif", 300, 200, GREEN)]);
        let v = Viewer::named(dir.join("1.tif"), (900, 641));
        assert_eq!(v.win.seen(|s| s.title.clone()), "1.tif \u{2013} Deep Field Viewer");
        assert!(v.app(|a| a.request.is_some() && a.empty_text.is_none()));
        v.until_shown("1.tif");
        assert_eq!(v.colour_at(MIDDLE.0, MIDDLE.1), RED);
        assert!(key(v.win, Key::PageDown, NONE, false));
        v.until_shown("2.tif");
        v.end(dir);
    }

    /// The system takes the window into full screen by itself, and out: the viewer is there
    /// with it, once, whoever began.
    #[test]
    fn full_screen_by_the_systems_hand() {
        let (v, dir) = viewer("their_full");
        let is = || v.app(|a| (a.full, a.layout.toolbar.h > 0, a.buf.as_ref().map(|b| (b.w, b.h))));
        let (window, full) = ((false, true, Some((900, 641))), (true, false, Some((1920, 1080))));
        for (on, want) in [(false, window), (true, full), (true, full), (false, window)] {
            full_screen_is(v.win, on);
            assert_eq!(is(), want);
        }
        // Out of the one the viewer asked for.
        assert!(key(v.win, Key::F11, NONE, false) && is() == full);
        full_screen_is(v.win, false);
        assert_eq!(is(), window);
        v.end(dir);
    }

    /// Several files dropped at once: the first is opened.
    #[test]
    fn the_first_file_of_a_drop() {
        let (v, dir) = viewer("drop");
        dropped(Vec::new());
        assert!(v.app(|a| a.pending_path.is_none()));
        dropped(vec![dir.join("2.tif"), dir.join("1.tif")]);
        v.until_shown("2.tif");
        assert!(v.app(|a| a.pending_path.is_none()));
        v.end(dir);
    }

    /// A box comes after the handler that wanted it, as an error over the
    /// window; the picture on screen stays.
    #[test]
    fn a_box_for_a_file_that_will_not_open() {
        let (v, dir) = viewer("box");
        std::fs::write(dir.join("bad.png"), b"\x89PNG\r\n\x1a\nnot a picture").unwrap();
        dropped(vec![dir.join("bad.png")]);
        v.until("the answer", |a| a.pending_path.is_none());
        let asked = v.win.seen(|s| std::mem::take(&mut s.asked));
        let [Ask::Message { title, text, buttons: Buttons::Ok, error: true }] = &asked[..] else { panic!("{asked:?}") };
        assert_eq!(title, APP_NAME);
        assert!(text.starts_with("Can't open bad.png"), "{text}");
        assert_eq!((v.win.seen(|s| s.modal), v.app(|a| a.modal)), (Some(true), false));
        assert_eq!(v.colour_at(MIDDLE.0, MIDDLE.1), RED);
        v.end(dir);
    }

    /// The boxes come with the message that brings the bad news, not with
    /// the next one: a file named at start (its box waits for the first
    /// frame), and one whose data turn out bad once it is open.
    #[test]
    fn a_box_does_not_wait_for_the_next_message() {
        let dir = pictures("news", &[("1.tif", 300, 200, RED)]);
        std::fs::write(dir.join("bad.png"), b"\x89PNG\r\n\x1a\nnot a picture").unwrap();
        // 8 x 8, two colours; its first code is one LZW hasn't made yet.
        let mut gif = b"GIF89a\x08\0\x08\0\x80\0\0\xc8\x1e\x28\x14\xb4\x3c".to_vec();
        gif.extend(b"\x2c\0\0\0\0\x08\0\x08\0\0\x02\x03\xff\xff\xff\0\x3b");
        std::fs::write(dir.join("cut.gif"), gif).unwrap();
        let words = |v: &Viewer| {
            let asked = v.win.seen(|s| std::mem::take(&mut s.asked));
            let [Ask::Message { text, .. }] = &asked[..] else { panic!("{asked:?}") };
            text.clone()
        };
        let v = Viewer::open(Some(dir.join("bad.png")), (900, 641));
        v.until("the steps after the first frame", |a| a.after_first_done);
        assert!(words(&v).starts_with("Can't open bad.png"));
        dropped(vec![dir.join("cut.gif")]);
        v.until("the file open", |a| a.picture.is_some());
        v.until("its load's end", |a| a.loaded.is_some());
        let text = words(&v);
        assert!(text.starts_with("Couldn't read cut.gif"), "{text}");
        v.end(dir);
    }

    /// `Win::post`'s messages that the tests above would not miss.
    #[test]
    fn messages_of_the_viewers_threads() {
        let (v, dir) = viewer("messages");
        let win = v.win;
        // Levels built: rows of the canvas not drawn yet are, and the next
        // ones built may be told.
        v.app(|a| {
            let c = a.layout.canvas;
            a.buf.as_mut().unwrap().fill(c, CANVAS);
            a.drawn.iter().for_each(|d| d.store(false, Ordering::Relaxed));
        });
        message(win, Msg::Repaint);
        win.update();
        assert_eq!(v.colour_at(MIDDLE.0, MIDDLE.1), CANVAS);
        bands::POSTED.store(true, Ordering::Release);
        message(win, Msg::Bands);
        assert_eq!(v.colour_at(MIDDLE.0, MIDDLE.1), RED);
        assert!(!bands::POSTED.load(Ordering::Acquire));
        // A region read: what came of it is taken in. (Refused: this
        // picture is held whole.)
        v.app(|a| {
            let p = a.picture.as_ref().unwrap();
            let (token, store) = (p.token, p.store.clone());
            a.regions.ask(token, &store, region::Span { x0: 0, y0: 0, x1: 8, y1: 8 }, win);
        });
        v.until("the region's end", |a| a.regions.failed.is_some());
        v.app(|a| assert!(a.regions.cant() && !a.regions.short && a.chrome.texts.msg != words::NOT_SHARP));
        // Refused for want of memory: the user is told (P6-L10).
        v.app(|a| a.regions.refused(dfv_engine::Error::memory("no memory"), win));
        v.until("the words", |a| a.regions.short && a.chrome.texts.msg == words::NOT_SHARP);
        // A preview kept from last time, while its picture is being opened.
        let (file, yellow) = (dir.join("2.tif"), [220, 200, 20]);
        let kept = previews::cache_path(&file).unwrap();
        previews::store(&kept, &yellow.repeat(300 * 200), 300, 200).unwrap();
        v.app(|a| a.opener.set_hold(true));
        dropped(vec![file]);
        v.until("the preview", |a| a.waiting.is_some());
        let seen = v.colour_at(MIDDLE.0, MIDDLE.1);
        assert!(seen.iter().zip(yellow).all(|(a, b)| a.abs_diff(b) < 6), "{seen:?} (a JPEG's yellow)");
        v.app(|a| a.opener.set_hold(false));
        v.until_shown("2.tif");
        assert_eq!(v.colour_at(MIDDLE.0, MIDDLE.1), GREEN);
        let _ = std::fs::remove_file(kept);
        v.end(dir);
    }

    /// A picture read ahead is on the screen before its key returns; its
    /// words come with the message after that.
    #[test]
    fn the_next_picture_from_the_cache() {
        let (v, dir) = viewer("hit");
        v.app(|a| a.cache = Box::leak(Box::new(cache::Cache::new(a.opener, true))));
        assert!(key(v.win, Key::PageDown, NONE, false));
        v.until_shown("2.tif");
        v.until("3.tif read ahead", |a| a.cache.report().entries.iter().any(|e| e.0.ends_with("3.tif") && e.2.is_some()));
        assert!(key(v.win, Key::PageDown, NONE, false));
        assert_eq!(v.colour_at(MIDDLE.0, MIDDLE.1), BLUE);
        assert!(v.win.seen(|s| s.title.starts_with("2.tif")));
        v.until_shown("3.tif");
        assert!(v.win.seen(|s| s.title.starts_with("3.tif")));
        v.end(dir);
    }

    /// The window's thread goes before the workers while a picture is opened (P6-N4), and
    /// no longer: not once it is there, nor after one that can't be opened, or was left.
    #[test]
    fn the_window_goes_first_while_a_picture_opens() {
        let (v, dir) = viewer("goes-first");
        std::fs::write(dir.join("4.tif"), b"II*\0 and nothing that a TIFF has").unwrap();
        let first = |yes: bool, when: &str| {
            assert_eq!(v.app(|a| a.ahead.is_some()), yes, "{when}");
            assert_eq!(os::null::comes_first(), yes, "{when}");
        };
        let open = |name: &str| v.app(|a| a.open_path(dir.join(name), Trigger::Open));
        let held = |on: bool| v.app(|a| a.opener.set_hold(on));
        first(false, "it is shown");
        // It ends.
        held(true);
        open("2.tif");
        first(true, "it is opened");
        held(false);
        v.until_shown("2.tif");
        first(false, "it is there");
        // It fails.
        held(true);
        open("4.tif");
        first(true, "one that can't be opened");
        held(false);
        v.until("the answer", |a| a.pending_path.is_none() && a.pending_boxes.is_empty() && a.late_boxes.is_empty());
        first(false, "it couldn't be opened");
        assert!(!v.win.seen(|s| std::mem::take(&mut s.asked)).is_empty());
        // It is left for another, twice, and for the one on the screen.
        held(true);
        for name in ["1.tif", "3.tif", "1.tif"] {
            open(name);
            first(true, "paged on");
        }
        held(false);
        v.until_shown("1.tif");
        first(false, "paged away");
        // With few CPUs what is drawn meanwhile is drawn without helpers, and with them
        // again afterwards. (Other tests may be saving: not for ever.)
        let began = Instant::now();
        while super::super::render::is_alone() > 0 {
            assert!(began.elapsed() < Duration::from_secs(60), "still drawn without helpers");
            std::thread::sleep(Duration::from_millis(1));
        }
        v.end(dir);
    }

    /// Full screen: the bar at the top edge, a new screen, a new DPI, a
    /// close, and out by the bar's own button.
    #[test]
    fn full_screen_and_its_bar() {
        let (v, dir) = viewer("full");
        let win = v.win;
        let size = || v.app(|a| a.buf.as_ref().map(|b| (b.w, b.h)));
        let bar = || v.app(|a| (a.bar.visible, a.bar.h, a.bar.down));
        assert!(key(win, Key::F11, NONE, false));
        assert!(timer_runs(win, WATCH_TIMER));
        win.seen(|s| (s.in_front, s.pointer) = (true, Some((400, 0))));
        v.until("the bar down", |a| a.bar.down() && !a.bar.sliding());
        win.update();
        assert_eq!(v.colour_at(1, 1), WINDOW, "the bar, over the canvas");
        let h = bar().1;
        // Another resolution; then only the DPI; then both.
        win.seen(|s| s.screen = (1600, 900));
        screens_changed(win);
        assert_eq!(size(), Some((1600, 900)));
        dpi_changed(win, 192, || panic!("it covers its screen instead"));
        assert_eq!((size(), bar()), (Some((1600, 900)), (true, 2 * h, None)));
        assert_eq!(v.colour_at(1, 2 * h - 2), WINDOW, "all of it painted");
        win.seen(|s| s.screen = (2000, 1000));
        dpi_changed(win, 96, || panic!("it covers its screen instead"));
        assert_eq!((size(), bar()), (Some((2000, 1000)), (true, h, None)));
        // Its place in full screen is not one to come back to.
        assert!(closing());
        assert_eq!(win.seen(|s| s.places), 0);
        // The exit button: held, lost to another window, then clicked. (A
        // double-click is a second press here, too.)
        let (x, y) = v.app(|a| {
            let r = a.bar.items[fullscreen::EXIT];
            (r.x + r.w / 2, r.y + r.h / 2)
        });
        double_clicked(win, x, y, NONE);
        assert_eq!((bar().2, win.seen(|s| s.captured)), (Some(fullscreen::EXIT), true));
        capture_lost();
        assert_eq!(bar().2, None);
        released(win, x, y, true, NONE);
        assert!(v.app(|a| a.full));
        pressed(win, x, y, true, NONE);
        released(win, x, y, true, NONE);
        assert!(v.app(|a| !a.full && !a.bar.visible));
        assert_eq!(size(), Some((900, 641)));
        assert!(!timer_runs(win, WATCH_TIMER) && !timer_runs(win, SLIDE_TIMER));
        v.end(dir);
    }

    #[test]
    fn the_mouse() {
        let (v, dir) = viewer("mouse");
        let (win, (x, y)) = (v.win, MIDDLE);
        let state = || win.seen(|s| (s.captured, s.cursor));
        let view = || v.app(|a| (a.view.zoom, a.view.cx, a.view.cy));
        let fit = view().0;
        let painted = || win.seen(|s| s.invalid.is_empty());
        // Double-click: 100% there; the wheel: 1.25 a notch, both ways.
        // Each is painted before the call returns.
        double_clicked(win, x, y, NONE);
        assert!(view().0 == 1.0 && painted());
        wheel(win, x, y, 120, NONE);
        assert!((view().0 - 1.25).abs() < 1e-9 && painted());
        wheel(win, x, y, -120, NONE);
        assert!((view().0 - 1.0).abs() < 1e-9);
        wheel(win, x, 5, 120, NONE); // (over the toolbar: nothing)
        assert!((view().0 - 1.0).abs() < 1e-9);
        // Every button drags, with the closed hand, heard outside too.
        for left in [true, false] {
            assert_eq!(cursor(), None);
            pressed(win, x, y, left, NONE);
            assert_eq!((state(), cursor()), ((true, Cursor::Grab), Some(Cursor::Grab)));
            let (_, cx, cy) = view();
            moved(win, x - 30, y + 20, true, NONE);
            assert_eq!(view(), (view().0, cx + 30.0, cy - 20.0));
            assert!(painted());
            released(win, x - 30, y + 20, left, NONE);
            assert_eq!(state(), (false, Cursor::Arrow));
            assert!(v.app(|a| a.drag.is_none()));
        }
        // Another window takes the mouse: the drag is over, and nothing is let go.
        pressed(win, x, y, true, NONE);
        capture_lost();
        assert!(v.app(|a| a.drag.is_none()));
        assert_eq!(state(), (true, Cursor::Arrow));
        // Fit, the toolbar's button: held down by the press, done by the release.
        let (i, bx, by) = button(&v, words::Act::Fit);
        let held = || (v.app(|a| a.chrome.texts.down), state().0);
        pressed(win, bx, by, true, NONE);
        assert_eq!(held(), (Some(i), true));
        released(win, bx, by, true, NONE);
        assert_eq!((view().0, held()), (fit, (None, false)));
        assert!(painted());
        // A second press by a double-click; lost to another window: not done.
        v.app(|a| a.change_view(|v, g| v.set_zoom(1.0, None, g)));
        double_clicked(win, bx, by, NONE);
        assert_eq!(held(), (Some(i), true));
        capture_lost();
        assert_eq!(held().0, None);
        released(win, bx, by, true, NONE);
        assert_eq!(view().0, 1.0);
        double_clicked(win, bx, by, NONE);
        released(win, bx, by, true, NONE);
        assert_eq!(view().0, fit);
        // Over the canvas the arrows show; over one, the hand; a click pages.
        moved(win, x, y, false, NONE);
        let r = v.app(|a| a.arrow_rects()[1]);
        let (ax, ay) = (r.x + r.w / 2, r.y + r.h / 2);
        moved(win, ax, ay, false, NONE);
        assert_eq!(cursor(), Some(Cursor::Hand));
        pressed(win, ax, ay, true, NONE);
        capture_lost();
        assert!(v.app(|a| a.arrow_down.is_none()));
        assert!(win.seen(|s| s.invalid.contains(&Some(r))), "drawn again, let go");
        released(win, ax, ay, true, NONE);
        assert!(v.app(|a| a.pending_path.is_none()), "no click");
        pressed(win, ax, ay, true, NONE);
        released(win, ax, ay, true, NONE);
        assert!(timer_runs(win, REST_TIMER));
        v.until_shown("2.tif");
        // (They may be gone by now, on a busy PC: they rest after 1.5 s.)
        moved(win, x, y, false, NONE);
        moved(win, ax, ay, false, NONE);
        assert!(timer_runs(win, REST_TIMER) && v.app(|a| a.arrow_hot.is_some()));
        left();
        assert!(v.app(|a| a.arrow_hot.is_none() && !a.in_canvas_last));
        assert!(!timer_runs(win, REST_TIMER));
        v.end(dir);
    }

    /// §10.3, with the place the system suggests and in full screen.
    #[test]
    fn a_new_dpi() {
        let (v, dir) = viewer("dpi");
        let strip = v.app(|a| a.layout.toolbar.h);
        assert_eq!(v.app(|a| a.icons), [96, 96]);
        v.win.say_dpi(192, Some([0, 0, 1000, 800]));
        assert_eq!(v.app(|a| a.icons), [192, 192]);
        assert_eq!(v.app(|a| (a.dpi(), a.dpi_changes, a.layout.toolbar.h > strip)), (192, 1, true));
        assert_eq!(v.app(|a| a.buf.as_ref().map(|b| (b.w, b.h))), Some((1000, 800)));
        assert!(v.win.seen(|s| s.invalid.is_empty()), "painted before it returns");
        // The size stays: the strips are laid out again all the same.
        v.win.say_dpi(96, None);
        assert_eq!(v.app(|a| (a.layout.toolbar.h, a.buf.as_ref().map(|b| (b.w, b.h)))), (strip, Some((1000, 800))));
        assert!(key(v.win, Key::F11, NONE, false));
        let mut taken = false;
        dpi_changed(v.win, 96, || taken = true);
        assert!(!taken, "in full screen it covers its screen instead");
        // One that can't be is not believed.
        dpi_changed(v.win, 5, || ());
        assert_eq!(v.app(|a| (a.dpi(), a.dpi_changes)), (96, 4));
        v.end(dir);
    }
}
