//! The window procedure, what runs outside its handlers, and `run`.

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{CreateSolidBrush, InvalidateRect, ScreenToClient, UpdateWindow};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, VK_CONTROL, VK_ESCAPE, VK_F11, VK_NEXT, VK_PRIOR, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, MessageBoxW, PostMessageW, PostQuitMessage,
    SetCursor, SetTimer, SetWindowPos, TranslateMessage, HTCLIENT, MB_ICONERROR, MB_OK, MINMAXINFO, MSG,
    SIZE_MINIMIZED, SWP_NOACTIVATE, SWP_NOZORDER, WM_ACTIVATEAPP, WM_CAPTURECHANGED, WM_CHAR, WM_CLOSE, WM_DESTROY,
    WM_DISPLAYCHANGE, WM_DPICHANGED, WM_DROPFILES, WM_ERASEBKGND, WM_GETMINMAXINFO, WM_KEYDOWN, WM_LBUTTONDBLCLK,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_NOTIFY, WM_PAINT, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETCURSOR, WM_SIZE, WM_TIMER,
};

use super::opener::Trigger;
use super::render::{colorref, Layout, CANVAS, WINDOW};
use super::trace::{Clock, Tracer};
use super::view::View;
use super::words::APP_NAME;
use super::{
    arrows, bands, base_name, cache, chrome, env_is, first, fullscreen, handoff, input, loaded_modules, placement,
    region, remote, startup, steps, taskbar, testctl, the_opener, title, trace, wide, with_app, words, App, Request,
    Startup, ACTIVATE_MS, ACTIVATE_TIMER, APP, FIRST_MS, FIRST_TIMER, TEST_SIZE_ANY, UNCLOAK_MS, UNCLOAK_TIMER,
    WM_APP_ACTIVATE, WM_APP_AFTER_FIRST, WM_APP_BANDS, WM_APP_FIRST, WM_APP_HANDOFF, WM_APP_HIT, WM_APP_LOADED,
    WM_APP_OPENED, WM_APP_PREVIEW, WM_APP_REGION, WM_APP_REPAINT,
};

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // Handlers run inside `with_app`; anything that sends a message back to
    // this window synchronously (UpdateWindow, DestroyWindow) runs after it.
    let update = |now: Option<bool>| {
        if now == Some(true) {
            // SAFETY: our own window.
            unsafe {
                let _ = UpdateWindow(hwnd);
            }
        }
    };
    steps::message(msg);
    match msg {
        WM_ERASEBKGND => return LRESULT(1), // WM_PAINT covers every pixel
        WM_PAINT => {
            if with_app(|a| a.paint()).is_some() {
                return LRESULT(0);
            }
        }
        WM_SIZE => {
            if wp.0 as u32 != SIZE_MINIMIZED {
                update(with_app(|a| a.on_size()));
            }
            return LRESULT(0);
        }
        WM_DPICHANGED => {
            // §10.3: the new DPI (wParam's low word, X = Y for a window),
            // then the suggested rectangle (or the monitor again in full
            // screen); the WM_SIZE that sends, and on_size here when the size
            // stayed, lay out the strips, the font and the bar at the new DPI
            // and refit when fitted (else keep zoom and centre, then clamp).
            let dpi = (wp.0 & 0xFFFF) as u32;
            let full = with_app(|a| {
                if (48..=960).contains(&dpi) {
                    a.dpi_seen = Some(dpi);
                    // The icons at the new DPI.
                    if let Some(icon) = a.taskbar.as_ref().and_then(|t| t.icon.clone()) {
                        a.icons = taskbar::set_icon(a.hwnd, &icon, dpi, a.icons);
                    }
                }
                a.dpi_changes += 1;
                a.check_remote();
                a.full.is_some()
            });
            if full == Some(true) {
                fullscreen::cover(hwnd);
            } else if lp.0 != 0 {
                // SAFETY: lParam of WM_DPICHANGED is the suggested RECT.
                let r = unsafe { *(lp.0 as *const RECT) };
                unsafe {
                    let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                }
            }
            update(with_app(|a| {
                a.on_size();
                a.fit_bar();
                a.invalidate(None);
                true
            }));
            return LRESULT(0);
        }
        WM_DISPLAYCHANGE => {
            if with_app(|a| {
                a.check_remote();
                a.full.is_some()
            }) == Some(true)
            {
                fullscreen::cover(hwnd);
            }
        }
        WM_ACTIVATEAPP => {
            with_app(|a| a.check_remote());
        }
        WM_APP_OPENED => {
            update(with_app(|a| a.on_opened()));
            after(hwnd);
            return LRESULT(0);
        }
        WM_APP_LOADED => {
            update(with_app(|a| a.on_loaded(wp.0 as u64)));
            after(hwnd);
            return LRESULT(0);
        }
        WM_APP_FIRST => {
            update(with_app(|a| a.on_first()));
            after(hwnd);
            return LRESULT(0);
        }
        WM_APP_ACTIVATE => {
            with_app(|a| a.activate());
            return LRESULT(0);
        }
        WM_DROPFILES => {
            // SAFETY: wParam of WM_DROPFILES is its HDROP.
            if let Some(path) = unsafe { input::dropped(wp.0) } {
                with_app(|a| a.open_path(PathBuf::from(path), Trigger::Drop));
            }
            return LRESULT(0);
        }
        WM_TIMER => {
            update(with_app(|a| a.on_timer(wp.0)));
            return LRESULT(0);
        }
        WM_MOUSEMOVE => {
            let t0 = Instant::now();
            let (x, y) = xy(lp);
            // MK_LBUTTON | MK_RBUTTON | MK_MBUTTON | MK_XBUTTON1 | MK_XBUTTON2
            let buttons = wp.0 & (0x01 | 0x02 | 0x10 | 0x20 | 0x40) != 0;
            let dragged = with_app(|a| {
                if a.drag.is_some() {
                    a.on_move(x, y)
                } else {
                    a.on_pointer(x, y, buttons);
                    false
                }
            });
            if dragged == Some(true) {
                // SAFETY: our own window.
                unsafe {
                    let _ = UpdateWindow(hwnd);
                }
                let total = t0.elapsed().as_secs_f64() * 1e3;
                with_app(|a| {
                    if a.test_mode && a.pan_log.len() < 10_000 {
                        a.pan_log.push((total, a.last_render_ms));
                    }
                });
            }
            return LRESULT(0);
        }
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN => {
            let (x, y) = xy(lp);
            let left = msg == WM_LBUTTONDOWN;
            if with_app(|a| (left && (a.on_bar_press(x, y) || a.on_button_press(x, y) || a.on_arrow_press(x, y))) || a.on_press(x, y))
                == Some(true)
            {
                // SAFETY: our own window.
                unsafe {
                    SetCapture(hwnd);
                }
            }
            return LRESULT(0);
        }
        WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP => {
            let (x, y) = xy(lp);
            if msg == WM_LBUTTONUP {
                if let Some(Some(now)) =
                    with_app(|a| a.on_bar_release(x, y).or_else(|| a.on_button_release(x, y)).or_else(|| a.on_arrow_release(x, y)))
                {
                    // SAFETY: no arguments; the capture is ours.
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    update(Some(now));
                    after(hwnd);
                    return LRESULT(0);
                }
            }
            if with_app(|a| a.on_release()) == Some(true) {
                // SAFETY: no arguments; the capture is ours.
                unsafe {
                    let _ = ReleaseCapture();
                }
            }
            return LRESULT(0);
        }
        WM_CAPTURECHANGED => {
            // Another window took the mouse: the drag ends there.
            if lp.0 != hwnd.0 as isize {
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
                });
            }
            return LRESULT(0);
        }
        WM_MOUSELEAVE => {
            with_app(|a| a.on_leave());
            return LRESULT(0);
        }
        WM_NOTIFY => {
            // SAFETY: lParam of WM_NOTIFY is an NMHDR (the tooltip's).
            if lp.0 != 0 && unsafe { chrome::on_notify(lp) } {
                return LRESULT(0);
            }
        }
        WM_SETCURSOR => {
            if (lp.0 & 0xFFFF) as u32 == HTCLIENT {
                if let Some(Some(c)) = with_app(|a| a.drag.and(a.closed_hand)) {
                    // SAFETY: our own cursor.
                    unsafe {
                        SetCursor(Some(c));
                    }
                    return LRESULT(1);
                }
                // The arrows' pointing hand (`PointingHandCursor`).
                if with_app(|a| a.drag.is_none() && a.last_pointer.and_then(|(x, y)| a.arrow_at(x, y)).is_some()) == Some(true) {
                    // SAFETY: a system cursor.
                    unsafe {
                        if let Ok(c) = windows::Win32::UI::WindowsAndMessaging::LoadCursorW(None, windows::Win32::UI::WindowsAndMessaging::IDC_HAND) {
                            SetCursor(Some(c));
                        }
                    }
                    return LRESULT(1);
                }
            }
        }
        WM_LBUTTONDBLCLK => {
            let (x, y) = xy(lp);
            // Qt's buttons take a double-click as a second press (QWidget's
            // mouseDoubleClickEvent), and the full-screen bar is not the
            // canvas: only a double-click on the canvas itself zooms.
            if with_app(|a| a.on_bar_press(x, y) || a.on_button_press(x, y) || a.on_arrow_press(x, y)) == Some(true) {
                // SAFETY: our own window.
                unsafe {
                    SetCapture(hwnd);
                }
                return LRESULT(0);
            }
            update(with_app(|a| a.on_double_click(x, y)));
            return LRESULT(0);
        }
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
            // Screen px; Qt's angleDelta: the vertical delta, else the
            // horizontal one with its sign turned (Qt's convention).
            let delta = (wp.0 >> 16) as u16 as i16 as i32;
            let delta = if msg == WM_MOUSEHWHEEL { -delta } else { delta };
            let mut pt = POINT { x: (lp.0 & 0xFFFF) as u16 as i16 as i32, y: ((lp.0 >> 16) & 0xFFFF) as u16 as i16 as i32 };
            // SAFETY: our own window and a POINT.
            unsafe {
                let _ = ScreenToClient(hwnd, &mut pt);
            }
            update(with_app(|a| a.on_wheel(pt.x, pt.y, delta)));
            return LRESULT(0);
        }
        WM_KEYDOWN => {
            // SAFETY: no arguments.
            let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
            // SAFETY: no arguments. (Test only: `modifiers` says Ctrl is down,
            // for keys posted by the test, which do not change the key state.)
            let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0 || with_app(|a| a.ctrl_override) == Some(true);
            let vk = wp.0 as u16;
            if vk == VK_NEXT.0 || vk == VK_PRIOR.0 {
                // PgDn / PgUp, held too: each press asks; only the newest is opened.
                let step = if vk == VK_NEXT.0 { 1 } else { -1 };
                // A cache hit is presented before the handler returns (§9).
                update(with_app(|a| a.open_neighbour(step, Trigger::Key)));
                return LRESULT(0);
            }
            if vk == b'S' as u16 && ctrl {
                // Ctrl+S: Save as (waits for a RAW's real data, §12b).
                update(with_app(|a| a.act(words::Act::SaveAs)));
                return LRESULT(0);
            }
            if vk == b'O' as u16 && ctrl {
                with_app(|a| a.want_dialog = true);
                after(hwnd);
                return LRESULT(0);
            }
            // F11 toggles full screen; Esc leaves it (`keyPressEvent`, 2186-2195).
            if vk == VK_F11.0 || (vk == VK_ESCAPE.0 && with_app(|a| a.full.is_some()) == Some(true)) {
                with_app(|a| a.want_full = true);
                after(hwnd);
                return LRESULT(0);
            }
            if let Some(Some(now)) = with_app(|a| a.on_arrow(wp.0 as u16, shift)) {
                update(Some(now));
                return LRESULT(0);
            }
        }
        WM_CHAR => {
            if let Some(ch) = char::from_u32(wp.0 as u32) {
                if let Some(Some(now)) = with_app(|a| a.on_char(ch)) {
                    update(Some(now));
                    return LRESULT(0);
                }
            }
        }
        WM_APP_BANDS => {
            bands::POSTED.store(false, Ordering::Release);
            update(with_app(|a| a.on_bands()));
            return LRESULT(0);
        }
        WM_APP_PREVIEW => {
            update(with_app(|a| a.on_preview()));
            return LRESULT(0);
        }
        WM_APP_REGION => {
            update(with_app(|a| a.on_region()));
            return LRESULT(0);
        }
        WM_APP_HIT => {
            with_app(|a| a.after_hit());
            return LRESULT(0);
        }
        WM_APP_HANDOFF => {
            update(with_app(|a| a.on_handoff(wp.0, lp.0 as u32)));
            after(hwnd);
            return LRESULT(0);
        }
        WM_GETMINMAXINFO => {
            if TEST_SIZE_ANY.load(Ordering::Relaxed) {
                // DFV_TEST_SIZE: any client size asked for, also larger than the screen.
                // SAFETY: lParam of WM_GETMINMAXINFO is a MINMAXINFO.
                let mm = unsafe { &mut *(lp.0 as *mut MINMAXINFO) };
                mm.ptMaxTrackSize = POINT { x: 32767, y: 32767 };
                return LRESULT(0);
            }
        }
        testctl::WM_APP_SYNC => {
            testctl::synced(wp.0 as u64);
            return LRESULT(0);
        }
        WM_APP_REPAINT => {
            // The back buffer is kept: one SetDIBitsToDevice, no resample.
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            return LRESULT(0);
        }
        WM_APP_AFTER_FIRST => {
            // §3.5: the test pipe and a waiting box now; fonts and text, the
            // band watcher, drag and drop, the taskbar identity come here
            // with their tasks.
            with_app(|a| a.after_first());
            after(hwnd);
            return LRESULT(0);
        }
        testctl::WM_APP_TEST => {
            // Only the pipe thread's own Job (any other sender's lParam is
            // not ours to read).
            if let Some(p) = testctl::job_for(lp.0) {
                // SAFETY: the pipe thread's Job, alive until SendMessageW returns.
                let job = unsafe { &mut *p };
                job.reply = with_app(|a| a.test_op(&job.op));
            }
            return LRESULT(0);
        }
        WM_CLOSE => {
            // §10.1: the place is saved (not in full screen, not under DFV_TEST_SIZE).
            with_app(|a| a.save_place());
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            return LRESULT(0);
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            return LRESULT(0);
        }
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

/// After a handler, with no borrow of the window's state: the message boxes
/// it asked for, and the open dialog (both run modal loops that paint this
/// window); the dialog's choice is opened.
fn after(hwnd: HWND) {
    if with_app(|a| std::mem::take(&mut a.want_full)) == Some(true) {
        toggle_full_screen(hwnd);
    }
    if let Some(Some(m)) = with_app(|a| a.want_move.take()) {
        // Hidden for the tools, or back from them (§13.1 steps 6-7).
        handoff::apply(hwnd, m);
    }
    while let Some(Some(text)) = with_app(|a| (!a.late_boxes.is_empty()).then(|| a.late_boxes.remove(0))) {
        with_app(|a| a.modal = true);
        show_box(hwnd, &text);
        with_app(|a| a.modal = false);
    }
    if with_app(|a| std::mem::take(&mut a.want_dialog)) == Some(true) {
        if let Some(start) = with_app(|a| a.dialog_folder()) {
            with_app(|a| a.modal = true);
            let chosen = input::choose_image(hwnd, &start);
            with_app(|a| a.modal = false);
            if let Some(path) = chosen {
                with_app(|a| a.open_path(PathBuf::from(path), Trigger::Open));
            }
        }
    }
}

/// `toggle_fullscreen` (2197-2210), outside every handler: the window's
/// style and size change here, and the WM_SIZE that sends is handled at once.
fn toggle_full_screen(hwnd: HWND) {
    let Some(saved) = with_app(|a| a.full) else { return };
    match saved {
        None => {
            let Some(s) = fullscreen::keep(hwnd) else { return };
            // In full screen from here on: the WM_SIZE lays out with no strips.
            with_app(|a| a.full = Some(s));
            fullscreen::enter(hwnd, &s);
        }
        Some(s) => {
            with_app(|a| {
                a.full = None;
                a.bar.hide();
            });
            fullscreen::leave(hwnd, &s);
        }
    }
    if with_app(|a| a.full_changed()) == Some(true) {
        // SAFETY: our own window.
        unsafe {
            let _ = UpdateWindow(hwnd);
        }
    }
}

/// Signed client coordinates of a mouse message's lParam.
fn xy(lp: LPARAM) -> (i32, i32) {
    ((lp.0 & 0xFFFF) as u16 as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as u16 as i16 as i32)
}

/// A message box over the window (`QMessageBox.critical`: the app's name as
/// title, the error icon, OK).
fn show_box(hwnd: HWND, text: &str) {
    let t = wide(text);
    let caption = wide(APP_NAME);
    // SAFETY: NUL-terminated texts; our own window as owner.
    unsafe {
        MessageBoxW(Some(hwnd), PCWSTR(t.as_ptr()), PCWSTR(caption.as_ptr()), MB_OK | MB_ICONERROR);
    }
}

/// `DFV_TEST_SIZE=WxH`: a client size of at least 1 x 1.
fn test_size() -> Option<(i32, i32)> {
    let v = std::env::var("DFV_TEST_SIZE").ok()?;
    let (w, h) = v.trim().split_once(['x', 'X'])?;
    let (w, h) = (w.trim().parse::<i32>().ok()?, h.trim().parse::<i32>().ok()?);
    (w > 0 && h > 0 && w <= 16384 && h <= 16384).then_some((w, h))
}

/// The viewer, on the main thread, until its window is closed. `path`: the
/// file named on the command line (§2.1). Gives the exit code.
pub fn run(path: Option<PathBuf>) -> i32 {
    // P4-1: the start-up steps, stamped only when traced (or a floor run).
    let trace_path: Option<OsString> = std::env::var_os("DFV_TRACE").filter(|v| !v.is_empty());
    let exit_at = std::env::var("DFV_SIM_EXIT_AT").ok().and_then(|v| steps::Step::exit_point(&v));
    steps::init(trace_path.is_some() || exit_at.is_some());
    steps::stamp(steps::Step::Main);
    sim_exit(exit_at, steps::Step::Main, trace_path.as_ref());
    // 1. Per-monitor DPI awareness, first (fails harmlessly if a manifest set it).
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    steps::stamp(steps::Step::Dpi);
    let main_entered = trace::now();
    let clock = Clock::new();
    let started = Instant::now();
    // P4-2: the small-PC CPU cap (DFV_SIM_CPU, hidden; one variable read)
    // before any picture is drawn, a preview included.
    dfv_engine::budget::apply_sim_cpu();
    // 2. The decode thread (the opener's), at once.
    let opener = the_opener();
    let test_mode = env_is("DFV_TEST", "1");
    if first::show_variant() == first::Show::Preload {
        // Show variant c (P4-5): the show's DLLs mapped before it needs them.
        first::preload();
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
    // (Only the name of DFV_TRACE: the file is opened by the trace thread after the first paint.)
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
    TEST_SIZE_ANY.store(test_size.is_some(), Ordering::Relaxed);
    // The Remote Desktop rule (§12a): one user32 call; DFV_TEST_REMOTE=1
    // (test mode only) forces it on.
    let remote = remote::Remote::new(test_mode && env_is("DFV_TEST_REMOTE", "1"));

    // 4. The class.
    if !startup::register(Some(wndproc)) {
        return 1;
    }
    steps::stamp(steps::Step::Class);
    // SAFETY: plain GDI calls.
    let (window_brush, canvas_brush) =
        unsafe { (CreateSolidBrush(COLORREF(colorref(WINDOW))), CreateSolidBrush(COLORREF(colorref(CANVAS)))) };
    APP.with(|a| {
        *a.borrow_mut() = Some(App {
            hwnd: HWND::default(),
            clock,
            startup: Startup { process_created, main_entered, ..Default::default() },
            fade_off,
            test_mode,
            window_brush,
            canvas_brush,
            picture: None,
            open_error: None,
            opened: None,
            loaded: None,
            opener,
            cache: cache::get(opener, prefetch_on),
            hit_after: None,
            pending_path: path.as_ref().map(|p| std::path::absolute(p).unwrap_or_else(|_| p.clone())),
            paging_from: path.as_ref().map(|p| std::path::absolute(p).unwrap_or_else(|_| p.clone())),
            page_key: None,
            request,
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
            drawn: Vec::new(),
            resets_seen: 0,
            frame_made: false,
            complete: false,
            bands_timer: false,
            first_due: false,
            first_paint_done: None,
            full_paint_done: None,
            last_paint: None,
            repaint_asked: false,
            first: None,
            first_adopted: false,
            first_miss: "",
            activate_pending: false,
            cloaked: false,
            scale_ms: 0.0,
            modules: None,
            modules_before_show: None,
            mem_peak: Vec::new(),
            tracer: trace_path.clone().map(Tracer::new),
            test_size,
            pending_boxes: Vec::new(),
            boxes: Vec::new(),
            pipe: false,
            dumps: 0,
            drag: None,
            closed_hand: None,
            levels_cleared: 0,
            full_draws: 0,
            shifts: 0,
            fallback_rows: 0,
            fallback: Vec::new(),
            last_render_ms: 0.0,
            pan_log: Vec::new(),
            chrome: chrome::Chrome::new(),
            text_ready: false,
            tracking: false,
            busy_timer: false,
            empty_text: None,
            hovers: 0,
            regions: region::Regions::default(),
            region_drawn: false,
            after_first_done: false,
            late_boxes: Vec::new(),
            test_dpi,
            pending_preview: None,
            waiting: None,
            preview_rows: Vec::new(),
            filled: Vec::new(),
            fill_changed: Vec::new(),
            coarse_for: None,
            colour_override: None,
            full: None,
            bar: fullscreen::Bar::new(),
            want_full: false,
            watch_timer: false,
            slide_timer: false,
            foreground_override: false,
            modal: false,
            remote,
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
            raw_wait: None,
            raw_waits_done: 0,
            handoff: None,
            handoff_seq: 0,
            tool_wait: None,
            want_move: None,
            handoffs_started: 0,
            handoffs_returned: 0,
            last_child_exit: None,
            ctrl_override: false,
        })
    });
    if let Some(p) = &path {
        // `open_path` (1861-1863): drawn once text may be (§3.5).
        with_app(|a| {
            a.say(words::opening(&base_name(p)));
            a.chrome.texts.bar = chrome::LoadBar { visible: true, busy: true, value: 0, phase: 0, still: false };
        });
    }
    // 5. The window, hidden, already titled.
    let t = title(path.as_deref());
    let saved = if test_size.is_some() { None } else { settings.saved };
    // Show variant b (P4-5): a window shown maximised is made maximised.
    let maximised = first::show_variant() == first::Show::NoActivate && startup::shows_maximised(saved);
    let Some(hwnd) = startup::create(&t, saved, maximised) else { return 1 };
    if let Some((w, h)) = test_size {
        // A normal window of that client size, at the work area's corner + 40.
        startup::place_test(hwnd, w, h);
    }
    let window_created = trace::now();
    steps::stamp(steps::Step::Created);
    sim_exit(exit_at, steps::Step::Created, trace_path.as_ref());
    with_app(|a| {
        a.hwnd = hwnd;
        a.startup.window_created = window_created;
    });
    // 6. DWM: dark title bar, and the fade switch (on by default, decision 7).
    startup::dwm(hwnd, fade_off);
    steps::stamp(steps::Step::Dwm);
    if test_mode && trace_path.is_some() {
        // The DLLs Windows loads during the show are the difference (P4-1).
        let m = loaded_modules();
        with_app(|a| a.modules_before_show = Some(m));
    }
    // P4-5: the first frame is drawn off this thread while the show runs,
    // for the client area the window will have once shown.
    if path.is_some() && exit_at.is_none() {
        let (w, h) = startup::client_after_show(hwnd, saved);
        let dpi = with_app(|a| a.dpi()).unwrap_or(96);
        let f = first::start(opener, first::Target { w, h, dpi }, hwnd, WM_APP_FIRST, started, FIRST_MS);
        with_app(|a| a.first = f);
    }
    if first::lost_variant() == first::Lost::Cloak {
        // Lost-paint variant b: shown cloaked, uncloaked by the first frame's paint.
        startup::cloak(hwnd, true);
        with_app(|a| a.cloaked = true);
        // SAFETY: our own window.
        unsafe { SetTimer(Some(hwnd), UNCLOAK_TIMER, UNCLOAK_MS, None) };
    }
    // 7. Show.
    steps::show_begin();
    let activated = startup::show(hwnd, saved, first::show_variant() != first::Show::NoActivate);
    let window_shown = trace::now();
    steps::show_end();
    sim_exit(exit_at, steps::Step::ShowEnd, trace_path.as_ref());
    with_app(|a| {
        a.startup.window_shown = window_shown;
        if !activated {
            a.activate_pending = true;
        }
    });
    if !activated {
        // SAFETY: our own window.
        unsafe { SetTimer(Some(hwnd), ACTIVATE_TIMER, ACTIVATE_MS, None) };
    }
    // 8. The decode thread may post now; the 30 ms rule from main_entered.
    opener.publish(hwnd.0 as isize);
    steps::stamp(steps::Step::Published);
    // P4-5: the first frame, if the `dfv-first` thread has it, presented now.
    if with_app(|a| a.on_first()) == Some(true) {
        // SAFETY: our own window.
        unsafe {
            let _ = UpdateWindow(hwnd);
        }
    }
    if path.is_none() {
        // The empty canvas is the first frame (§6.6; its text comes with P3-4).
        if with_app(|a| a.first_frame()) == Some(true) {
            // SAFETY: our own window.
            unsafe {
                let _ = UpdateWindow(hwnd);
            }
        }
    } else {
        let left = FIRST_MS - started.elapsed().as_secs_f64() * 1e3;
        // SAFETY: our own window.
        unsafe {
            if left >= 10.0 {
                SetTimer(Some(hwnd), FIRST_TIMER, left.ceil() as u32, None);
            } else {
                // A timer would come a whole tick late (10 ms at the least,
                // and Windows' 15.6 ms clock): look now, once the queue's
                // messages before it are handled.
                let _ = PostMessageW(Some(hwnd), WM_TIMER, WPARAM(FIRST_TIMER), LPARAM(0));
            }
        }
    }
    let mut msg = MSG::default();
    // SAFETY: the standard message loop.
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    // A load still running is told to stop; the process ends right after.
    let tracer = APP.with(|a| a.borrow_mut().take()).and_then(|mut app| {
        if let Some(p) = app.picture.take() {
            app.retire_picture(p);
        }
        let t = app.tracer.take();
        // The pictures are left for the OS to free.
        std::mem::forget(app);
        t
    });
    if let Some(mut t) = tracer {
        // The steps line (P4-1): every step stamped, after the pictures' lines.
        t.raw(trace::steps_line(
            process_created,
            main_entered,
            None,
            &steps::json(&steps::list()),
            &steps::show_messages_json(),
        ));
        t.finish(Duration::from_millis(500));
    }
    0
}

/// `DFV_SIM_EXIT_AT=main|created|shown` (P4-1, PHASE4_DESIGN 3.1): at that
/// step, write the steps line (when traced) and end the process at once:
/// the floor of start-up for this exe.
fn sim_exit(at: Option<steps::Step>, here: steps::Step, trace_path: Option<&OsString>) {
    if at != Some(here) {
        return;
    }
    if let Some(p) = trace_path {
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
