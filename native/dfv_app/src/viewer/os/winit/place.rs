//! Where a new window goes, and how large it is: from the place saved at the
//! last close and the screens there are now.
//!
//! What is saved is the window's corner with its frame, where the system tells
//! it (never on Wayland), and the size of what is inside the frame.

use crate::viewer::placement::{centred, Saved};
use crate::viewer::render::Rect;

/// A screen: its place on the desktop in its own pixels, and its DPI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Screen {
    pub area: Rect,
    pub dpi: u32,
}

/// What to ask the system for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plan {
    /// The client area, in pixels.
    pub client: (i32, i32),
    /// The frame's corner; None: the system's to choose.
    pub at: Option<(i32, i32)>,
    pub dpi: u32,
    pub maximised: bool,
}

/// How much of a rectangle has to be on a screen: enough to take hold of it.
const SEEN: i32 = 32;

/// The plan for `saved`, or for a first start on the first of `screens`.
/// `places`: the system lets a program choose its window's place.
pub fn plan(saved: Option<Saved>, screens: &[Screen], places: bool) -> Plan {
    let first = screens.first().copied().unwrap_or(Screen { area: Rect { x: 0, y: 0, w: 1280, h: 800 }, dpi: 96 });
    let Some(s) = saved else {
        let r = centred(first.area);
        return Plan { client: (r.w.max(1), r.h.max(1)), at: None, dpi: first.dpi, maximised: false };
    };
    let shared = |a: Rect| {
        let (w, h) = ((s.normal.x + s.normal.w).min(a.x + a.w) - s.normal.x.max(a.x), (s.normal.y + s.normal.h).min(a.y + a.h) - s.normal.y.max(a.y));
        if w >= SEEN && h >= SEEN { w as i64 * h as i64 } else { 0 }
    };
    // (Without places the corner says nothing: the first screen, as good as any.)
    let on = screens.iter().copied().filter(|m| places && shared(m.area) > 0).max_by_key(|m| shared(m.area));
    let m = on.unwrap_or(first);
    // As large to the eye as it was, and no larger than the screen.
    let scaled = |n: i32, most: i32| (n as i64 * m.dpi as i64 / s.dpi.max(1) as i64).clamp(1, most.max(1) as i64) as i32;
    Plan {
        client: (scaled(s.normal.w, m.area.w), scaled(s.normal.h, m.area.h)),
        at: on.map(|_| (s.normal.x, s.normal.y)),
        dpi: m.dpi,
        maximised: s.maximized,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn r(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }

    const LEFT: Screen = Screen { area: r(0, 0, 1920, 1080), dpi: 96 };
    const RIGHT: Screen = Screen { area: r(1920, 0, 3840, 2160), dpi: 192 };

    fn saved(normal: Rect, dpi: u32) -> Option<Saved> {
        Some(Saved { normal, maximized: false, dpi })
    }

    #[test]
    fn a_first_start() {
        assert_eq!(plan(None, &[LEFT, RIGHT], true), Plan { client: (1632, 918), at: None, dpi: 96, maximised: false });
        assert_eq!(plan(None, &[RIGHT], false).dpi, 192);
        // No screen told of: some size all the same.
        assert_eq!(plan(None, &[], true).client, (1088, 680));
    }

    #[test]
    fn where_it_was() {
        let was = r(100, 50, 1200, 800);
        assert_eq!(plan(saved(was, 96), &[LEFT, RIGHT], true), Plan { client: (1200, 800), at: Some((100, 50)), dpi: 96, maximised: false });
        // Without places only the size.
        assert_eq!(plan(saved(was, 96), &[LEFT], false).at, None);
        // The screen with the larger part of it; its DPI has changed since.
        let p = plan(saved(r(1800, 50, 1000, 800), 96), &[LEFT, RIGHT], true);
        assert_eq!((p.client, p.at, p.dpi), ((2000, 1600), Some((1800, 50)), 192));
        // Its screen is gone, or only a sliver of the window would be seen.
        for far in [r(6000, 100, 1200, 800), r(1900, 100, 1200, 800), r(100, -790, 1200, 800)] {
            let p = plan(saved(far, 96), &[LEFT], true);
            assert_eq!((p.client, p.at), ((1200, 800), None), "{far:?}");
        }
        // Larger than the screen now, and maximised.
        let s = Some(Saved { normal: r(10, 10, 3000, 2000), maximized: true, dpi: 96 });
        assert_eq!(plan(s, &[LEFT], true), Plan { client: (1920, 1080), at: Some((10, 10)), dpi: 96, maximised: true });
    }
}
