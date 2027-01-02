//! The viewer on Windows: the window procedure, which only turns Windows'
//! messages into the calls of `app_events`, and `run`, which makes the window,
//! shows it and runs its messages between the steps of `app_start`.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F11, VK_HOME, VK_LEFT, VK_NEXT, VK_OEM_COMMA,
    VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, PostQuitMessage, SetWindowPos, TranslateMessage,
    AppendMenuW, GetMenuState, HMENU, HTCLIENT, MF_BYCOMMAND, MF_SEPARATOR, MF_STRING, MINMAXINFO, MSG, SIZE_MINIMIZED,
    SWP_NOACTIVATE, SWP_NOZORDER, WM_ACTIVATEAPP, WM_CAPTURECHANGED,
    WM_CHAR, WM_CLOSE, WM_DESTROY, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_DROPFILES, WM_ERASEBKGND, WM_GETMINMAXINFO,
    WM_INITMENUPOPUP, WM_SYSCOMMAND,
    WM_GETOBJECT, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN,
    WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NOTIFY, WM_PAINT, WM_RBUTTONDOWN, WM_RBUTTONUP,
    WM_SETCURSOR, WM_SETFOCUS, WM_SETTINGCHANGE, WM_SIZE, WM_SYSCOLORCHANGE, WM_THEMECHANGED, WM_TIMER,
};

use super::app_start::{Start, Traced};
use super::os::access_win;
use super::os::win::{make_brushes, msg_of, restyle_seconds, wide, ASKED};
use super::os::{Key, Mods, Win};
use super::ui::style;
use super::words::SETTINGS_LINE;
use super::{app_events, chrome, first, input, startup, steps, with_app};

/// `DFV_TEST_SIZE` asked for a window that may be larger than the screen.
static TEST_SIZE_ANY: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let win = Win(hwnd.0 as isize);
    steps::message(msg);
    match msg {
        WM_ERASEBKGND => return LRESULT(1), // WM_PAINT covers every pixel
        WM_PAINT => {
            if app_events::paint() {
                access_win::tell(win.0, app_events::parts);
                return LRESULT(0);
            }
        }
        WM_GETOBJECT => {
            if let Some(answer) = access_win::get_object(win.0, wp.0, lp.0, win.is_front(), app_events::parts) {
                return LRESULT(answer);
            }
        }
        ASKED => {
            // (Not while a box is up in front of it.)
            let all = access_win::wanted(win.0).into_iter().filter(|_| win.enabled());
            all.for_each(|(key, what)| app_events::asked(win, key, what));
            access_win::tell(win.0, app_events::parts);
            return LRESULT(0);
        }
        WM_SETFOCUS | WM_KILLFOCUS => access_win::front(win.0, msg == WM_SETFOCUS),
        WM_SETTINGCHANGE | WM_SYSCOLORCHANGE | WM_THEMECHANGED => wants(win),
        WM_SIZE => {
            if wp.0 as u32 != SIZE_MINIMIZED {
                app_events::sized(win);
            }
            return LRESULT(0);
        }
        WM_DPICHANGED => {
            // The new DPI is wParam's low word (X = Y for a window).
            app_events::dpi_changed(win, (wp.0 & 0xFFFF) as u32, || {
                if lp.0 != 0 {
                    // SAFETY: lParam of WM_DPICHANGED is the suggested RECT.
                    let r = unsafe { *(lp.0 as *const RECT) };
                    // SAFETY: our own window.
                    unsafe {
                        let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                    }
                }
            });
            return LRESULT(0);
        }
        WM_DISPLAYCHANGE => app_events::screens_changed(win),
        WM_ACTIVATEAPP => {
            app_events::front_changed();
            wants(win);
        }
        WM_DROPFILES => {
            // SAFETY: wParam of WM_DROPFILES is its HDROP.
            app_events::dropped(unsafe { input::dropped(wp.0) });
            return LRESULT(0);
        }
        WM_TIMER => {
            app_events::timer(win, wp.0);
            return LRESULT(0);
        }
        WM_MOUSEMOVE => {
            let (x, y) = xy(lp);
            app_events::moved(win, x, y, wp.0 & MK_BUTTONS != 0, held(wp));
            return LRESULT(0);
        }
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN => {
            let (x, y) = xy(lp);
            app_events::pressed(win, x, y, msg == WM_LBUTTONDOWN, held(wp));
            return LRESULT(0);
        }
        WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP => {
            let (x, y) = xy(lp);
            app_events::released(win, x, y, msg == WM_LBUTTONUP, held(wp));
            return LRESULT(0);
        }
        WM_CAPTURECHANGED => {
            if lp.0 != hwnd.0 as isize {
                app_events::capture_lost();
            }
            return LRESULT(0);
        }
        WM_MOUSELEAVE => {
            app_events::left();
            return LRESULT(0);
        }
        WM_NOTIFY => {
            // SAFETY: lParam of WM_NOTIFY is an NMHDR (the tooltip's).
            if lp.0 != 0 && unsafe { chrome::on_notify(lp) } {
                return LRESULT(0);
            }
        }
        WM_SETCURSOR => {
            if (lp.0 & 0xFFFF) as u32 == HTCLIENT && app_events::cursor().is_some_and(|c| win.cursor(c)) {
                return LRESULT(1);
            }
        }
        WM_LBUTTONDBLCLK => {
            let (x, y) = xy(lp);
            app_events::double_clicked(win, x, y, held(wp));
            return LRESULT(0);
        }
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
            let (x, y, delta) = wheel(hwnd, msg, wp, lp);
            app_events::wheel(win, x, y, delta, held(wp));
            return LRESULT(0);
        }
        WM_KEYUP => access_win::tell(win.0, app_events::parts),
        WM_KEYDOWN => {
            let Mods { shift, ctrl } = keys_held();
            // (Test only: `modifiers` says Ctrl is down, for keys posted by
            // the test, which do not change the key state.)
            let ctrl = ctrl || with_app(|a| a.ctrl_override) == Some(true);
            if key_of(wp.0 as u16, ctrl).is_some_and(|k| app_events::key(win, k, Mods { shift, ctrl }, repeats(lp))) {
                return LRESULT(0);
            }
        }
        WM_CHAR => {
            if typed(wp.0 as u32).is_some_and(|k| app_events::key(win, k, Mods::default(), repeats(lp))) {
                return LRESULT(0);
            }
        }
        // The window's own menu (Alt+Space, or a click on the title) has the settings, too:
        // put in when it is first opened, so that nothing of it is there before.
        WM_INITMENUPOPUP if (lp.0 >> 16) & 0xFFFF != 0 => add_settings(HMENU(wp.0 as *mut _)),
        WM_SYSCOMMAND if wp.0 & 0xFFF0 == SETTINGS => {
            app_events::settings(win);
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
        WM_CLOSE => {
            if app_events::closing() {
                // SAFETY: our own window.
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
            }
            return LRESULT(0);
        }
        WM_DESTROY => {
            access_win::gone(win.0);
            // SAFETY: no pointers.
            unsafe { PostQuitMessage(0) };
            return LRESULT(0);
        }
        _ => {
            if let Some(m) = msg_of(msg, wp, lp) {
                app_events::message(win, m);
                return LRESULT(0);
            }
        }
    }
    // SAFETY: the message as it came.
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

/// The number of our line in the window's menu. (Windows keeps the last four bits for
/// itself; its own numbers begin at 0xF000.)
const SETTINGS: usize = 0x0100;

fn add_settings(menu: HMENU) {
    // SAFETY: the menu that is being opened, and a text that lives.
    unsafe {
        if GetMenuState(menu, SETTINGS as u32, MF_BYCOMMAND) == u32::MAX {
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, SETTINGS, PCWSTR(wide(SETTINGS_LINE).as_ptr()));
        }
    }
}

/// The user has perhaps set other colours or another size of the text.
fn wants(win: Win) {
    if app_events::wants(win) {
        restyle_seconds();
    }
}

/// Where a wheel message was, in client pixels, and how far it turned. Its
/// lParam has screen pixels; Qt's angleDelta: the vertical delta, else the
/// horizontal one with its sign turned (Qt's convention).
pub(super) fn wheel(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> (i32, i32, i32) {
    let delta = (wp.0 >> 16) as u16 as i16 as i32;
    let delta = if msg == WM_MOUSEHWHEEL { -delta } else { delta };
    let (x, y) = xy(lp);
    let mut pt = POINT { x, y };
    // SAFETY: our own window and a POINT.
    unsafe {
        let _ = ScreenToClient(hwnd, &mut pt);
    }
    (pt.x, pt.y, delta)
}

/// Shift and Ctrl at the key message being handled.
pub(super) fn keys_held() -> Mods {
    // SAFETY: no arguments.
    let down = |vk: u16| unsafe { GetKeyState(vk as i32) } < 0;
    Mods { shift: down(VK_SHIFT.0), ctrl: down(VK_CONTROL.0) }
}

/// A WM_KEYDOWN or WM_CHAR is of a key that is still held (bit 30 of lParam:
/// it was down before).
pub(super) fn repeats(lp: LPARAM) -> bool {
    lp.0 & 1 << 30 != 0
}

/// Signed coordinates of a mouse message's lParam.
pub(super) fn xy(lp: LPARAM) -> (i32, i32) {
    ((lp.0 & 0xFFFF) as u16 as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as u16 as i16 as i32)
}

/// MK_LBUTTON | MK_RBUTTON | MK_MBUTTON | MK_XBUTTON1 | MK_XBUTTON2 of a mouse
/// message's wParam.
const MK_BUTTONS: usize = 0x01 | 0x02 | 0x10 | 0x20 | 0x40;

/// MK_SHIFT and MK_CONTROL of a mouse message's wParam.
pub(super) fn held(wp: WPARAM) -> Mods {
    Mods { shift: wp.0 & 0x04 != 0, ctrl: wp.0 & 0x08 != 0 }
}

/// The key a WM_KEYDOWN is about. A letter or a digit only with Ctrl: without
/// it a WM_CHAR says what was typed (`typed`).
pub(super) fn key_of(vk: u16, ctrl: bool) -> Option<Key> {
    const NAMED: [(u16, Key); 14] = [
        (VK_NEXT.0, Key::PageDown),
        (VK_PRIOR.0, Key::PageUp),
        (VK_LEFT.0, Key::Left),
        (VK_RIGHT.0, Key::Right),
        (VK_UP.0, Key::Up),
        (VK_DOWN.0, Key::Down),
        (VK_HOME.0, Key::Home),
        (VK_END.0, Key::End),
        (VK_RETURN.0, Key::Enter),
        (VK_ESCAPE.0, Key::Escape),
        (VK_TAB.0, Key::Tab),
        (VK_BACK.0, Key::Backspace),
        (VK_DELETE.0, Key::Delete),
        (VK_F11.0, Key::F11),
    ];
    if let Some((_, k)) = NAMED.iter().find(|(v, _)| *v == vk) {
        return Some(*k);
    }
    if vk == VK_OEM_COMMA.0 {
        return ctrl.then_some(Key::Char(','));
    }
    let ch = u8::try_from(vk).ok().filter(|c| c.is_ascii_uppercase() || c.is_ascii_digit())?;
    ctrl.then_some(Key::Char(ch.to_ascii_lowercase() as char))
}

/// What a WM_CHAR typed: no control characters (Enter, Tab, Ctrl+letter: their
/// WM_KEYDOWN has been heard), no half of a pair.
pub(super) fn typed(unit: u32) -> Option<Key> {
    char::from_u32(unit).filter(|c| !c.is_control()).map(Key::Char)
}

/// The viewer, on the main thread, until its window is closed. `path`: the
/// file named on the command line (§2.1). Gives the exit code.
pub fn run(path: Option<PathBuf>) -> i32 {
    // P4-1: the start-up steps, stamped only when traced (or a floor run).
    let traced = Traced::begin();
    // 1. Per-monitor DPI awareness, first (fails harmlessly if a manifest set it).
    // SAFETY: no pointers.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    steps::stamp(steps::Step::Dpi);
    // 2., 3. The decode thread, at once; window.ini.
    let start = Start::read(traced, path);
    TEST_SIZE_ANY.store(start.test_size.is_some(), Ordering::Relaxed);
    // 4. The class.
    if !startup::register(Some(wndproc)) {
        return 1;
    }
    steps::stamp(steps::Step::Class);
    // (What the user has set, before anything of ours has a colour.)
    style::want(super::os::wants());
    make_brushes();
    start.make_app();
    // 5. The window, hidden, already titled.
    // Show variant b (P4-5): a window shown maximised is made maximised.
    let maximised = first::show_variant() == first::Show::NoActivate && startup::shows_maximised(start.saved);
    let Some(hwnd) = startup::create(&wide(&start.title()), start.saved, maximised) else { return 1 };
    if let Some((w, h)) = start.test_size {
        // A normal window of that client size, at the work area's corner + 40.
        startup::place_test(hwnd, w, h);
    }
    let win = Win(hwnd.0 as isize);
    start.created(win);
    // 6. DWM: dark title bar, and the fade switch (on by default, decision 7).
    startup::dwm(hwnd, start.fade_off);
    steps::stamp(steps::Step::Dwm);
    start.before_show(win, || startup::client_after_show(hwnd, start.saved));
    // 7. Show.
    let activated = startup::show(hwnd, start.saved, first::show_variant() != first::Show::NoActivate);
    start.shown(win, activated);
    let mut msg = MSG::default();
    // SAFETY: the standard message loop.
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    start.end();
    0
}

#[cfg(test)]
mod tests {
    use windows::Win32::UI::WindowsAndMessaging::{HTCAPTION, WM_APP};

    use super::super::app_start::{pictures, Viewer};
    use super::super::os::Cursor;
    use super::super::tools::slot_tests::dummy;
    use super::*;

    #[test]
    fn the_keys_of_a_keydown() {
        // (virtual-key code, what it is with Ctrl up, with Ctrl down): the
        // numbers of WinUser.h, not the names used above.
        let same = [
            (0x08, Key::Backspace),
            (0x09, Key::Tab),
            (0x0D, Key::Enter),
            (0x1B, Key::Escape),
            (0x21, Key::PageUp),
            (0x22, Key::PageDown),
            (0x23, Key::End),
            (0x24, Key::Home),
            (0x25, Key::Left),
            (0x26, Key::Up),
            (0x27, Key::Right),
            (0x28, Key::Down),
            (0x2E, Key::Delete),
            (0x7A, Key::F11),
        ];
        for vk in 0..=0x1FFu16 {
            let named = same.iter().find(|s| s.0 == vk).map(|s| s.1);
            let typed = match vk {
                0xBC => Some(Key::Char(',')),
                0x30..=0x39 | 0x41..=0x5A => Some(Key::Char((vk as u8).to_ascii_lowercase() as char)),
                _ => None,
            };
            assert_eq!(key_of(vk, false), named, "{vk:#x}");
            assert_eq!(key_of(vk, true), named.or(typed), "Ctrl+{vk:#x}");
        }
    }

    /// A menu that no window has: our line is put in once, behind what is there.
    #[test]
    fn the_line_in_the_windows_menu() {
        use windows::Win32::UI::WindowsAndMessaging::{CreatePopupMenu, DestroyMenu, GetMenuItemCount, GetMenuItemID};
        unsafe {
            let menu = CreatePopupMenu().unwrap();
            AppendMenuW(menu, MF_STRING, 0xF060, windows::core::w!("Close")).unwrap();
            for _ in 0..3 {
                add_settings(menu);
                assert_eq!((GetMenuItemCount(Some(menu)), GetMenuItemID(menu, 0), GetMenuItemID(menu, 2)), (3, 0xF060, SETTINGS as u32));
            }
            DestroyMenu(menu).unwrap();
        }
    }

    #[test]
    fn what_a_char_types() {
        for c in ['f', 'F', '0', '+', '\u{b2}', ' ', '\u{20ac}'] {
            assert_eq!(typed(c as u32), Some(Key::Char(c)));
        }
        // Backspace, Tab, Enter, Ctrl+S, Esc, Ctrl+Backspace; half a pair.
        for c in [0x08, 0x09, 0x0D, 0x13, 0x1B, 0x7F, 0xD83D] {
            assert_eq!(typed(c), None, "{c:#x}");
        }
    }

    #[test]
    fn the_numbers_of_a_mouse_message() {
        let lp = |x: i16, y: i16| LPARAM(((y as u16 as u32) << 16 | x as u16 as u32) as isize);
        for at in [(0, 0), (899, 640), (-5, 12), (-32768, 32767)] {
            assert_eq!(xy(lp(at.0, at.1)), (at.0 as i32, at.1 as i32));
        }
        assert_eq!(held(WPARAM(0x01 | 0x04)), Mods { shift: true, ctrl: false });
        assert_eq!(held(WPARAM(0x08 | 0x10)), Mods { shift: false, ctrl: true });
        // (Shift and Ctrl are no buttons.)
        assert_eq!(MK_BUTTONS & (0x04 | 0x08), 0);
    }

    /// The window procedure itself, fed by hand on a null window: which
    /// message does what, and which one is left to Windows.
    #[test]
    fn the_window_procedure_only_translates() {
        let red = [200, 30, 40];
        let dir = pictures("wndproc", &[("1.tif", 2000, 1000, red), ("2.tif", 300, 200, [20, 180, 60])]);
        let v = Viewer::open(Some(dir.join("1.tif")), (900, 641));
        v.until_shown("1.tif");
        let win = v.win;
        let send = |msg: u32, wp: usize, lp: isize| {
            // SAFETY: a number no window has; `lp` no address (but WM_DPICHANGED's below).
            unsafe { wndproc(HWND(win.0 as *mut _), msg, WPARAM(wp), LPARAM(lp)) }.0
        };
        let at = |x: i32, y: i32| ((y as u32 & 0xFFFF) << 16 | (x as u32 & 0xFFFF)) as isize;
        let (x, y) = (450, 325);
        let zoom = || v.app(|a| a.view.zoom);
        let fit = zoom();
        let state = || win.seen(|s| (s.captured, s.cursor));

        assert_eq!(send(WM_ERASEBKGND, 0, 0), 1);
        // WM_APP + 3 (`Msg::Repaint`), then WM_PAINT.
        send(WM_APP + 3, 0, 0);
        assert_eq!(win.seen(|s| s.invalid.clone()), [None]);
        let paints = win.seen(|s| s.paints);
        assert_eq!(send(WM_PAINT, 0, 0), 0);
        assert_eq!(win.seen(|s| (s.paints, s.invalid.len())), (paints + 1, 0));
        // WM_CHAR.
        send(WM_CHAR, '1' as usize, 0);
        assert_eq!(zoom(), 1.0);
        send(WM_CHAR, 'f' as usize, 0);
        assert_eq!(zoom(), fit);
        // A key held: a tool is told so (bit 30 of lParam), the viewer does the
        // same again.
        let (tool, hears) = dummy(|_| ());
        let id = v.app(|a| a.open_tool(tool));
        hears.borrow_mut().heard.clear();
        for lp in [0x004E_0001, 0x404E_0001] {
            send(WM_CHAR, '+' as usize, lp);
        }
        for lp in [0x014B_0001, 0x414B_0001] {
            assert_eq!(send(WM_KEYDOWN, VK_LEFT.0 as usize, lp), 0);
        }
        assert_eq!(hears.borrow().heard, ["Char('+')", "Char('+') again", "Left", "Left again"]);
        assert!((zoom() - fit * 2.25).abs() < 1e-9);
        v.app(|a| a.close_tool(id));
        send(WM_CHAR, 'f' as usize, 0);
        assert_eq!(zoom(), fit);
        // The wheels: the vertical one's sign, the horizontal one's turned.
        // (Not on any screen: the point stays as it is.)
        for (msg, delta, up) in [(WM_MOUSEWHEEL, 120i16, true), (WM_MOUSEWHEEL, -120, false), (WM_MOUSEHWHEEL, -120, true), (WM_MOUSEHWHEEL, 120, false)] {
            let before = zoom();
            send(msg, (delta as u16 as usize) << 16, at(x, y));
            assert_eq!(zoom() > before, up, "{msg:#x} {delta}");
        }
        // Each button: down, moved, up.
        send(WM_LBUTTONDBLCLK, 1, at(x, y));
        assert_eq!(zoom(), 1.0);
        for (down, up, mk) in [(WM_LBUTTONDOWN, WM_LBUTTONUP, 0x01), (WM_RBUTTONDOWN, WM_RBUTTONUP, 0x02), (WM_MBUTTONDOWN, WM_MBUTTONUP, 0x10)] {
            send(down, mk, at(x, y));
            assert_eq!(state(), (true, Cursor::Grab));
            assert_eq!(send(WM_SETCURSOR, 0, HTCLIENT as isize), 1);
            assert_eq!(send(WM_SETCURSOR, 0, HTCAPTION as isize), 0, "over the title it is Windows'");
            let cx = v.app(|a| a.view.cx);
            send(WM_MOUSEMOVE, mk, at(x - 12, y));
            assert_eq!(v.app(|a| a.view.cx), cx + 12.0);
            // Its own capture is no loss; the capture going elsewhere is.
            send(WM_CAPTURECHANGED, 0, win.0);
            assert!(v.app(|a| a.drag.is_some()));
            if mk == 0x10 {
                send(WM_CAPTURECHANGED, 0, 0);
                assert!(v.app(|a| a.drag.is_none()));
            } else {
                send(up, 0, at(x, y));
                assert_eq!(state(), (false, Cursor::Arrow));
            }
        }
        assert_eq!(send(WM_SETCURSOR, 0, HTCLIENT as isize), 0, "Windows' own arrow");
        // The user sets another size of the text: read again when Windows tells of
        // anything of the kind, and when the program comes to the front.
        let toolbar = || v.app(|a| a.layout.toolbar.h);
        let usual = toolbar();
        for (msg, text) in [(WM_SETTINGCHANGE, 1.5), (WM_SYSCOLORCHANGE, 1.0), (WM_THEMECHANGED, 1.25), (WM_ACTIVATEAPP, 1.0)] {
            crate::viewer::os::null::WANTS.set(style::Wants { contrast: None, text });
            assert_eq!(toolbar() == usual, text != 1.0, "not before it is told");
            send(msg, 1, 0);
            assert_eq!(toolbar(), (usual as f64 * text).round() as i32, "{msg:#x}");
        }
        send(WM_PAINT, 0, 0);
        // No reader: what other programs ask of the window is Windows' to answer, and
        // nothing has been made for one.
        assert_eq!(send(WM_GETOBJECT, 0, -5), 0);
        send(ASKED, 0, 0);
        // A move with no button held shows the arrows; with one it doesn't.
        v.app(|a| a.hide_arrows());
        send(WM_MOUSEMOVE, 0x02, at(x, y));
        assert!(!v.app(|a| a.rest_timer));
        send(WM_MOUSEMOVE, 0x04, at(x, y));
        assert!(v.app(|a| a.rest_timer && a.in_canvas_last));
        send(WM_MOUSELEAVE, 0, 0);
        assert!(!v.app(|a| a.in_canvas_last));
        // WM_TIMER, with the timer's number.
        let phase = || v.app(|a| a.chrome.texts.bar.phase);
        let before = phase();
        send(WM_TIMER, super::super::BUSY_TIMER, 0);
        assert_eq!(phase(), before + 1);
        // WM_SIZE; minimised is no size.
        win.seen(|s| s.client = (500, 400));
        let size = || v.app(|a| a.buf.as_ref().map(|b| (b.w, b.h)));
        send(WM_SIZE, SIZE_MINIMIZED as usize, 0);
        assert_eq!(size(), Some((900, 641)));
        send(WM_SIZE, 0, 0);
        assert_eq!(size(), Some((500, 400)));
        // WM_DPICHANGED: the low word (lParam 0: no place suggested).
        send(WM_DPICHANGED, 144 << 16 | 144, 0);
        assert_eq!(v.app(|a| (a.dpi(), a.dpi_changes)), (144, 1));
        let checks = || v.app(|a| a.remote.checks);
        let before = checks();
        send(WM_DISPLAYCHANGE, 0, 0);
        send(WM_ACTIVATEAPP, 1, 0);
        assert_eq!(checks(), before + 2);
        // PgDn by WM_KEYDOWN; the load's end by WM_APP + 2 for another token: nothing.
        send(WM_APP + 2, usize::MAX, 0);
        assert_eq!(send(WM_KEYDOWN, VK_NEXT.0 as usize, 0), 0);
        v.until_shown("2.tif");
        // A test job this process did not ask for is not touched.
        send(WM_APP + 16, 0, 0x1234);
        // Closed: its place kept. (DestroyWindow finds no such window.)
        assert_eq!((send(WM_CLOSE, 0, 0), win.seen(|s| s.places)), (0, 1));
        v.end(dir);
    }
}
