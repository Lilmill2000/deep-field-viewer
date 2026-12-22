//! The window on Windows: `Win` holds its HWND, and what the viewer asks of
//! its window is asked here, call for call what the handlers called before
//! (P6-V1). The Windows files beside it (`startup`, `fullscreen`, `taskbar`,
//! `input`, `chrome`'s tooltips) do their part through it. Item V2 fills in
//! a second window and the screen's size.

use core::ffi::c_void;
use std::cell::Cell;
use std::path::Path;
use std::sync::OnceLock;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HGLOBAL, HMODULE, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, ClientToScreen, CreateCompatibleDC, CreateRectRgn, CreateSolidBrush, DeleteDC, DeleteObject,
    EndPaint, ExcludeClipRect, FillRect, GdiFlush, GetDC, GetUpdateRect, InvalidateRect, InvalidateRgn, ReleaseDC,
    RestoreDC, SaveDC, ScreenToClient, SelectObject, UpdateWindow, HBRUSH, HDC, HGDIOBJ, PAINTSTRUCT, SRCCOPY,
};
use windows::Win32::System::LibraryLoader::{LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::ProcessStatus::{K32EnumProcessModules, K32GetModuleBaseNameW};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetForegroundWindow, GetWindowPlacement, GetWindowRect, GetWindowTextW, IsZoomed, KillTimer,
    LoadCursorW, PostMessageW, ScrollDC, SendMessageW, SetCursor, SetForegroundWindow, SetTimer, SetWindowTextW,
    HCURSOR, IDC_ARROW, IDC_CROSS, IDC_HAND, IDC_IBEAM, IDC_SIZEALL, IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE,
    IDC_SIZEWE, WINDOWPLACEMENT, WM_APP, WM_CLOSE, WM_DPICHANGED, WM_TIMER,
};

use super::{Cursor, Dirs, Msg};
use crate::viewer::render::{self, colorref, BackBuffer, Layout, Rect, CANVAS, WINDOW};
use crate::viewer::{chrome, fullscreen, input, placement, startup, steps, taskbar};

// The clipboard's calls, declared here: the `windows` crate has them behind a
// feature nothing else needs.
#[link(name = "user32", kind = "raw-dylib")]
extern "system" {
    fn OpenClipboard(owner: HWND) -> i32;
    fn GetClipboardData(format: u32) -> *mut c_void;
    fn CloseClipboard() -> i32;
}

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
/// wParam: `what`, lParam: the exit code.
const HANDOFF: u32 = WM_APP + 8;
const FIRST: u32 = WM_APP + 9;
const ACTIVATE: u32 = WM_APP + 10;
const REGION: u32 = WM_APP + 11;
const TOOL: u32 = WM_APP + 12;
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
        Msg::Handoff { what, code } => (HANDOFF, what, code as isize),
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
        HANDOFF => Msg::Handoff { what: wp.0, code: lp.0 as u32 },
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

fn rect(r: Rect) -> RECT {
    RECT { left: r.x, top: r.y, right: r.x + r.w, bottom: r.y + r.h }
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
    pub fn clipboard(self) -> Option<String> {
        const UNICODE_TEXT: u32 = 13;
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

// ------------------------------------------------------------------ painting

/// The strips' and the canvas's brush, for `Paint::blank`.
static BRUSHES: OnceLock<[isize; 2]> = OnceLock::new();

/// Make them (at the start, before the window: PHASE3_DESIGN 3.1).
pub fn make_brushes() -> [HBRUSH; 2] {
    BRUSHES
        // SAFETY: plain GDI calls.
        .get_or_init(|| [WINDOW, CANVAS].map(|c| unsafe { CreateSolidBrush(COLORREF(colorref(c))) }.0 as isize))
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
pub fn dirs() -> Option<Dirs> {
    let settings = placement::data_dir()?;
    Some(Dirs { cache: settings.join("previews"), settings, temp: std::env::temp_dir() })
}

/// This thread gives way to every other from now on.
pub fn give_way() {
    // SAFETY: this thread's own pseudo-handle.
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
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
            // (An exit code with its top bit set, as a crashed child's.)
            (Msg::Handoff { what: 7 << 2 | 2, code: 0xC000_0005 }, 8, 30, 0xC000_0005),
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

    #[test]
    fn a_rectangle_as_windows_has_it() {
        let r = rect(Rect { x: -3, y: 31, w: 900, h: 640 });
        assert_eq!(r, RECT { left: -3, top: 31, right: 897, bottom: 671 });
    }

    #[test]
    fn no_window_takes_no_message() {
        assert!(!Win::default().post(Msg::Opened));
    }

    /// A block as the clipboard gives it (never the user's own clipboard).
    #[test]
    fn the_text_of_a_block() {
        use windows::Win32::System::Memory::{GlobalAlloc, GMEM_MOVEABLE};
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
        }
    }
}
