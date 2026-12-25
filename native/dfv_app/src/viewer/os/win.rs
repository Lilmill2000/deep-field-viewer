//! The window on Windows: `Win` holds its HWND, and what the viewer asks of
//! its window is asked here, call for call what the handlers called before
//! (P6-V1). The Windows parts beside it (`startup`, `fullscreen`, `taskbar`,
//! `input`, `chrome`'s tooltips) do their share through it.

use core::ffi::c_void;
use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::sync::OnceLock;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{GlobalFree, COLORREF, HGLOBAL, HMODULE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, ClientToScreen, CreateCompatibleDC, CreateRectRgn, CreateSolidBrush, DeleteDC, DeleteObject,
    EndPaint, ExcludeClipRect, FillRect, GdiFlush, GetDC, GetUpdateRect, InvalidateRect, InvalidateRgn, ReleaseDC,
    RestoreDC, SaveDC, ScreenToClient, SelectObject, UpdateWindow, HBRUSH, HDC, HGDIOBJ, PAINTSTRUCT, SRCCOPY,
};
use windows::Win32::System::LibraryLoader::{LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::ProcessStatus::{K32EnumProcessModules, K32GetModuleBaseNameW};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_BELOW_NORMAL, THREAD_PRIORITY_NORMAL,
};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, IsWindowEnabled, ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetCursorPos, GetForegroundWindow, GetWindowPlacement, GetWindowRect,
    GetWindowTextW, IsZoomed, KillTimer, LoadCursorW, PostMessageW, RegisterClassExW, ScrollDC, SendMessageW,
    SetCursor, SetForegroundWindow, SetTimer, SetWindowPos, SetWindowTextW, ShowWindow, CS_DBLCLKS, CS_HREDRAW,
    CS_VREDRAW, HCURSOR, HTCLIENT, IDC_ARROW, IDC_CROSS, IDC_HAND, IDC_IBEAM, IDC_SIZEALL, IDC_SIZENESW, IDC_SIZENS,
    IDC_SIZENWSE, IDC_SIZEWE, SWP_NOACTIVATE, SWP_NOZORDER, SW_SHOW, WINDOWPLACEMENT, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_APP,
    WM_CAPTURECHANGED, WM_CHAR, WM_CLOSE, WM_DESTROY, WM_DPICHANGED, WM_ERASEBKGND, WM_GETOBJECT, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDBLCLK,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_SETCURSOR, WM_SETFOCUS, WM_TIMER,
    WNDCLASSEXW, WS_CAPTION, WS_OVERLAPPEDWINDOW, WS_POPUP, WS_SYSMENU,
};

use super::{access_win, Cursor, Dirs, Event, Msg, Pointer, Second};
use crate::viewer::lazy::Lib;
use crate::viewer::render::{self, colorref, BackBuffer, Layout, Rect, CANVAS, WINDOW};
use crate::viewer::ui::access::{self, Parts};
use crate::viewer::ui::style::strips;
use crate::viewer::win32::{held, key_of, keys_held, repeats, typed, wheel, xy};
use crate::viewer::{chrome, fullscreen, input, placement, startup, steps, taskbar};

// The clipboard's calls, declared here: the `windows` crate has them behind a
// feature nothing else needs.
#[link(name = "user32", kind = "raw-dylib")]
extern "system" {
    fn OpenClipboard(owner: HWND) -> i32;
    fn GetClipboardData(format: u32) -> *mut c_void;
    fn EmptyClipboard() -> i32;
    fn SetClipboardData(format: u32, block: *mut c_void) -> *mut c_void;
    fn CloseClipboard() -> i32;
}

/// The clipboard's plain text (CF_UNICODETEXT).
const UNICODE_TEXT: u32 = 13;

// ------------------------------------------------------------------ the messages

// `Msg` as Windows carries it. The numbers are what they were before the
// seam: the trace's `show_messages` gives them.
const OPENED: u32 = WM_APP + 1;
/// wParam: the token.
const LOADED: u32 = WM_APP + 2;
const REPAINT: u32 = WM_APP + 3;
const AFTER_FIRST: u32 = WM_APP + 4;
const BANDS: u32 = WM_APP + 5;
const PREVIEW: u32 = WM_APP + 6;
const HIT: u32 = WM_APP + 7;
const FIRST: u32 = WM_APP + 9;
const ACTIVATE: u32 = WM_APP + 10;
const REGION: u32 = WM_APP + 11;
const TOOL: u32 = WM_APP + 12;
/// (No `Msg`: a screen reader wants something done, `access_win::wanted`. Of any window
/// of the viewer's.)
pub const ASKED: u32 = WM_APP + 13;
/// lParam: the job's address.
const TEST: u32 = WM_APP + 16;
/// wParam: its number.
const SYNC: u32 = WM_APP + 17;

fn raw(msg: Msg) -> (u32, WPARAM, LPARAM) {
    let (m, wp, lp) = match msg {
        Msg::Opened => (OPENED, 0, 0),
        Msg::Loaded { token } => (LOADED, token as usize, 0),
        Msg::Repaint => (REPAINT, 0, 0),
        Msg::AfterFirst => (AFTER_FIRST, 0, 0),
        Msg::Bands => (BANDS, 0, 0),
        Msg::Preview => (PREVIEW, 0, 0),
        Msg::Hit => (HIT, 0, 0),
        Msg::First => (FIRST, 0, 0),
        Msg::Activate => (ACTIVATE, 0, 0),
        Msg::Region => (REGION, 0, 0),
        Msg::Tool => (TOOL, 0, 0),
        Msg::Test { job } => (TEST, 0, job as isize),
        Msg::Sync { n } => (SYNC, n as usize, 0),
    };
    (m, WPARAM(wp), LPARAM(lp))
}

/// The `Msg` a message of the window is; None: one of Windows' own.
pub fn msg_of(msg: u32, wp: WPARAM, lp: LPARAM) -> Option<Msg> {
    Some(match msg {
        OPENED => Msg::Opened,
        LOADED => Msg::Loaded { token: wp.0 as u64 },
        REPAINT => Msg::Repaint,
        AFTER_FIRST => Msg::AfterFirst,
        BANDS => Msg::Bands,
        PREVIEW => Msg::Preview,
        HIT => Msg::Hit,
        FIRST => Msg::First,
        ACTIVATE => Msg::Activate,
        REGION => Msg::Region,
        TOOL => Msg::Tool,
        TEST => Msg::Test { job: lp.0 as usize },
        SYNC => Msg::Sync { n: wp.0 as u64 },
        _ => return None,
    })
}

// ------------------------------------------------------------------ the window

/// The viewer's window: a number that any thread may keep and post to; 0
/// while there is none.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Win(pub isize);

thread_local! {
    /// The closed hand, made at the first drag.
    static CLOSED_HAND: Cell<Option<HCURSOR>> = const { Cell::new(None) };
    /// What the window was before it went to full screen.
    static BEFORE_FULL: Cell<Option<fullscreen::Saved>> = const { Cell::new(None) };
}

/// NUL-terminated UTF-16, as Windows takes its texts.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// A rectangle as Windows has it, and back.
pub fn rect(r: Rect) -> RECT {
    RECT { left: r.x, top: r.y, right: r.x + r.w, bottom: r.y + r.h }
}

pub fn rect_of(r: RECT) -> Rect {
    Rect { x: r.left, y: r.top, w: r.right.saturating_sub(r.left), h: r.bottom.saturating_sub(r.top) }
}

impl Win {
    fn hwnd(self) -> HWND {
        HWND(self.0 as *mut _)
    }

    /// Have `msg` handled on the window's thread, after what is waiting
    /// there. False when there is no window, or not any more.
    pub fn post(self, msg: Msg) -> bool {
        let (m, wp, lp) = raw(msg);
        // (Posted to no window at all it would go to the calling thread.)
        // SAFETY: posting to a window handle; a stale one is refused by Windows.
        self.0 != 0 && unsafe { PostMessageW(Some(self.hwnd()), m, wp, lp) }.is_ok()
    }

    /// A screen reader wants something done here (`access_win::wanted`).
    pub fn post_asked(self) {
        // SAFETY: as in `post`.
        let _ = unsafe { PostMessageW(Some(self.hwnd()), ASKED, WPARAM(0), LPARAM(0)) };
    }

    /// Have `msg` handled on the window's thread and wait until it has been.
    pub fn send(self, msg: Msg) {
        let (m, wp, lp) = raw(msg);
        // SAFETY: as in `post`.
        unsafe {
            SendMessageW(self.hwnd(), m, Some(wp), Some(lp));
        }
    }

    /// Draw this part of the client area again; None: all of it.
    pub fn invalidate(self, part: Option<Rect>) {
        if self.0 == 0 {
            // (Asked of no window, Windows has every one drawn anew, other programs' too.)
            return;
        }
        let r = part.map(rect);
        // SAFETY: our own window; a RECT that outlives the call.
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd()), r.as_ref().map(|r| r as *const RECT), false);
        }
    }

    /// Paint what was invalidated before this returns (nothing when nothing
    /// was): with the viewer's state free, as the paint needs it.
    pub fn update(self) {
        // SAFETY: our own window.
        unsafe {
            let _ = UpdateWindow(self.hwnd());
        }
    }

    /// The client area's width and height in pixels.
    pub fn client(self) -> (i32, i32) {
        render::client_size(self.hwnd())
    }

    /// 96 for a screen at 100%.
    pub fn dpi(self) -> u32 {
        // SAFETY: our own window.
        match unsafe { GetDpiForWindow(self.hwnd()) } {
            0 => 96,
            d => d,
        }
    }

    /// Have the viewer's `on_timer(id)` called every `ms` milliseconds.
    pub fn timer(self, id: usize, ms: u32) {
        // SAFETY: our own window.
        unsafe { SetTimer(Some(self.hwnd()), id, ms, None) };
    }

    /// Have it called once, after what is waiting now: sooner than a timer
    /// can (10 ms at the least, and Windows' 15.6 ms clock).
    pub fn timer_now(self, id: usize) {
        // SAFETY: our own window.
        unsafe {
            let _ = PostMessageW(Some(self.hwnd()), WM_TIMER, WPARAM(id), LPARAM(0));
        }
    }

    pub fn stop_timer(self, id: usize) {
        // SAFETY: our own window.
        unsafe {
            let _ = KillTimer(Some(self.hwnd()), id);
        }
    }

    /// The pointer's shape from now on, until it moves and the viewer is
    /// asked again (`app_events::cursor`). False when Windows has no such
    /// cursor: it stays what it was.
    pub fn cursor(self, shape: Cursor) -> bool {
        let system = match shape {
            Cursor::Grab => {
                let hand = CLOSED_HAND.get().or_else(startup::closed_hand);
                CLOSED_HAND.set(hand);
                // SAFETY: a cursor of ours.
                hand.map(|c| unsafe { SetCursor(Some(c)) });
                return hand.is_some();
            }
            Cursor::Arrow => IDC_ARROW,
            Cursor::Hand => IDC_HAND,
            Cursor::Move => IDC_SIZEALL,
            Cursor::SizeNwSe => IDC_SIZENWSE,
            Cursor::SizeNeSw => IDC_SIZENESW,
            Cursor::SizeVertical => IDC_SIZENS,
            Cursor::SizeHorizontal => IDC_SIZEWE,
            Cursor::Cross => IDC_CROSS,
            Cursor::Text => IDC_IBEAM,
        };
        // SAFETY: a system cursor, shared by all.
        unsafe { LoadCursorW(None, system).map(|c| SetCursor(Some(c))) }.is_ok()
    }

    /// Hear of the pointer outside the window too, while a button is held.
    /// (Letting go comes back as `app_events::capture_lost` at once.)
    pub fn capture(self, on: bool) {
        // SAFETY: our own window; the capture let go is ours.
        unsafe {
            if on {
                SetCapture(self.hwnd());
            } else {
                let _ = ReleaseCapture();
            }
        }
    }

    /// Hear of it, once, when the pointer leaves the window
    /// (`app_events::left`). False when that can't be had.
    pub fn hear_leave(self) -> bool {
        let mut tme = TRACKMOUSEEVENT {
            cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE,
            hwndTrack: self.hwnd(),
            dwHoverTime: 0,
        };
        // SAFETY: a filled-in TRACKMOUSEEVENT for our own window.
        unsafe { TrackMouseEvent(&mut tme) }.is_ok()
    }

    /// Where the pointer is now, in client pixels.
    pub fn pointer(self) -> Option<(i32, i32)> {
        let mut pt = POINT::default();
        // SAFETY: a POINT to write into; our own window.
        unsafe {
            GetCursorPos(&mut pt).ok()?;
            let _ = ScreenToClient(self.hwnd(), &mut pt);
        }
        Some((pt.x, pt.y))
    }

    /// The text in the clipboard.
    #[allow(dead_code)] // (until V12)
    pub fn clipboard(self) -> Option<String> {
        // SAFETY: opened for our own window and closed again; the block
        // belongs to the clipboard and is only read while it is open.
        unsafe {
            if OpenClipboard(self.hwnd()) == 0 {
                return None;
            }
            let text = text_in(HGLOBAL(GetClipboardData(UNICODE_TEXT)));
            CloseClipboard();
            text
        }
    }

    /// Put `text` into the clipboard, in the place of what is there: only when
    /// the user has pressed the key for it. False: another program has it open
    /// (it keeps what it had), or there is no memory.
    #[allow(dead_code)] // (until V12)
    pub fn set_clipboard(self, text: &str) -> bool {
        let Some(block) = block_of(text) else { return false };
        // SAFETY: opened for our own window and closed again; the block is the
        // clipboard's once it has taken it, and freed when it hasn't.
        unsafe {
            let mut taken = false;
            if OpenClipboard(self.hwnd()) != 0 {
                taken = EmptyClipboard() != 0 && !SetClipboardData(UNICODE_TEXT, block.0).is_null();
                CloseClipboard();
            }
            if !taken {
                let _ = GlobalFree(Some(block));
            }
            taken
        }
    }

    pub fn title(self, text: &str) {
        let t = wide(text);
        // SAFETY: our own window; a NUL-terminated title.
        unsafe {
            let _ = SetWindowTextW(self.hwnd(), PCWSTR(t.as_ptr()));
        }
    }

    /// The title it has now.
    pub fn title_now(self) -> String {
        let mut buf = [0u16; 1024];
        // SAFETY: our own window and a buffer to write into.
        let n = unsafe { GetWindowTextW(self.hwnd(), &mut buf) }.max(0) as usize;
        String::from_utf16_lossy(&buf[..n.min(buf.len())])
    }

    /// To the front, with the keyboard.
    pub fn front(self) {
        // SAFETY: our own window.
        unsafe {
            let _ = SetForegroundWindow(self.hwnd());
        }
    }

    pub fn is_front(self) -> bool {
        // SAFETY: no arguments.
        unsafe { GetForegroundWindow() == self.hwnd() }
    }

    pub fn maximised(self) -> bool {
        // SAFETY: our own window.
        unsafe { IsZoomed(self.hwnd()) }.as_bool()
    }

    /// Into full screen on the screen the window is on, or back to what it
    /// was. The new size is handled (`app_events::sized`) before this
    /// returns. False, with nothing done, when it can't be.
    pub fn full_screen(self, on: bool) -> bool {
        if on {
            let Some(s) = fullscreen::keep(self.hwnd()) else { return false };
            BEFORE_FULL.set(Some(s));
            fullscreen::enter(self.hwnd(), &s);
        } else if let Some(s) = BEFORE_FULL.take() {
            fullscreen::leave(self.hwnd(), &s);
        }
        true
    }

    /// In full screen: over the whole of the screen the window is on now
    /// (the screens or their scale have changed).
    pub fn cover_screen(self) {
        fullscreen::cover(self.hwnd());
    }

    /// As the window's own close button.
    pub fn close(self) {
        // SAFETY: posting to our own window.
        unsafe {
            let _ = PostMessageW(Some(self.hwnd()), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }

    /// How much of the screen the window is on a window may fill (all but
    /// the taskbar), in pixels.
    #[allow(dead_code)] // (until V10)
    pub fn screen(self) -> (i32, i32) {
        let area = fullscreen::monitor(self.hwnd()).map_or(Rect::default(), |m| rect_of(m.rcWork));
        (area.w, area.h)
    }

    /// A second window, in front of this one and gone with it, in the middle
    /// of its screen: with a client area of `client` pixels, or what the
    /// screen has room for. `inside` draws it and hears its events. The other
    /// methods here do for it what they do for the viewer's own window, but for
    /// what is the viewer's alone (its place, full screen, tooltips, test mode).
    /// Like a question it is made outside any handler, with nothing of the
    /// viewer borrowed: the viewer's window hears at once that it is no longer
    /// in front.
    #[allow(dead_code)] // (until V10)
    pub fn second(self, title: &str, client: (i32, i32), inside: Rc<RefCell<dyn Second>>) -> Option<Win> {
        self.show_second(second_window(self.hwnd(), title, client, WS_OVERLAPPEDWINDOW)?, inside, None)
    }

    /// The same as a dialog: of a fixed size, and this window hears neither
    /// pointer nor keys until it has gone.
    #[allow(dead_code)] // (until V12)
    pub fn dialog(self, title: &str, client: (i32, i32), inside: Rc<RefCell<dyn Second>>) -> Option<Win> {
        let win = second_window(self.hwnd(), title, client, WS_POPUP | WS_CAPTION | WS_SYSMENU)?;
        self.enable(false);
        self.show_second(win, inside, Some(self))
    }

    fn show_second(self, win: Win, inside: Rc<RefCell<dyn Second>>, over: Option<Win>) -> Option<Win> {
        let icon = std::env::current_exe().ok().map(|exe| taskbar::icon_file(&exe).unwrap_or(exe));
        let icons = icon.map_or([0; 2], |i| taskbar::set_icon(win.hwnd(), &i, win.dpi(), [0; 2]));
        SECONDS.with_borrow_mut(|all| all.push(Other { win, inside, buf: None, icons, held: false, over }));
        // SAFETY: the window just made.
        unsafe {
            let _ = ShowWindow(win.hwnd(), SW_SHOW);
        }
        Some(win)
    }

    /// Whether the pointer and the keys are heard here now.
    pub fn enabled(self) -> bool {
        // SAFETY: a window handle, or one that has gone.
        unsafe { IsWindowEnabled(self.hwnd()) }.as_bool()
    }

    /// Whether the pointer and the keys are heard here.
    fn enable(self, on: bool) {
        // SAFETY: our own window (one that has gone fails the call).
        unsafe {
            let _ = EnableWindow(self.hwnd(), on);
        }
    }

    /// The window's place, to come back to at the next start.
    pub fn place(self) -> Option<placement::Saved> {
        let mut wp = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        // SAFETY: our own window; a WINDOWPLACEMENT to fill.
        unsafe { GetWindowPlacement(self.hwnd(), &mut wp) }.ok()?;
        Some(placement::from_placement(&wp, self.dpi()))
    }

    /// Move what the screen shows of `area` by (`dx`, `dy`) with `ScrollDC`
    /// on the window's DC, and invalidate what that could not fill from the
    /// screen (ScrollDC's update region). False, with nothing done, when
    /// part of the window is still to be painted (what is on screen is not
    /// what the back buffer had before the move) or the scroll fails: the
    /// caller then presents the whole area.
    pub fn scroll(self, area: Rect, dx: i32, dy: i32) -> bool {
        let (hwnd, area) = (self.hwnd(), rect(area));
        // SAFETY: our own window; a NULL rectangle asks only whether one exists.
        if unsafe { GetUpdateRect(hwnd, None, false) }.as_bool() {
            return false;
        }
        // SAFETY: our own window's DC, released below; a region we delete.
        unsafe {
            let hdc = GetDC(Some(hwnd));
            if hdc.is_invalid() {
                return false;
            }
            let rgn = CreateRectRgn(0, 0, 0, 0);
            let ok = ScrollDC(hdc, dx, dy, Some(&area), Some(&area), Some(rgn), None).is_ok();
            ReleaseDC(Some(hwnd), hdc);
            if ok {
                let _ = InvalidateRgn(hwnd, Some(rgn), false);
            }
            let _ = DeleteObject(HGDIOBJ(rgn.0));
            ok
        }
    }

    /// The tooltips of the toolbar, the status bar, the arrows and the
    /// full-screen bar (made at the first hover).
    pub fn tips(self, chrome: &chrome::Chrome) -> Option<chrome::Tips> {
        chrome::Tips::create(self.hwnd(), chrome)
    }

    /// Files may be dropped on the window from now on. False when not.
    pub fn accept_files(self) -> bool {
        input::accept_files(self.hwnd())
    }

    /// The taskbar's relaunch properties and ID (PHASE3_DESIGN 6.10), and
    /// the icon file for `set_icons`.
    pub fn identify(self) -> taskbar::Outcome {
        taskbar::identify(self.hwnd())
    }

    /// The window's icons from `icon` at `dpi`, in place of `old`.
    pub fn set_icons(self, icon: &Path, dpi: u32, old: [isize; 2]) -> [isize; 2] {
        taskbar::set_icon(self.hwnd(), icon, dpi, old)
    }

    /// Off the screen though shown, or on it again.
    pub fn cloak(self, on: bool) {
        startup::cloak(self.hwnd(), on);
    }

    /// Wait until the screen is composed the next time (`DwmFlush`).
    pub fn wait_composed(self) {
        let _ = startup::dwm_flush();
    }

    /// What the screen shows now where `part` of the client area is (test mode).
    pub fn on_screen(self, part: Rect) -> Option<BackBuffer> {
        let mut pt = POINT { x: part.x, y: part.y };
        let cap = BackBuffer::new(part.w, part.h)?;
        // SAFETY: the window's handle (a gone window fails the calls); a DIB
        // section of the part's size selected into a memory DC of our own
        // while the screen's DC is copied into it, then everything released.
        unsafe {
            let _ = ClientToScreen(self.hwnd(), &mut pt);
            let screen = GetDC(None);
            let dc = CreateCompatibleDC(Some(screen));
            let old = SelectObject(dc, HGDIOBJ(cap.bitmap().0));
            let _ = BitBlt(dc, 0, 0, part.w, part.h, Some(screen), pt.x, pt.y, SRCCOPY);
            SelectObject(dc, old);
            let _ = DeleteDC(dc);
            ReleaseDC(None, screen);
        }
        Some(cap)
    }

    /// Test pipe: tell the window that its DPI is `dpi` now, with `to` (left,
    /// top, right, bottom) as the rectangle suggested, or the one it has.
    pub fn say_dpi(self, dpi: u32, to: Option<[i32; 4]>) {
        let mut r = RECT::default();
        match to {
            Some([left, top, right, bottom]) => r = RECT { left, top, right, bottom },
            // SAFETY: the viewer's window; a RECT to write.
            None => unsafe {
                let _ = GetWindowRect(self.hwnd(), &mut r);
            },
        }
        // SAFETY: `r` lives until SendMessageW returns (the window's thread
        // handles it before).
        unsafe {
            SendMessageW(
                self.hwnd(),
                WM_DPICHANGED,
                Some(WPARAM((dpi | dpi << 16) as usize)),
                Some(LPARAM(&r as *const RECT as isize)),
            );
        }
    }
}

/// The text of a block of NUL-terminated UTF-16 (CF_UNICODETEXT).
///
/// # Safety
/// `block` is null or a global memory block that stays while this runs.
unsafe fn text_in(block: HGLOBAL) -> Option<String> {
    if block.is_invalid() {
        return None;
    }
    // SAFETY: the caller's block, locked while its bytes are read, never
    // past its size.
    unsafe {
        let p = GlobalLock(block) as *const u16;
        if p.is_null() {
            return None;
        }
        let all = std::slice::from_raw_parts(p, GlobalSize(block) / 2);
        let n = all.iter().position(|&c| c == 0).unwrap_or(all.len());
        let text = String::from_utf16_lossy(&all[..n]);
        let _ = GlobalUnlock(block);
        Some(text)
    }
}

/// `text` as the clipboard wants it: a block of its own, with a NUL at the end.
fn block_of(text: &str) -> Option<HGLOBAL> {
    let units = wide(text);
    // SAFETY: a block of the size written, locked while it is.
    unsafe {
        let block = GlobalAlloc(GMEM_MOVEABLE, units.len() * 2).ok()?;
        let p = GlobalLock(block) as *mut u16;
        if p.is_null() {
            let _ = GlobalFree(Some(block));
            return None;
        }
        std::ptr::copy_nonoverlapping(units.as_ptr(), p, units.len());
        let _ = GlobalUnlock(block);
        Some(block)
    }
}

// ------------------------------------------------------------------ a second window

/// A second window: what is in it, and what it looks like.
struct Other {
    win: Win,
    inside: Rc<RefCell<dyn Second>>,
    buf: Option<BackBuffer>,
    icons: [isize; 2],
    /// The button was pressed in it and is still down.
    held: bool,
    /// The window that hears nothing until this one has gone (`Win::dialog`).
    over: Option<Win>,
}

thread_local! {
    static SECONDS: RefCell<Vec<Other>> = const { RefCell::new(Vec::new()) };
}

/// The second window, hidden still. (Its class is registered with the first one.)
fn second_window(owner: HWND, title: &str, client: (i32, i32), style: WINDOW_STYLE) -> Option<Win> {
    const CLASS: PCWSTR = w!("DeepFieldViewerSecond");
    let title = wide(title);
    let dpi = Win(owner.0 as isize).dpi();
    let area = fullscreen::monitor(owner).map(|m| rect_of(m.rcWork))?;
    // (No more than the screen before the frame is added, and with it.)
    let mut r = RECT { left: 0, top: 0, right: client.0.min(area.w), bottom: client.1.min(area.h) };
    // SAFETY: a class filled in with a static name (a second time it is
    // refused: it is there); a RECT to adjust; a NUL-terminated title.
    let hwnd = unsafe {
        RegisterClassExW(&WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
            lpfnWndProc: Some(second_proc),
            hInstance: startup::instance(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: make_brushes()[0],
            lpszClassName: CLASS,
            ..Default::default()
        });
        let _ = AdjustWindowRectExForDpi(&mut r, style, false, WINDOW_EX_STYLE(0), dpi);
        let (w, h) = ((r.right - r.left).min(area.w), (r.bottom - r.top).min(area.h));
        // In the middle of the window it belongs to, but nothing of it off the screen.
        // (Of the screen when that is minimised, or there is none.)
        let mut under = RECT::default();
        let seen = GetWindowRect(owner, &mut under).is_ok() && Win(owner.0 as isize).client() != (0, 0);
        let under = if seen { rect_of(under) } else { area };
        let x = (under.x + (under.w - w) / 2).min(area.x + area.w - w).max(area.x);
        let y = (under.y + (under.h - h) / 2).min(area.y + area.h - h).max(area.y);
        let owner = (!owner.is_invalid()).then_some(owner);
        let title = PCWSTR(title.as_ptr());
        CreateWindowExW(WINDOW_EX_STYLE(0), CLASS, title, style, x, y, w, h, owner, None, Some(startup::instance()), None)
    }
    .ok()?;
    startup::dwm(hwnd, false);
    Some(Win(hwnd.0 as isize))
}

/// Do `f` with the second window `win`, if it is one.
fn other<R>(win: Win, f: impl FnOnce(&mut Other) -> R) -> Option<R> {
    SECONDS.with_borrow_mut(|all| all.iter_mut().find(|o| o.win == win).map(f))
}

/// What a second window shows, for a screen reader. None: it is busy.
fn parts_of(win: Win) -> Option<Parts> {
    let inside = other(win, |o| o.inside.clone())?;
    let mut parts = Parts { of: 1, ..Parts::default() };
    inside.try_borrow().ok()?.parts(&mut parts);
    Some(parts)
}

/// A second window has perhaps something new for a reader.
fn tell(win: Win) {
    access_win::tell(win.0, || parts_of(win));
}

/// The user has set other colours or another size of the text.
pub fn restyle_seconds() {
    let all = SECONDS.with_borrow(|all| all.iter().map(|o| o.win).collect::<Vec<_>>());
    all.into_iter().for_each(|win| win.invalidate(None));
}

unsafe extern "system" fn second_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let win = Win(hwnd.0 as isize);
    // SAFETY: the message as it came.
    let left_to_windows = || unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    let Some(inside) = other(win, |o| o.inside.clone()) else { return left_to_windows() };
    // (A call that is under way hears of nothing else: its paint is Windows'.)
    let hear = |event: Event| {
        if let Ok(mut s) = inside.try_borrow_mut() {
            s.hear(event);
        }
        LRESULT(0)
    };
    let down = || other(win, |o| o.held) == Some(true);
    let pointer = |what: Pointer| {
        let (x, y) = xy(lp);
        hear(Event::Pointer { what, x, y, mods: held(wp) })
    };
    match msg {
        WM_ERASEBKGND => LRESULT(1), // WM_PAINT covers every pixel
        WM_PAINT => {
            let Ok(mut s) = inside.try_borrow_mut() else { return left_to_windows() };
            let (w, h) = win.client();
            let kept = other(win, |o| o.buf.take()).flatten().filter(|b| (b.w, b.h) == (w, h));
            let paint = Paint::begin(win);
            let part = if kept.is_some() { rect_of(paint.ps.rcPaint) } else { Rect { x: 0, y: 0, w, h } };
            if let Some(mut buf) = kept.or_else(|| BackBuffer::new(w, h)) {
                s.draw(&mut buf, part);
                paint.show(&buf, &[]);
                other(win, |o| o.buf = Some(buf));
            }
            paint.end();
            drop(s);
            tell(win);
            LRESULT(0)
        }
        WM_GETOBJECT => {
            access_win::get_object(win.0, wp.0, lp.0, win.is_front(), || parts_of(win)).map_or_else(left_to_windows, LRESULT)
        }
        ASKED => {
            for (key, what) in access_win::wanted(win.0).into_iter().filter(|_| win.enabled()) {
                if let Some((id, what)) = access::of_node(key, what) {
                    hear(Event::Asked { id, what });
                }
            }
            tell(win);
            LRESULT(0)
        }
        WM_SETFOCUS | WM_KILLFOCUS => {
            access_win::front(win.0, msg == WM_SETFOCUS);
            left_to_windows()
        }
        WM_DPICHANGED => {
            // SAFETY: lParam of WM_DPICHANGED is the suggested RECT; our own window.
            unsafe {
                let r = *(lp.0 as *const RECT);
                let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
            }
            win.invalidate(None);
            LRESULT(0)
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            other(win, |o| o.held = true);
            win.capture(true);
            pointer(if msg == WM_LBUTTONDOWN { Pointer::Press } else { Pointer::DoubleClick })
        }
        WM_LBUTTONUP => {
            other(win, |o| o.held = false);
            win.capture(false);
            pointer(Pointer::Release);
            // (Let go outside the window, it has left now.)
            win.hear_leave();
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if !down() {
                win.hear_leave();
            }
            pointer(Pointer::Move)
        }
        WM_CAPTURECHANGED if lp.0 != win.0 && down() => {
            other(win, |o| o.held = false);
            hear(Event::Left)
        }
        WM_MOUSELEAVE if !down() => hear(Event::Left),
        WM_SETCURSOR if (lp.0 & 0xFFFF) as u32 == HTCLIENT => {
            LRESULT(inside.try_borrow().is_ok_and(|s| win.cursor(s.cursor())) as isize)
        }
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
            let (x, y, delta) = wheel(hwnd, msg, wp, lp);
            hear(Event::Wheel { x, y, delta, mods: held(wp) })
        }
        WM_KEYDOWN => {
            let mods = keys_held();
            key_of(wp.0 as u16, mods.ctrl).map_or(LRESULT(0), |key| hear(Event::Key { key, mods, repeat: repeats(lp) }))
        }
        WM_CHAR => typed(wp.0 as u32)
            .map_or(LRESULT(0), |key| hear(Event::Key { key, mods: Default::default(), repeat: repeats(lp) })),
        WM_TIMER => hear(Event::Timer(wp.0)),
        TOOL => hear(Event::Tool),
        WM_CLOSE => {
            // (Before it goes, or Windows gives the keyboard to another program.)
            if let Some(over) = other(win, |o| o.over.take()).flatten() {
                over.enable(true);
            }
            left_to_windows()
        }
        WM_DESTROY => {
            access_win::gone(win.0);
            let gone = SECONDS.with_borrow_mut(|all| all.iter().position(|o| o.win == win).map(|i| all.remove(i)));
            // (The window still has the icons until this message is over.)
            hear(Event::Closed);
            let r = left_to_windows();
            gone.map(|o| taskbar::destroy_icons(o.icons));
            r
        }
        _ => left_to_windows(),
    }
}

// ------------------------------------------------------------------ painting

/// The strips' and the canvas's brush, for `Paint::blank`, as the user had set the colours
/// at the start.
static BRUSHES: OnceLock<[isize; 2]> = OnceLock::new();

/// Make them (at the start, before the window: PHASE3_DESIGN 3.1).
pub fn make_brushes() -> [HBRUSH; 2] {
    BRUSHES
        // SAFETY: plain GDI calls.
        .get_or_init(|| [strips(WINDOW), CANVAS].map(|c| unsafe { CreateSolidBrush(COLORREF(colorref(c))) }.0 as isize))
        .map(|b| HBRUSH(b as *mut _))
}

/// One painting of the window, from `BeginPaint` to `end`.
pub struct Paint {
    win: Win,
    hdc: HDC,
    ps: PAINTSTRUCT,
}

impl Paint {
    pub fn begin(win: Win) -> Paint {
        let mut ps = PAINTSTRUCT::default();
        // SAFETY: our own window, in WM_PAINT.
        let hdc = unsafe { BeginPaint(win.hwnd(), &mut ps) };
        Paint { win, hdc, ps }
    }

    /// The back buffer, with `over` (client rectangles and their pixels) on
    /// top of it.
    pub fn show(&self, buf: &BackBuffer, over: &[(Rect, Vec<u8>)]) {
        let (hdc, r) = (self.hdc, self.ps.rcPaint);
        if over.is_empty() {
            buf.present(hdc, r.left, r.top, r.right, r.bottom);
            return;
        }
        // The canvas around the arrows, then each arrow over a
        // copy of what is beneath it: no pixel is handed over twice.
        // SAFETY: the paint DC.
        unsafe {
            let saved = SaveDC(hdc);
            for (a, _) in over {
                ExcludeClipRect(hdc, a.x, a.y, a.x + a.w, a.y + a.h);
            }
            buf.present(hdc, r.left, r.top, r.right, r.bottom);
            let _ = RestoreDC(hdc, saved);
        }
        for (a, px) in over {
            render::present_pixels(hdc, *a, px);
        }
    }

    /// Before the first frame: the strips and the canvas, no text.
    pub fn blank(&self, l: &Layout) {
        let [window, canvas] = make_brushes();
        // SAFETY: the paint DC and our brushes.
        unsafe {
            FillRect(self.hdc, &rect(l.toolbar), window);
            FillRect(self.hdc, &rect(l.canvas), canvas);
            FillRect(self.hdc, &rect(l.status), window);
        }
    }

    /// Every pixel is handed over when this returns.
    pub fn flush(&self) {
        // SAFETY: no arguments.
        unsafe {
            let _ = GdiFlush();
        }
    }

    pub fn end(self) {
        // SAFETY: the BeginPaint above.
        unsafe {
            let _ = EndPaint(self.win.hwnd(), &self.ps);
        }
    }
}

// ------------------------------------------------------------------ the process

/// `%LOCALAPPDATA%\DeepFieldViewer`, its preview cache and the temp folder.
#[allow(dead_code)] // (until V10)
pub fn dirs() -> Option<Dirs> {
    let settings = placement::data_dir()?;
    Some(Dirs { cache: settings.join("previews"), settings, temp: std::env::temp_dir() })
}

/// Whether the file's drive can go away while it is in use: anything but a
/// drive built in (or taken for one, as most USB disks are). Reading a mapped
/// file then ends the program.
#[cfg_attr(test, allow(dead_code))]
pub fn may_go_away(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    static KERNEL32: Lib = Lib::new("kernel32.dll");
    const FIXED: u32 = 3;
    const RAM_DISK: u32 = 6;
    let Some(Component::Prefix(p)) = path.components().next() else { return true };
    let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = p.kind() else { return true };
    // (No import for this one question: `lazy`.)
    let Some(f) = KERNEL32.proc(b"GetDriveTypeW\0") else { return true };
    let root = [letter as u16, b':' as u16, b'\\' as u16, 0];
    // SAFETY: the function's own type; a text that ends with 0.
    let kind = unsafe { std::mem::transmute::<*const c_void, unsafe extern "system" fn(*const u16) -> u32>(f)(root.as_ptr()) };
    !matches!(kind, FIXED | RAM_DISK)
}

/// This thread gives way to every other from now on.
pub fn give_way() {
    // SAFETY: this thread's own pseudo-handle.
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
}

/// This thread goes before the others from now on, or no longer.
pub fn come_first(on: bool) {
    let priority = if on { THREAD_PRIORITY_ABOVE_NORMAL } else { THREAD_PRIORITY_NORMAL };
    // SAFETY: this thread's own pseudo-handle.
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), priority);
    }
}

/// Whether this thread goes before the others.
#[cfg(test)]
pub fn comes_first() -> bool {
    use windows::Win32::System::Threading::GetThreadPriority;
    // SAFETY: this thread's own pseudo-handle.
    unsafe { GetThreadPriority(GetCurrentThread()) == THREAD_PRIORITY_ABOVE_NORMAL.0 }
}

/// The DLLs Windows loads into the process during the first show
/// (`modules_at_first_frame` less `modules_before_show`, P4-1's runs).
const SHOW_DLLS: [&str; 10] = [
    "advapi32.dll",
    "sechost.dll",
    "kernel.appcore.dll",
    "cryptbase.dll",
    "oleaut32.dll",
    "wintypes.dll",
    "coremessaging.dll",
    "coreuicomponents.dll",
    "textinputframework.dll",
    "oleacc.dll",
];

/// Show variant (c) (P4-5): load `SHOW_DLLS` from System32 on a thread of its
/// own (never freed), so the show finds them mapped.
pub fn preload() {
    let spawned = std::thread::Builder::new().name("dfv-preload".into()).spawn(|| {
        for name in SHOW_DLLS {
            let name = wide(name);
            // SAFETY: a NUL-terminated name; the module stays loaded for the
            // life of the process.
            let _ = unsafe { LoadLibraryExW(PCWSTR(name.as_ptr()), None, LOAD_LIBRARY_SEARCH_SYSTEM32) };
        }
    });
    if spawned.is_ok() {
        steps::spawned();
    }
}

/// The base names of every module loaded in this process now, lower case.
pub fn loaded_modules() -> Vec<String> {
    let mut mods = vec![HMODULE::default(); 1024];
    let mut needed = 0u32;
    // SAFETY: a buffer of HMODULEs of the size given; the pseudo-handle.
    let ok = unsafe {
        K32EnumProcessModules(GetCurrentProcess(), mods.as_mut_ptr(), (mods.len() * std::mem::size_of::<HMODULE>()) as u32, &mut needed)
    };
    if !ok.as_bool() {
        return Vec::new();
    }
    let n = (needed as usize / std::mem::size_of::<HMODULE>()).min(mods.len());
    let mut names: Vec<String> = mods[..n]
        .iter()
        .filter_map(|&m| {
            let mut buf = [0u16; 260];
            // SAFETY: a module of this process and a buffer to write into.
            let len = unsafe { K32GetModuleBaseNameW(GetCurrentProcess(), Some(m), &mut buf) } as usize;
            (len > 0).then(|| String::from_utf16_lossy(&buf[..len]).to_lowercase())
        })
        .collect();
    names.sort();
    names
}

#[cfg(test)]
mod tests {
    use super::super::Mods;
    use super::*;

    /// Every `Msg` with the number and the parameters it had as `WM_APP_*`
    /// before the seam (mod.rs and testctl.rs at 28aaf0b), there and back.
    #[test]
    fn the_messages_keep_their_numbers_and_parameters() {
        let big = 0x1234_5678_9ABC_DEF0u64;
        let all = [
            (Msg::Opened, 1, 0, 0),
            (Msg::Loaded { token: big }, 2, big as usize, 0),
            (Msg::Repaint, 3, 0, 0),
            (Msg::AfterFirst, 4, 0, 0),
            (Msg::Bands, 5, 0, 0),
            (Msg::Preview, 6, 0, 0),
            (Msg::Hit, 7, 0, 0),
            (Msg::First, 9, 0, 0),
            (Msg::Activate, 10, 0, 0),
            (Msg::Region, 11, 0, 0),
            (Msg::Tool, 12, 0, 0),
            (Msg::Test { job: 0x7FF6_0000_1230 }, 16, 0, 0x7FF6_0000_1230),
            (Msg::Sync { n: big }, 17, big as usize, 0),
        ];
        for (msg, n, wp, lp) in all {
            assert_eq!(raw(msg), (WM_APP + n, WPARAM(wp), LPARAM(lp)), "{msg:?}");
            assert_eq!(msg_of(WM_APP + n, WPARAM(wp), LPARAM(lp)), Some(msg));
        }
        // Everything else is Windows' own.
        let ours: Vec<u32> = all.iter().map(|a| WM_APP + a.1).collect();
        for m in (0..0x10000).filter(|m| !ours.contains(m)) {
            assert_eq!(msg_of(m, WPARAM(1), LPARAM(1)), None, "{m:#x}");
        }
    }

    /// (The drive these tests are built on is one built in.)
    #[test]
    fn which_drives_may_go_away() {
        let here = std::env::current_exe().unwrap();
        assert!(!may_go_away(&here) && !may_go_away(Path::new(r"\\?\C:\a.gif")));
        for far in [r"\\server\share\a.gif", r"\\?\UNC\server\share\a.gif", r"\\.\COM1", "a.gif"] {
            assert!(may_go_away(Path::new(far)), "{far}");
        }
    }

    #[test]
    fn a_rectangle_as_windows_has_it() {
        let r = rect(Rect { x: -3, y: 31, w: 900, h: 640 });
        assert_eq!(r, RECT { left: -3, top: 31, right: 897, bottom: 671 });
        assert_eq!(rect_of(r), Rect { x: -3, y: 31, w: 900, h: 640 });
    }

    /// A second window's procedure, on one that is made and never shown.
    #[test]
    fn what_a_second_window_hears() {
        use super::super::null_tests::Page;
        use super::super::Key;
        let page = Rc::new(RefCell::new(Page::default()));
        let win = second_window(HWND::default(), "Preview \u{2033}", (320, 200), WS_OVERLAPPEDWINDOW).expect("a window");
        SECONDS.with_borrow_mut(|all| all.push(Other { win, inside: page.clone(), buf: None, icons: [0; 2], held: false, over: None }));
        // SAFETY: our own window; `lp` is an address only for WM_DPICHANGED.
        let send = |msg: u32, wp: usize, lp: isize| unsafe { SendMessageW(win.hwnd(), msg, Some(WPARAM(wp)), Some(LPARAM(lp))) }.0;
        let at = |x: i32, y: i32| ((y as u32 & 0xFFFF) << 16 | (x as u32 & 0xFFFF)) as isize;
        let heard = || std::mem::take(&mut page.borrow_mut().heard);
        let pointer = |what, x, y| Event::Pointer { what, x, y, mods: Default::default() };
        let whole = Rect { x: 0, y: 0, w: 320, h: 200 };
        assert_eq!((win.client(), win.title_now()), ((320, 200), "Preview \u{2033}".into()));
        let (w, h) = win.screen();
        assert!(w >= 640 && h >= 400, "{w} x {h}");

        // The first paint is of all of it; what was drawn is kept for the next.
        assert_eq!(send(WM_ERASEBKGND, 0, 0), 1);
        send(WM_PAINT, 0, 0);
        assert_eq!(std::mem::take(&mut page.borrow_mut().drawn), [whole]);
        send(WM_PAINT, 0, 0);
        assert_ne!(std::mem::take(&mut page.borrow_mut().drawn), [whole]);
        let mut to = RECT { left: 10, top: 20, right: 400, bottom: 330 };
        send(WM_DPICHANGED, 120 << 16 | 120, &mut to as *mut RECT as isize);
        send(WM_PAINT, 0, 0);
        let (w, h) = win.client();
        assert!((w, h) != (320, 200) && w > 300 && h > 200, "{w} x {h}");
        assert_eq!(std::mem::take(&mut page.borrow_mut().drawn), [Rect { x: 0, y: 0, w, h }], "all of it in a new size");
        assert!(heard().is_empty());

        // The button, with the pointer going outside while it is held.
        send(WM_MOUSEMOVE, 0, at(5, 6));
        send(WM_LBUTTONDOWN, 1, at(5, 6));
        send(WM_MOUSELEAVE, 0, 0);
        send(WM_MOUSEMOVE, 1, at(-7, 6));
        send(WM_LBUTTONUP, 0, at(-7, 6));
        send(WM_MOUSELEAVE, 0, 0);
        let all = [pointer(Pointer::Move, 5, 6), pointer(Pointer::Press, 5, 6), pointer(Pointer::Move, -7, 6), pointer(Pointer::Release, -7, 6), Event::Left];
        assert_eq!(heard(), all);
        // Held, and the capture goes elsewhere.
        send(WM_LBUTTONDBLCLK, 1, at(5, 6));
        send(WM_CAPTURECHANGED, 0, win.0);
        win.capture(false);
        assert_eq!(heard(), [pointer(Pointer::DoubleClick, 5, 6), Event::Left]);
        page.borrow_mut().cursor = Cursor::Hand;
        assert_eq!(send(WM_SETCURSOR, 0, HTCLIENT as isize), 1);

        let mut p = POINT { x: 30, y: 40 };
        // SAFETY: our own window and a POINT.
        let _ = unsafe { ClientToScreen(win.hwnd(), &mut p) };
        send(WM_MOUSEWHEEL, 240 << 16 | 0x04, at(p.x, p.y));
        send(WM_KEYDOWN, 0x21, 0);
        send(WM_KEYDOWN, 0x41, 0);
        send(WM_CHAR, 'a' as usize, 0);
        send(WM_CHAR, ' ' as usize, 1 << 30 | 1);
        send(WM_KEYDOWN, 0x0D, 1 << 30 | 1);
        send(WM_TIMER, 9, 0);
        send(TOOL, 0, 0);
        let mods = Mods { shift: true, ctrl: false };
        let all = [
            Event::Wheel { x: 30, y: 40, delta: 240, mods },
            Event::Key { key: Key::PageUp, mods: Default::default(), repeat: false },
            Event::Key { key: Key::Char('a'), mods: Default::default(), repeat: false },
            Event::Key { key: Key::Char(' '), mods: Default::default(), repeat: true },
            Event::Key { key: Key::Enter, mods: Default::default(), repeat: true },
            Event::Timer(9),
            Event::Tool,
        ];
        assert_eq!(heard(), all);

        // While it is being told of one thing it hears of no other.
        let busy = page.borrow_mut();
        send(WM_TIMER, 9, 0);
        send(WM_PAINT, 0, 0);
        drop(busy);
        assert!(page.borrow().drawn.is_empty() && heard().is_empty());

        // Its close button; what stands in front of it goes with it, as it
        // goes itself with the viewer's window.
        let inner = Rc::new(RefCell::new(Page::default()));
        let in_front = second_window(win.hwnd(), "In front", (90_000, 90_000), WS_OVERLAPPEDWINDOW).expect("a window");
        let ((w, h), room) = (in_front.client(), win.screen());
        assert!(w <= room.0 && h < room.1, "{w} x {h} on {room:?}");
        SECONDS.with_borrow_mut(|all| all.push(Other { win: in_front, inside: inner.clone(), buf: None, icons: [0; 2], held: false, over: None }));
        send(WM_CLOSE, 0, 0);
        assert_eq!((heard(), std::mem::take(&mut inner.borrow_mut().heard)), (vec![Event::Closed], vec![Event::Closed]));
        assert!(SECONDS.with_borrow(|all| all.is_empty()) && Rc::strong_count(&page) == 1);
        assert!(!win.post(Msg::Tool), "the window has gone");
    }

    // (Declared here: the crate has them behind a feature nothing else needs.)
    #[link(name = "user32", kind = "raw-dylib")]
    extern "system" {
        fn CreateDesktopW(name: PCWSTR, device: *const c_void, mode: *const c_void, flags: u32, access: u32, security: *const c_void) -> *mut c_void;
        fn SetThreadDesktop(desktop: *mut c_void) -> i32;
        fn CloseDesktop(desktop: *mut c_void) -> i32;
        fn GetGuiResources(process: *mut c_void, what: u32) -> u32;
    }
    #[link(name = "imm32", kind = "raw-dylib")]
    extern "system" {
        fn ImmDisableIME(thread: u32) -> i32;
    }

    /// Do `f` on a desktop of its own, which no screen ever shows: windows can
    /// be shown there, painted and put in front, and the user sees none of it.
    fn unseen(name: &str, f: impl FnOnce() + Send + 'static) {
        const GENERIC_ALL: u32 = 0x1000_0000;
        let name = wide(&format!("dfv-{name}-{}", std::process::id()));
        // SAFETY: a NUL-terminated name. The desktop is the new thread's before
        // it has any window, and closed once that is over.
        unsafe {
            let desktop = CreateDesktopW(PCWSTR(name.as_ptr()), std::ptr::null(), std::ptr::null(), 0, GENERIC_ALL, std::ptr::null()) as isize;
            assert!(desktop != 0, "no desktop");
            let done = std::thread::spawn(move || {
                // (Or no window is made: it would be on the user's desktop.)
                assert!(SetThreadDesktop(desktop as *mut c_void) != 0, "not on it");
                // (Windows' text input has a thread of its own for a desktop. It
                // was seen spinning there for good on a busy PC, with
                // DestroyWindow waiting for it.)
                ImmDisableIME(0);
                f();
            })
            .join();
            CloseDesktop(desktop as *mut c_void);
            if let Err(e) = done {
                std::panic::resume_unwind(e);
            }
        }
    }

    fn destroy(win: Win) {
        // SAFETY: a window of this thread.
        unsafe { windows::Win32::UI::WindowsAndMessaging::DestroyWindow(win.hwnd()) }.unwrap();
    }

    /// A second window as `Win::second` gives it, shown: what it paints when.
    /// (One only: from the third window on Windows takes 2 s to show any there.)
    #[test]
    fn a_second_window_that_is_shown() {
        use super::super::null_tests::Page;
        unseen("second", || {
            let page = Rc::new(RefCell::new(Page::default()));
            let drawn = || std::mem::take(&mut page.borrow_mut().drawn);
            let win = Win::default().second("Preview", (320, 200), page.clone()).expect("a window");
            let whole = Rect { x: 0, y: 0, w: 320, h: 200 };
            win.update();
            assert_eq!((win.client(), drawn()), ((320, 200), vec![whole]));
            win.update();
            assert_eq!(drawn(), [], "nothing to paint");
            let part = Rect { x: 10, y: 20, w: 30, h: 40 };
            win.invalidate(Some(part));
            win.update();
            assert_eq!(drawn(), [part]);
            // Another scaling with a rectangle of the same size: all of it anew.
            let mut r = RECT::default();
            // SAFETY: our own window and a RECT, which outlives the message.
            unsafe {
                GetWindowRect(win.hwnd(), &mut r).unwrap();
                SendMessageW(win.hwnd(), WM_DPICHANGED, Some(WPARAM(120 << 16 | 120)), Some(LPARAM(&r as *const RECT as isize)));
            }
            win.update();
            assert_eq!((win.client(), drawn()), ((320, 200), vec![whole]));
            destroy(win);
            assert_eq!((page.borrow().heard.last(), Rc::strong_count(&page)), (Some(&Event::Closed), 1));
        });
    }

    /// A dialog over a window, which hears nothing meanwhile.
    #[test]
    fn a_dialog_that_is_shown() {
        use super::super::null_tests::Page;
        use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
        use windows::Win32::UI::WindowsAndMessaging::{GetWindowLongPtrW, GWL_STYLE, SWP_NOSIZE, WS_THICKFRAME};
        unseen("dialog", || {
            let under = second_window(HWND::default(), "Under", (640, 400), WS_OVERLAPPEDWINDOW).expect("a window");
            // SAFETY: our own window.
            let hears = || unsafe { IsWindowEnabled(under.hwnd()) }.as_bool();
            let page = Rc::new(RefCell::new(Page::default()));
            let win = under.dialog("Save as JPEG", (380, 170), page.clone()).expect("a window");
            // SAFETY: our own window.
            let style = unsafe { GetWindowLongPtrW(win.hwnd(), GWL_STYLE) } as u32;
            assert!(style & WS_THICKFRAME.0 == 0 && style & WS_CAPTION.0 == WS_CAPTION.0, "{style:#x}");
            assert_eq!((win.client(), hears()), ((380, 170), false));
            // In the middle of that window, wherever it is; all of it on the screen.
            let place = |win: Win| {
                let mut r = RECT::default();
                // SAFETY: our own window; a RECT to fill.
                unsafe { GetWindowRect(win.hwnd(), &mut r) }.unwrap();
                rect_of(r)
            };
            for (at, off) in [((40, 60), false), ((-500, -300), true), ((30_000, 90), true)] {
                // SAFETY: our own window.
                unsafe { SetWindowPos(under.hwnd(), None, at.0, at.1, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE) }.unwrap();
                let over = second_window(under.hwnd(), "Save as JPEG", (380, 170), WS_POPUP | WS_CAPTION).expect("a window");
                let (a, b, (w, h)) = (place(under), place(over), under.screen());
                let middle = (a.x + (a.w - b.w) / 2, a.y + (a.h - b.h) / 2);
                assert_eq!((b.x, b.y) == middle, !off, "{a:?} {b:?}");
                assert!(b.x >= 0 && b.y >= 0 && b.x + b.w <= w && b.y + b.h <= h + 200, "{b:?}");
                destroy(over);
            }
            // SAFETY: our own window; its close button's message.
            unsafe { SendMessageW(win.hwnd(), WM_CLOSE, None, None) };
            assert_eq!((page.borrow().heard.last(), Rc::strong_count(&page), hears()), (Some(&Event::Closed), 1, true));
            destroy(under);
        });
    }

    /// Hidden ones, as `second_window` makes them: sizes nobody means, and
    /// nothing of a window stays behind.
    #[test]
    fn second_windows_come_and_go() {
        use super::super::null_tests::Page;
        for size in [(0, 0), (-5, 10), (100_000, 5), (i32::MAX, i32::MAX), (i32::MIN, i32::MIN)] {
            let win = second_window(HWND::default(), "Preview", size, WS_OVERLAPPEDWINDOW).expect("a window");
            let ((w, h), room) = (win.client(), win.screen());
            assert!(w <= room.0 && h < room.1, "{size:?}: {w} x {h} on {room:?}");
            assert!(size.0 != i32::MAX || w > room.0 / 2 && h > room.1 / 2, "{size:?}: {w} x {h} on {room:?}");
            destroy(win);
        }
        // Its icons, its buffer and itself. (Other tests have handles
        // meanwhile, but not a hundred more than before.)
        let icon = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../icon.ico");
        // (And the one that is in the program itself, as the shipped one has it: `resource.rs`.)
        let program = std::env::current_exe().unwrap();
        // SAFETY: this process's pseudo-handle; GDI's handles, then USER's.
        let handles = || unsafe { [0, 1].map(|what| GetGuiResources(-1isize as *mut c_void, what)) };
        let before = handles();
        for i in 0..100 {
            let win = second_window(HWND::default(), "Preview", (320, 200), WS_OVERLAPPEDWINDOW).expect("a window");
            let icons = taskbar::set_icon(win.hwnd(), if i % 2 == 0 { &icon } else { &program }, 96, [0; 2]);
            assert!(!icons.contains(&0), "no icon");
            let page = Rc::new(RefCell::new(Page::default()));
            SECONDS.with_borrow_mut(|all| all.push(Other { win, inside: page.clone(), buf: None, icons, held: false, over: None }));
            // SAFETY: our own window; WM_PAINT has no parameters.
            unsafe { SendMessageW(win.hwnd(), WM_PAINT, None, None) };
            assert_eq!(page.borrow().drawn.len(), 1);
            destroy(win);
        }
        let after = handles();
        assert!(after.iter().zip(before).all(|(a, b)| *a < b + 100), "GDI, USER: {before:?}, then {after:?}");
    }

    /// Full screen covers the taskbar's place too, and what the window was
    /// comes back.
    #[test]
    fn into_full_screen_and_back() {
        use windows::Win32::UI::WindowsAndMessaging::{GetWindowLongPtrW, GWL_STYLE, WS_CAPTION, WS_POPUP};
        unseen("full", || {
            let page = Rc::new(RefCell::new(super::super::null_tests::Page::default()));
            let win = Win::default().second("Full", (320, 200), page).expect("a window");
            let now = || {
                let mut r = RECT::default();
                // SAFETY: our own window; a RECT to fill.
                unsafe {
                    GetWindowRect(win.hwnd(), &mut r).unwrap();
                    (rect_of(r), GetWindowLongPtrW(win.hwnd(), GWL_STYLE) as u32)
                }
            };
            let before = now();
            assert!(before.1 & WS_CAPTION.0 == WS_CAPTION.0);
            assert!(win.full_screen(true));
            let screen = fullscreen::monitor(win.hwnd()).unwrap();
            let (r, style) = now();
            assert_eq!((r, win.client()), (rect_of(screen.rcMonitor), (r.w, r.h)));
            assert!(style & WS_CAPTION.0 == 0 && style & WS_POPUP.0 != 0, "{style:#x}");
            assert!(win.full_screen(false));
            assert_eq!(now(), before);
            destroy(win);
        });
    }

    /// What reaches the window of a buffer: the part asked for, where it is.
    #[test]
    fn a_part_presented() {
        let (w, h) = (37, 23);
        let mut from = BackBuffer::new(w, h).unwrap();
        from.pixels().iter_mut().enumerate().for_each(|(i, p)| *p = (i * 7 % 250) as u8 + 1);
        for (x0, y0, x1, y1) in [(0, 0, w, h), (5, 3, 20, 11), (-4, -4, 60, 60), (36, 22, 37, 23), (9, 9, 9, 12)] {
            let mut to = BackBuffer::new(w, h).unwrap();
            // SAFETY: a memory DC of our own, `to`'s bitmap in it meanwhile.
            unsafe {
                let dc = CreateCompatibleDC(None);
                let old = SelectObject(dc, HGDIOBJ(to.bitmap().0));
                from.present(dc, x0, y0, x1, y1);
                let _ = GdiFlush();
                SelectObject(dc, old);
                let _ = DeleteDC(dc);
            }
            let there = |i: usize| (x0..x1).contains(&(i as i32 % w)) && (y0..y1).contains(&(i as i32 / w));
            for (i, (a, b)) in from.pixels().chunks_exact(4).zip(to.pixels().chunks_exact(4)).enumerate() {
                assert_eq!(b[..3], if there(i) { [a[0], a[1], a[2]] } else { [0; 3] }, "{i} of {:?}", (x0, y0, x1, y1));
            }
        }
    }

    #[test]
    fn no_window_takes_no_message() {
        assert!(!Win::default().post(Msg::Opened));
    }

    /// A block as the clipboard gives it (never the user's own clipboard).
    #[test]
    fn the_text_of_a_block() {
        let block = |units: &[u16]| {
            // SAFETY: a block of the size written, locked while it is.
            unsafe {
                let b = GlobalAlloc(GMEM_MOVEABLE, units.len() * 2).unwrap();
                std::ptr::copy_nonoverlapping(units.as_ptr(), GlobalLock(b) as *mut u16, units.len());
                let _ = GlobalUnlock(b);
                b
            }
        };
        // SAFETY: blocks of our own (left to the process: a few bytes).
        unsafe {
            assert_eq!(text_in(block(&wide("12.5 \u{2033}"))).as_deref(), Some("12.5 \u{2033}"));
            assert_eq!(text_in(block(&[b'3' as u16, 0, b'x' as u16, b'y' as u16])).as_deref(), Some("3"));
            // Without its NUL: no further than the block.
            assert!(text_in(block(&[b'7' as u16; 8])).unwrap().starts_with("77777777"));
            assert_eq!(text_in(HGLOBAL::default()), None);
            // And as it is given one.
            for text in ["", "12.5 \u{2033}", "\u{1f600} a\r\nb"] {
                assert_eq!(text_in(block_of(text).unwrap()).as_deref(), Some(text));
            }
        }
    }
}
