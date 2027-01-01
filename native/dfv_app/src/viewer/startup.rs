//! The window's class, creation, DWM attributes and show (PHASE3_DESIGN
//! §3.1 steps 4 to 7). Only user32, gdi32 and dwmapi are called.

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAK, DWMWA_TRANSITIONS_FORCEDISABLED, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWINDOWATTRIBUTE};
use windows::Win32::Graphics::Gdi::CreateSolidBrush;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{GetStartupInfoW, STARTF_USESHOWWINDOW, STARTUPINFOW};
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForSystem};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, LoadCursorW, RegisterClassExW, SetWindowPlacement, ShowWindow, CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW,
    IDC_ARROW, SHOW_WINDOW_CMD, SW_MAXIMIZE, SW_MINIMIZE, SW_SHOWMAXIMIZED, SW_SHOWMINIMIZED, SW_SHOWMINNOACTIVE,
    SW_SHOWNA, SW_SHOWNOACTIVATE, SW_SHOWNORMAL, WINDOWPLACEMENT, WINDOW_EX_STYLE, WNDCLASSEXW, WNDPROC, WS_MAXIMIZE,
    WS_OVERLAPPEDWINDOW,
};

use super::os::win::rect;
use super::placement::{default_client, Saved};
use super::render::{colorref, CANVAS};

// dwmapi's two functions, declared here rather than called through the
// `windows` crate: its wrappers turn the HRESULT into a `windows::core::Error`,
// whose `From<HRESULT>` asks oleaut32's `GetErrorInfo` and so would make
// oleaut32.dll a load-time import (§1.2 allows only user32, gdi32, dwmapi).
#[link(name = "dwmapi", kind = "raw-dylib")]
extern "system" {
    fn DwmSetWindowAttribute(hwnd: HWND, attr: DWMWINDOWATTRIBUTE, value: *const core::ffi::c_void, size: u32) -> i32;
    #[link_name = "DwmFlush"]
    fn dwm_flush_raw() -> i32;
}

/// `DwmFlush`: returns after the next composition. Gives the HRESULT.
pub fn dwm_flush() -> i32 {
    // SAFETY: no arguments.
    unsafe { dwm_flush_raw() }
}

pub const CLASS: PCWSTR = w!("DeepFieldViewerNative");

pub fn instance() -> HINSTANCE {
    // SAFETY: the exe's own module handle.
    unsafe { GetModuleHandleW(None) }.map(|m| HINSTANCE(m.0)).unwrap_or_default()
}

/// Step 4: the class. Arrow cursor, the canvas colour as background, double
/// clicks; no icon yet (§6.10).
pub fn register(proc_: WNDPROC) -> bool {
    // SAFETY: plain Win32 calls with valid arguments; the class name is static.
    unsafe {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
            lpfnWndProc: proc_,
            hInstance: instance(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: CreateSolidBrush(COLORREF(colorref(CANVAS))),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc) != 0
    }
}

/// The outer rectangle for a client rectangle, at the system DPI (the
/// window does not exist yet to ask its own).
fn outer(client: RECT) -> RECT {
    let mut r = client;
    // SAFETY: a RECT to adjust.
    unsafe {
        let _ = AdjustWindowRectExForDpi(&mut r, WS_OVERLAPPEDWINDOW, false, WINDOW_EX_STYLE(0), GetDpiForSystem());
    }
    r
}

/// Step 5: the window, hidden, at its normal rectangle, titled already.
/// `maximised` (P4-5's show variant b for a window shown maximised): made
/// maximised (`WS_MAXIMIZE`; the rectangle given is its normal one), so
/// that `show` can show it as it is without activating it.
pub fn create(title: &[u16], saved: Option<Saved>, maximised: bool) -> Option<HWND> {
    let r = match saved {
        Some(s) => rect(s.normal),
        None => outer(rect(default_client())),
    };
    // SAFETY: the class is registered; the title is NUL-terminated.
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS,
            PCWSTR(title.as_ptr()),
            if maximised { WS_OVERLAPPEDWINDOW | WS_MAXIMIZE } else { WS_OVERLAPPEDWINDOW },
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
            None,
            None,
            Some(instance()),
            None,
        )
    }
    .ok()
}

/// A DWM attribute that is a BOOL.
fn dwm_bool(hwnd: HWND, attr: DWMWINDOWATTRIBUTE, on: bool) {
    let v: i32 = on as i32;
    // SAFETY: a BOOL-sized attribute value.
    unsafe {
        DwmSetWindowAttribute(hwnd, attr, (&v as *const i32).cast(), std::mem::size_of::<i32>() as u32);
    }
}

/// Step 6: dark title bar; the fade switch (section 7): on unless the fade is kept.
pub fn dwm(hwnd: HWND, fade_off: bool) {
    dwm_bool(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, true);
    if fade_off {
        dwm_bool(hwnd, DWMWA_TRANSITIONS_FORCEDISABLED, true);
    }
}

/// What the starting program asked for (`STARTF_USESHOWWINDOW`): only
/// maximised or minimised win over the saved state (§3.1 step 7).
fn asked_show() -> Option<SHOW_WINDOW_CMD> {
    let mut si = STARTUPINFOW { cb: std::mem::size_of::<STARTUPINFOW>() as u32, ..Default::default() };
    // SAFETY: a STARTUPINFOW to fill.
    unsafe { GetStartupInfoW(&mut si) };
    if si.dwFlags & STARTF_USESHOWWINDOW != STARTF_USESHOWWINDOW {
        return None;
    }
    let cmd = SHOW_WINDOW_CMD(si.wShowWindow as i32);
    if cmd == SW_SHOWMAXIMIZED || cmd == SW_MAXIMIZE {
        Some(SW_SHOWMAXIMIZED)
    } else if cmd == SW_SHOWMINIMIZED || cmd == SW_MINIMIZE || cmd == SW_SHOWMINNOACTIVE {
        Some(cmd)
    } else {
        None
    }
}

/// The show command `show` uses: what the starting program asked for when
/// it is maximised or minimised, else the saved state, else normal.
fn show_cmd(saved: Option<Saved>) -> SHOW_WINDOW_CMD {
    let asked = asked_show();
    match saved {
        Some(s) => asked.unwrap_or(if s.maximized { SW_SHOWMAXIMIZED } else { SW_SHOWNORMAL }),
        None => asked.unwrap_or(SW_SHOWNORMAL),
    }
}

/// The show will maximise the window.
pub fn shows_maximised(saved: Option<Saved>) -> bool {
    show_cmd(saved) == SW_SHOWMAXIMIZED
}

/// Step 7: show. A saved place is restored with `SetWindowPlacement` (that
/// call is the show); else `ShowWindow` at the default rectangle.
/// `activate` false (P4-5's variant b): a normal window is shown without
/// activation (`SW_SHOWNOACTIVATE`), a maximised one made maximised by
/// `create` as it is (`SW_SHOWNA`); the caller activates it after the first
/// frame. A minimised one is shown as asked. True when the show activated
/// the window (or was asked to).
pub fn show(hwnd: HWND, saved: Option<Saved>, activate: bool) -> bool {
    let mut cmd = show_cmd(saved);
    if !activate && cmd == SW_SHOWMAXIMIZED {
        // SAFETY: a live window of this thread.
        if unsafe { windows::Win32::UI::WindowsAndMessaging::IsZoomed(hwnd) }.as_bool() {
            // SAFETY: as above.
            unsafe {
                let _ = ShowWindow(hwnd, SW_SHOWNA);
            }
            return false;
        }
    }
    let quiet = !activate && cmd == SW_SHOWNORMAL;
    if quiet {
        cmd = SW_SHOWNOACTIVATE;
    }
    // SAFETY: a live window of this thread.
    unsafe {
        match saved {
            Some(s) => {
                let wp = WINDOWPLACEMENT {
                    length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
                    showCmd: cmd.0 as u32,
                    rcNormalPosition: rect(s.normal),
                    ..Default::default()
                };
                if SetWindowPlacement(hwnd, &wp).is_err() {
                    let _ = ShowWindow(hwnd, cmd);
                }
            }
            None => {
                let _ = ShowWindow(hwnd, cmd);
            }
        }
    }
    !quiet
}

/// The client size the window will have once `show` has shown it (P4-5:
/// the first frame is drawn for it while the show runs). A normal window
/// keeps the client area it was made (or placed) with; a maximised one gets
/// its monitor's work area less the caption; a minimised one none (0, 0).
/// The window checks the real size when the frame is presented.
pub fn client_after_show(hwnd: HWND, saved: Option<Saved>) -> (i32, i32) {
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    let cmd = show_cmd(saved);
    if cmd == SW_SHOWMINIMIZED || cmd == SW_MINIMIZE || cmd == SW_SHOWMINNOACTIVE {
        return (0, 0);
    }
    if cmd != SW_SHOWMAXIMIZED {
        return super::render::client_size(hwnd);
    }
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    // SAFETY: our own window; a MONITORINFO to fill; a RECT to adjust.
    unsafe {
        let m = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if !GetMonitorInfoW(m, &mut mi).as_bool() {
            return (0, 0);
        }
        let mut r = RECT::default();
        let _ = AdjustWindowRectExForDpi(&mut r, WS_OVERLAPPEDWINDOW, false, WINDOW_EX_STYLE(0), GetDpiForWindow(hwnd));
        // The frame hangs off the work area; the caption stays on it.
        let caption = (-r.top) - r.bottom;
        let w = mi.rcWork.right - mi.rcWork.left;
        let h = mi.rcWork.bottom - mi.rcWork.top - caption;
        (w.max(0), h.max(0))
    }
}

/// Cloak or uncloak the window (`DWMWA_CLOAK`: an app may cloak its own
/// window; P4-5's lost-paint variant b).
pub fn cloak(hwnd: HWND, on: bool) {
    dwm_bool(hwnd, DWMWA_CLOAK, on);
}

/// `DFV_TEST_SIZE` (test mode, §15.1): the hidden window gets a `w` x `h`
/// client area at its own DPI, its outer top-left at the primary work area's
/// top-left + 40 px. Never maximised; shown by `show(hwnd, None)`.
pub fn place_test(hwnd: HWND, w: i32, h: i32) {
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    use windows::Win32::UI::WindowsAndMessaging::{
        SetWindowPos, SystemParametersInfoW, SPI_GETWORKAREA, SWP_NOACTIVATE, SWP_NOZORDER,
        SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    };
    let mut area = RECT::default();
    // SAFETY: SPI_GETWORKAREA writes one RECT; our own hidden window.
    unsafe {
        let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0, Some((&mut area as *mut RECT).cast()), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
        let mut r = RECT { left: 0, top: 0, right: w, bottom: h };
        let _ = AdjustWindowRectExForDpi(&mut r, WS_OVERLAPPEDWINDOW, false, WINDOW_EX_STYLE(0), GetDpiForWindow(hwnd));
        let _ = SetWindowPos(
            hwnd,
            None,
            area.left + 40,
            area.top + 40,
            r.right - r.left,
            r.bottom - r.top,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

/// A closed hand, the cursor while a picture is dragged, 16 x 16 with the hot
/// spot, 8, 8, in the middle of the hand: `#` black, `.` white, space clear.
/// Our own drawing (P6-R6b): a fist seen from the side it closes on, four
/// fingers with the thumb across three of them.
const CLOSED_HAND: [&str; 16] = [
    "                ",
    "      ## ##     ",
    "   ###..#..#    ",
    "  #..#..#..###  ",
    "  #..#..#..#..# ",
    "  #..#..#..#..# ",
    "   #########..# ",
    "  #.........#.# ",
    " #..........#.# ",
    " #.........#..# ",
    " #..#######...# ",
    "  #...........# ",
    "   #.........#  ",
    "    #.......#   ",
    "    #.......#   ",
    "    #########   ",
];

/// The closed-hand cursor, made from `CLOSED_HAND` (user32 only; made on the
/// first drag, never at start-up).
pub fn closed_hand() -> Option<windows::Win32::UI::WindowsAndMessaging::HCURSOR> {
    // A 32 x 32 monochrome cursor: AND bit 1 = keep the screen, XOR bit 1 = white.
    let mut and = [0xFFu8; 32 * 4];
    let mut xor = [0u8; 32 * 4];
    for (y, row) in CLOSED_HAND.iter().enumerate() {
        for (x, c) in row.bytes().enumerate() {
            let (i, bit) = (y * 4 + x / 8, 0x80u8 >> (x % 8));
            match c {
                b'#' => and[i] &= !bit,
                b'.' => {
                    and[i] &= !bit;
                    xor[i] |= bit;
                }
                _ => {}
            }
        }
    }
    // SAFETY: two planes of 32 x 32 bits, as CreateCursor reads them.
    unsafe {
        windows::Win32::UI::WindowsAndMessaging::CreateCursor(
            Some(instance()),
            8,
            8,
            32,
            32,
            and.as_ptr().cast(),
            xor.as_ptr().cast(),
        )
    }
    .ok()
}
