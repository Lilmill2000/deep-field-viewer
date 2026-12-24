//! Where a new window goes, and how large it is: from the place saved at the
//! last close and the screens there are now; and the size it has, which the
//! system tells when it likes (`Size`).
//!
//! What is saved is the window's corner with its frame, where the system tells
//! it (never on Wayland), and the size of what is inside the frame.

use std::time::Instant;

use crate::viewer::placement::{centred, Saved};
use crate::viewer::render::Rect;

/// A screen: its place on the desktop in its own pixels, and its DPI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Screen {
    pub area: Rect,
    pub dpi: u32,
}

pub fn dpi_of(scale: f64) -> u32 {
    (scale * 96.0).round() as u32
}

/// What a Wayland desktop tells of a screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Output {
    /// Its mode, in pixels: that of a screen lying down. It stands upright: `turned`.
    pub mode: (i32, i32),
    pub turned: bool,
    /// Its scale, the next whole number up.
    pub whole: i32,
    /// Its size as the desktop counts it, as it stands: where that has a word for it.
    pub logical: Option<(i32, i32)>,
}

impl Output {
    /// How many pixels a window has that covers it, and at which scale. That is told
    /// in 120ths, and winit rounds each side by itself: 2560 x 1440 at 150% are
    /// 1707 x 960 to the desktop, and 2561 x 1440 to a window.
    pub fn covered(&self) -> ((i32, i32), f64) {
        let (w, h) = if self.turned { (self.mode.1, self.mode.0) } else { self.mode };
        let whole = self.whole.max(1);
        let Some((lw, lh)) = self.logical.filter(|l| l.0 > 0 && l.1 > 0) else { return ((w, h), whole as f64) };
        let parts = (w as f64 / lw as f64 * 120.0).round() as i32;
        // (Some count in pixels whatever the scale is, as GNOME without fractional ones.)
        if parts <= (whole - 1) * 120 || parts > whole * 120 {
            return ((w, h), whole as f64);
        }
        let scale = parts as f64 / 120.0;
        let real = |n: i32| (n as f64 * scale).round() as i32;
        ((real(lw), real(lh)), scale)
    }
}

/// The client area as the viewer knows it, and as the system has it. They differ
/// from when the system says another until the viewer hears of it, once for all
/// that came together; and from when the viewer asks for full screen until the
/// system has done it, or its time is over: the viewer draws for the new size
/// meanwhile. Nothing is shown while they do.
#[derive(Clone, Copy, Debug, Default)]
pub struct Size {
    pub client: (i32, i32),
    pub real: (i32, i32),
    by: Option<Instant>,
}

impl Size {
    pub fn new(client: (i32, i32)) -> Size {
        Size { client, real: client, by: None }
    }

    /// The viewer has asked for something that will make it `to`, `by` then at the latest.
    pub fn ask(&mut self, to: (i32, i32), by: Instant) {
        self.client = to;
        self.by = (to != self.real).then_some(by);
    }

    /// When it is what it is, whatever was asked for.
    pub fn by(&self) -> Option<Instant> {
        self.by
    }

    /// The system says `real`; `done`: that is its answer to what was asked for. (An
    /// answer can be another size than was thought, by a pixel or by a panel.)
    pub fn told(&mut self, real: (i32, i32), done: bool) {
        self.real = real;
        if done || real == self.client {
            self.by = None;
        }
    }

    /// The viewer has to hear of a new size: `client` is it from here on.
    pub fn settle(&mut self, now: Instant) -> bool {
        if self.by.is_some_and(|t| now >= t) {
            self.by = None;
        }
        let new = self.by.is_none() && self.client != self.real;
        if new {
            self.client = self.real;
        }
        new
    }
}

/// `a` is `b`, but for how a desktop rounds.
pub fn near(a: (i32, i32), b: (i32, i32)) -> bool {
    a.0.abs_diff(b.0) <= 2 && a.1.abs_diff(b.1) <= 2
}

/// The smallest rectangle with all of `parts` in it.
pub fn around(parts: &[Rect]) -> Option<Rect> {
    parts.iter().copied().reduce(|a, b| {
        let (x, y) = (a.x.min(b.x), a.y.min(b.y));
        Rect { x, y, w: (a.x + a.w).max(b.x + b.w) - x, h: (a.y + a.h).max(b.y + b.h) - y }
    })
}

/// What to ask the system for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plan {
    /// The client area, in pixels.
    pub client: (i32, i32),
    /// The frame's corner; None: the system's to choose.
    pub at: Option<(i32, i32)>,
    /// The screen it was planned for. (Wayland tells its scale for certain only when
    /// there is a window: with another one the plan is made again.)
    pub on: Screen,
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
        return Plan { client: (r.w.max(1), r.h.max(1)), at: None, on: first, maximised: false };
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
        on: m,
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
        assert_eq!(plan(None, &[LEFT, RIGHT], true), Plan { client: (1632, 918), at: None, on: LEFT, maximised: false });
        assert_eq!(plan(None, &[RIGHT], false).on, RIGHT);
        // No screen told of: some size all the same.
        assert_eq!(plan(None, &[], true).client, (1088, 680));
    }

    #[test]
    fn where_it_was() {
        let was = r(100, 50, 1200, 800);
        assert_eq!(plan(saved(was, 96), &[LEFT, RIGHT], true), Plan { client: (1200, 800), at: Some((100, 50)), on: LEFT, maximised: false });
        // Without places only the size.
        assert_eq!(plan(saved(was, 96), &[LEFT], false).at, None);
        // The screen with the larger part of it; its DPI has changed since.
        let p = plan(saved(r(1800, 50, 1000, 800), 96), &[LEFT, RIGHT], true);
        assert_eq!((p.client, p.at, p.on), ((2000, 1600), Some((1800, 50)), RIGHT));
        // Its screen is gone, or only a sliver of the window would be seen.
        for far in [r(6000, 100, 1200, 800), r(1900, 100, 1200, 800), r(100, -790, 1200, 800)] {
            let p = plan(saved(far, 96), &[LEFT], true);
            assert_eq!((p.client, p.at), ((1200, 800), None), "{far:?}");
        }
        // Larger than the screen now, and maximised.
        let s = Some(Saved { normal: r(10, 10, 3000, 2000), maximized: true, dpi: 96 });
        assert_eq!(plan(s, &[LEFT], true), Plan { client: (1920, 1080), at: Some((10, 10)), on: LEFT, maximised: true });
    }

    /// 2560 x 1440 at 125, 150 and 175%: the desktop says "2" and then the truth.
    #[test]
    fn a_scale_between_two_whole_ones() {
        for (logical, dpi, covers) in [((2048, 1152), 120, (2560, 1440)), ((1707, 960), 144, (2561, 1440)), ((1463, 823), 168, (2560, 1440))] {
            let told = Output { mode: (2560, 1440), turned: false, whole: 2, logical: None };
            assert_eq!(told.covered(), ((2560, 1440), 2.0));
            // By its logical size it is known before there is a window.
            let (size, scale) = Output { logical: Some(logical), ..told }.covered();
            assert_eq!((size, dpi_of(scale)), (covers, dpi));
            // Without one: planned with 192, then again with what the window has.
            let guess = Screen { area: r(0, 0, 2560, 1440), dpi: 192 };
            let left = saved(r(0, 0, 2304, 1296), dpi);
            assert_eq!(plan(left, &[guess], false).client, (2560, 1440), "too large, as it was: cut to the screen");
            let p = plan(None, &[guess], false);
            assert_eq!(plan(None, &[Screen { dpi, ..p.on }], false).client, (2176, 1224), "85% of the screen at every scale");
            assert_eq!(plan(left, &[Screen { dpi, ..p.on }], false).client, (2304, 1296), "as it was left");
        }
    }

    #[test]
    fn a_screen_that_stands_upright() {
        let mut o = Output { mode: (2560, 1440), turned: true, whole: 1, logical: None };
        assert_eq!(o.covered(), ((1440, 2560), 1.0));
        o.logical = Some((1440, 2560));
        assert_eq!(o.covered(), ((1440, 2560), 1.0));
        (o.whole, o.logical) = (2, Some((1152, 2048)));
        assert_eq!(o.covered(), ((1440, 2560), 1.25));
        // The desktop counts in pixels: its whole scale is the one there is. And nonsense.
        for logical in [(1440, 2560), (0, 0), (-5, 3), (1, 1)] {
            o.logical = Some(logical);
            assert_eq!(o.covered(), ((1440, 2560), 2.0), "{logical:?}");
        }
        assert_eq!(Output::default().covered(), ((0, 0), 1.0));
        let upright = Screen { area: r(0, 0, 1440, 2560), dpi: 96 };
        assert_eq!(plan(None, &[upright], false).client, (1224, 2176));
        // A window from a screen lying down is no wider than this one.
        assert_eq!(plan(saved(r(0, 0, 2304, 1296), 96), &[upright], true).client, (1440, 1296));
    }

    #[test]
    fn many_sizes_are_told_once() {
        let now = Instant::now();
        let mut s = Size::new((1000, 700));
        assert!(!s.settle(now));
        for i in 1..60 {
            s.told((1000 + i, 700), false);
        }
        assert_eq!(s.client, (1000, 700), "until the viewer hears of it");
        assert!(s.settle(now) && !s.settle(now));
        assert_eq!((s.client, s.real), ((1059, 700), (1059, 700)));
        // There and back again: nothing to hear.
        s.told((5, 5), false);
        s.told((1059, 700), false);
        assert!(!s.settle(now));
    }

    #[test]
    fn full_screen_is_what_the_desktop_makes_of_it() {
        let now = Instant::now();
        let by = now + std::time::Duration::from_millis(400);
        let asked = || {
            let mut s = Size::new((1000, 700));
            s.ask((2560, 1440), by);
            assert!(s.by() == Some(by) && !s.settle(now) && s.client == (2560, 1440));
            s
        };
        // As it was thought: it is drawn already.
        let mut s = asked();
        s.told((2560, 1440), false);
        assert!(!s.settle(now) && s.by().is_none() && s.client == s.real);
        // Another by a pixel, by its last word: at once.
        let mut s = asked();
        s.told((2561, 1440), true);
        assert!(s.settle(now) && s.client == (2561, 1440));
        // A size on the way there, or one from before, is waited over.
        let mut s = asked();
        s.told((1700, 1000), false);
        assert!(!s.settle(now) && s.client == (2560, 1440) && s.by() == Some(by));
        s.told((2560, 1440), false);
        assert!(!s.settle(now) && s.by().is_none());
        // Nobody answers: it is what it is.
        let mut s = asked();
        assert!(s.settle(by) && s.client == (1000, 700) && s.by().is_none());
        // It has that size already.
        let mut s = Size::new((2560, 1440));
        s.ask((2560, 1440), by);
        assert!(s.by().is_none() && !s.settle(now));
        assert!(near((2559, 1442), (2561, 1440)) && !near((2558, 1440), (2561, 1440)) && !near((2560, 1400), (2560, 1440)));
    }
}
