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
//!
//! On Linux what the session's own variables say (`shown_elsewhere`). macOS
//! tells nobody that its screen is shared: local rules.

use super::render::Rect;

/// Progressive repaints at most this often under Remote Desktop (DWM
/// composes at about 32 frames a second there: bench/open_bench.py).
pub const PRESENT_MS: f64 = 33.0;

/// Whether this session is a Remote Desktop one.
#[cfg(windows)]
pub fn session_is_remote() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_REMOTESESSION};
    // SAFETY: no pointers.
    unsafe { GetSystemMetrics(SM_REMOTESESSION) != 0 }
}

/// Whether the window is shown over a network.
#[cfg(unix)]
pub fn session_is_remote() -> bool {
    cfg!(target_os = "linux") && shown_elsewhere(|name| std::env::var_os(name).map(|v| v.to_string_lossy().into_owned()))
}

/// Linux: whether what `var` says of the session's variables means that its
/// windows are shown over a network. X11 is where `DISPLAY` names a host
/// (`ssh -X`: `localhost:10.0`). A Wayland desktop's is a file of this PC, which
/// only a program carries further (waypipe, over ssh). A desktop that is served
/// as a whole says so by a variable of its own.
#[cfg(any(test, unix))]
fn shown_elsewhere(var: impl Fn(&str) -> Option<String>) -> bool {
    let var = |name: &str| var(name).filter(|v| !v.is_empty());
    if ["XRDP_SESSION", "CHROME_REMOTE_DESKTOP_SESSION", "VNCDESKTOP"].iter().any(|n| var(n).is_some()) {
        return true;
    }
    if var("WAYLAND_DISPLAY").or_else(|| var("WAYLAND_SOCKET")).is_some() {
        return var("SSH_CONNECTION").is_some();
    }
    // (`unix:0` and a path are of this PC, too.)
    let host = var("DISPLAY").and_then(|d| Some(d.rsplit_once(':')?.0.to_string()));
    host.is_some_and(|h| !h.is_empty() && !h.starts_with('/') && h.split('/').next() != Some("unix"))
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
    fn what_is_shown_over_a_network() {
        let on = |vars: &[(&str, &str)]| shown_elsewhere(|n| vars.iter().find(|v| v.0 == n).map(|v| v.1.to_string()));
        let ssh = ("SSH_CONNECTION", "192.0.2.7 50022 192.0.2.9 22");
        for here in [":0", ":0.0", "unix:0", "unix/pc:0", "/private/tmp/launch/org.xquartz:0", "", "nonsense"] {
            assert!(!on(&[("DISPLAY", here)]), "{here}");
            // (Started from a shell over ssh, to be seen on this PC's screen.)
            assert!(!on(&[("DISPLAY", here), ssh]), "{here}");
        }
        for there in ["localhost:10.0", "192.0.2.7:0", "pc.example:0.0", "[::1]:11.0", "tcp/localhost:10"] {
            assert!(on(&[("DISPLAY", there)]), "{there}");
        }
        assert!(!on(&[]) && !on(&[("WAYLAND_DISPLAY", "wayland-0"), ("DISPLAY", ":0")]));
        // (The window goes to Wayland where both are there.)
        assert!(!on(&[("WAYLAND_DISPLAY", "wayland-0"), ("DISPLAY", "localhost:10.0")]));
        assert!(on(&[("WAYLAND_DISPLAY", "wayland-1"), ssh]) && on(&[("WAYLAND_SOCKET", "5"), ssh]));
        assert!(on(&[("WAYLAND_DISPLAY", ""), ("DISPLAY", "localhost:10.0")]));
        assert!(on(&[("XRDP_SESSION", "1"), ("DISPLAY", ":10.0")]));
    }

    #[test]
    fn forced_is_always_on() {
        let mut r = Remote::new(true);
        assert!(r.on);
        assert!(!r.check());
        assert!(r.on && r.checks == 1);
    }
}
