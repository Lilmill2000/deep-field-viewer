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
//! it uncovered (`Win::scroll`); progressive repaints come at most every
//! `PRESENT_MS`. Everything else is the local path. Sunshine sessions are
//! console sessions: local rules.

use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_REMOTESESSION};

use super::render::Rect;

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

/// The strips of `area` a move by (`dx`, `dy`) uncovers (none when the move
/// is as large as the area: then all of it).
pub fn uncovered(area: Rect, dx: i32, dy: i32) -> Vec<Rect> {
    if dx.abs() >= area.w || dy.abs() >= area.h {
        return vec![area];
    }
    let mut out = Vec::new();
    if dx > 0 {
        out.push(Rect { w: dx, ..area });
    } else if dx < 0 {
        out.push(Rect { x: area.x + area.w + dx, w: -dx, ..area });
    }
    if dy > 0 {
        out.push(Rect { h: dy, ..area });
    } else if dy < 0 {
        out.push(Rect { y: area.y + area.h + dy, h: -dy, ..area });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_strips_a_move_uncovers() {
        let a = Rect { x: 0, y: 31, w: 900, h: 640 };
        assert!(uncovered(a, 0, 0).is_empty());
        assert_eq!(uncovered(a, 5, 0), vec![Rect { x: 0, y: 31, w: 5, h: 640 }]);
        assert_eq!(uncovered(a, -5, 0), vec![Rect { x: 895, y: 31, w: 5, h: 640 }]);
        assert_eq!(uncovered(a, 3, -7), vec![Rect { x: 0, y: 31, w: 3, h: 640 }, Rect { x: 0, y: 664, w: 900, h: 7 }]);
        assert_eq!(uncovered(a, 0, 4), vec![Rect { x: 0, y: 31, w: 900, h: 4 }]);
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
