//! The Remote Desktop rules (PHASE3_DESIGN §12a; SPEED_PLAN 3.4).
//!
//! `remote = GetSystemMetrics(SM_REMOTESESSION) != 0`, read at start-up (one
//! user32 call) and again on `WM_DISPLAYCHANGE`, `WM_DPICHANGED` and
//! `WM_ACTIVATEAPP` (a session can be taken over from Remote Desktop to the
//! console and back). `DFV_TEST_REMOTE=1` (test mode only) forces it on.
//!
//! With `remote`: no animations (the arrows switch between hidden and
//! shown, the full-screen bar jumps, the busy loading bar stands still); a
//! pan moves what is on screen with `ScrollDC` and presents only the strips
//! it uncovered (`scroll`); progressive repaints come at most every
//! `PRESENT_MS`. Everything else is the local path. Sunshine sessions are
//! console sessions: local rules.

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{CreateRectRgn, DeleteObject, GetDC, GetUpdateRect, InvalidateRgn, ReleaseDC, HGDIOBJ};
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, ScrollDC, SM_REMOTESESSION};

/// Progressive repaints at most this often under Remote Desktop (DWM
/// composes at about 32 frames a second there: bench/open_bench.py).
pub const PRESENT_MS: f64 = 33.0;

/// Whether this session is a Remote Desktop one.
pub fn session_is_remote() -> bool {
    // SAFETY: no pointers.
    unsafe { GetSystemMetrics(SM_REMOTESESSION) != 0 }
}

/// The rule in force, and whether it was forced on (`DFV_TEST_REMOTE=1`).
#[derive(Clone, Copy, Debug)]
pub struct Remote {
    pub on: bool,
    pub forced: bool,
    /// Times it was looked at again (for the test pipe).
    pub checks: u32,
}

impl Remote {
    pub fn new(forced: bool) -> Remote {
        Remote { on: forced || session_is_remote(), forced, checks: 0 }
    }

    /// Look again. True when the rule changed.
    pub fn check(&mut self) -> bool {
        self.checks = self.checks.wrapping_add(1);
        let on = self.forced || session_is_remote();
        let changed = on != self.on;
        self.on = on;
        changed
    }
}

/// Move what the screen shows of `area` (client px) by (`dx`, `dy`) with
/// `ScrollDC` on the window's DC, and invalidate what that could not fill
/// from the screen (ScrollDC's update region). False, with nothing done,
/// when part of the window is still to be painted (what is on screen is not
/// what the back buffer had before the move) or the scroll fails: the
/// caller then presents the whole area.
pub fn scroll(hwnd: HWND, area: RECT, dx: i32, dy: i32) -> bool {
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

/// The strips of `area` a move by (`dx`, `dy`) uncovers (none when the move
/// is as large as the area: then all of it).
pub fn uncovered(area: RECT, dx: i32, dy: i32) -> Vec<RECT> {
    let (w, h) = (area.right - area.left, area.bottom - area.top);
    if dx.abs() >= w || dy.abs() >= h {
        return vec![area];
    }
    let mut out = Vec::new();
    if dx > 0 {
        out.push(RECT { right: area.left + dx, ..area });
    } else if dx < 0 {
        out.push(RECT { left: area.right + dx, ..area });
    }
    if dy > 0 {
        out.push(RECT { bottom: area.top + dy, ..area });
    } else if dy < 0 {
        out.push(RECT { top: area.bottom + dy, ..area });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_strips_a_move_uncovers() {
        let a = RECT { left: 0, top: 31, right: 900, bottom: 671 };
        assert!(uncovered(a, 0, 0).is_empty());
        assert_eq!(uncovered(a, 5, 0), vec![RECT { left: 0, top: 31, right: 5, bottom: 671 }]);
        assert_eq!(uncovered(a, -5, 0), vec![RECT { left: 895, top: 31, right: 900, bottom: 671 }]);
        assert_eq!(
            uncovered(a, 3, -7),
            vec![RECT { left: 0, top: 31, right: 3, bottom: 671 }, RECT { left: 0, top: 664, right: 900, bottom: 671 }]
        );
        assert_eq!(uncovered(a, 0, 4), vec![RECT { left: 0, top: 31, right: 900, bottom: 35 }]);
        assert_eq!(uncovered(a, 900, 0), vec![a]);
        assert_eq!(uncovered(a, 0, -640), vec![a]);
    }

    #[test]
    fn forced_is_always_on() {
        let mut r = Remote::new(true);
        assert!(r.on);
        assert!(!r.check());
        assert!(r.on && r.checks == 1);
    }
}
