//! Full screen and the slide-down bar (PHASE3_DESIGN §6.8;
//! `toggle_fullscreen` 2197-2210, `_top_bar` 2214-2287).
//!
//! - F11, the toolbar's `Full screen`, and in full screen Esc or the bar's
//!   exit button toggle it. Going in: the `WINDOWPLACEMENT` and the style are
//!   kept, the style becomes `WS_POPUP` (the caption and frame of
//!   `WS_OVERLAPPEDWINDOW` taken away) and the window covers its monitor's
//!   whole rectangle (`MonitorFromWindow`, `GetMonitorInfoW`), the documented
//!   way in Win32. Coming back: the style, then the placement. The toolbar
//!   and the status bar are not laid out in full screen (`Layout::full`).
//! - The bar is made on the first use: the toolbar's items except
//!   `Full screen`, a spacer, and `✕  Exit full screen` at the right (its
//!   tooltip `Leave full screen (Esc, F11)`); the window's width and the
//!   toolbar's height. Its items are where the toolbar has them (the same
//!   layout rule, §6.5); the exit button ends `BUTTON_X0` logical px from
//!   the right edge, as the first item starts from the left (the Python
//!   bar's own margin: not measured, the toolbar's). While the picture is
//!   enlarged the switch for smoothing is behind `Crop / export`.
//! - It is not a window and not part of the back buffer: it is drawn over
//!   the canvas at paint time, as the arrows are (`overlay`), from a small
//!   buffer of its own, at `y` (from `-h`, hidden, to 0, down).
//! - The watch (every `WATCH_MS` in full screen, `_watch_top`) and the slide
//!   (`SLIDE_MS`, linear, `_slide_top_bar`) are the window's (app_bars.rs); this
//!   module has the bar's state and drawing. Under Remote Desktop the bar
//!   jumps (§12a).

use std::time::Instant;

use super::chrome::{self, pressed, BUTTON, BUTTON_PAD, BUTTON_X0, TEXT};
use super::render::{scaled, BackBuffer, Rect, TOOLBAR_H, WINDOW};
use super::text::{Align, Font};
use super::ui::strip::{Painter, Strip};
use super::ui::style;
use super::words::{self, Act, SMOOTHING_AT, TOOLBAR};
#[cfg(windows)]
pub use window::{cover, enter, keep, leave, monitor, Saved};

/// Whether there is one: a Mac's own menu bar comes down there, with the window's
/// title and its buttons, and leaves full screen. (The tests' window has it everywhere.)
pub const BAR: bool = cfg!(any(test, not(target_os = "macos")));

/// Logical px from the top of the screen that bring the bar down (`TOP_EDGE`).
pub const TOP_EDGE: f64 = 3.0;
/// How often the pointer is looked at in full screen (`top_watch`).
pub const WATCH_MS: u32 = 80;
/// The slide's length (`top_slide`, 140 ms) and its steps.
pub const SLIDE_MS: f64 = 140.0;
pub const STEP_MS: u32 = 15;
/// The bar goes back up once the pointer is this far below it (logical px).
pub const HIDE_MARGIN: f64 = 40.0;

/// The bar's entry where the toolbar has `Full screen`: the exit button.
pub const EXIT: usize = 11;

/// Entry `i`'s action text (`QAction.text()`): the toolbar's, the exit
/// button's at `EXIT`; None for a separator.
pub fn entry_text(i: usize) -> Option<&'static str> {
    if i == EXIT {
        Some(words::EXIT_FULL_SCREEN)
    } else {
        words::tool(i).and_then(|t| t.text)
    }
}

/// The text entry `i` shows (`iconText()`: the toolbar's without a trailing `…`).
pub fn entry_shown(i: usize) -> Option<&'static str> {
    entry_text(i).map(words::shown)
}

pub fn entry_tip(i: usize) -> &'static str {
    if i == EXIT {
        words::EXIT_FULL_SCREEN_TIP
    } else {
        words::tool(i).map_or("", |t| t.tip)
    }
}

/// What entry `i` does; None for the exit button (it leaves full screen)
/// and for separators.
pub fn entry_act(i: usize) -> Option<Act> {
    if i == EXIT {
        None
    } else {
        words::tool(i).and_then(|t| t.act)
    }
}

/// Whether entry `i` does anything: not an arrow at the first or the last page.
fn leads(turns: [bool; 2], i: usize) -> bool {
    i.checked_sub(TOOLBAR.len()).and_then(|i| turns.get(i).copied()).unwrap_or(true)
}

/// The bar's entry rectangles for a bar `w` wide at `dpi` (bar px: the
/// bar's top-left is (0, 0)). `advance`: a text's advance in device px.
pub fn bar_rects(w: i32, dpi: u32, advance: &dyn Fn(&str) -> i32) -> Vec<Rect> {
    let h = scaled(TOOLBAR_H, dpi);
    let mut r = chrome::toolbar_rects(Rect { x: 0, y: 0, w, h }, dpi, advance);
    let s = dpi as f64 / 96.0;
    let exit_w = chrome::logical(advance(words::EXIT_FULL_SCREEN), s) + BUTTON_PAD;
    // The spacer takes what is left: the exit button at the right edge, but
    // never over the items before it (a bar too narrow for both).
    let before = r[EXIT - 1];
    let right = (w as f64 / s - BUTTON_X0).max(chrome::logical(before.x + before.w, s) + 1.0 + exit_w);
    let (x, ew) = chrome::span(right - exit_w, right, s);
    r[EXIT] = Rect { x, y: r[EXIT].y, w: ew, h: r[EXIT].h };
    r
}

// ------------------------------------------------------------------ the window

/// Windows' side: the style and the place.
#[cfg(windows)]
mod window {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowLongPtrW, GetWindowPlacement, SetWindowLongPtrW, SetWindowPlacement, SetWindowPos, GWL_STYLE,
        HWND_TOP, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER,
        WINDOWPLACEMENT, WS_OVERLAPPEDWINDOW, WS_POPUP,
    };

    /// What full screen keeps to come back to.
    #[derive(Clone, Copy)]
    pub struct Saved {
        pub placement: WINDOWPLACEMENT,
        pub style: isize,
    }

    /// The screen the window is on (most of): `rcMonitor` is all of it, `rcWork`
    /// what the taskbar leaves.
    pub fn monitor(hwnd: HWND) -> Option<MONITORINFO> {
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        // SAFETY: our own window; a MONITORINFO of the size given.
        unsafe {
            let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            GetMonitorInfoW(mon, &mut mi).as_bool().then_some(mi)
        }
    }

    /// The window's placement and style now (to come back to).
    pub fn keep(hwnd: HWND) -> Option<Saved> {
        let mut placement = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        // SAFETY: our own window; a WINDOWPLACEMENT of the size given.
        unsafe {
            GetWindowPlacement(hwnd, &mut placement).ok()?;
            Some(Saved { placement, style: GetWindowLongPtrW(hwnd, GWL_STYLE) })
        }
    }

    /// Into full screen: `WS_POPUP` over the monitor. Sends `WM_SIZE`.
    pub fn enter(hwnd: HWND, saved: &Saved) {
        let Some(m) = monitor(hwnd).map(|mi| mi.rcMonitor) else { return };
        let style = (saved.style & !(WS_OVERLAPPEDWINDOW.0 as isize)) | WS_POPUP.0 as isize;
        // SAFETY: our own window.
        unsafe {
            SetWindowLongPtrW(hwnd, GWL_STYLE, style);
            let _ = SetWindowPos(hwnd, Some(HWND_TOP), m.left, m.top, m.right - m.left, m.bottom - m.top, SWP_NOOWNERZORDER | SWP_FRAMECHANGED);
        }
    }

    /// Cover the monitor the window is on again (a DPI or display change while
    /// in full screen). Sends `WM_SIZE` when the size changes.
    pub fn cover(hwnd: HWND) {
        let Some(m) = monitor(hwnd).map(|mi| mi.rcMonitor) else { return };
        // SAFETY: our own window.
        unsafe {
            let _ = SetWindowPos(hwnd, None, m.left, m.top, m.right - m.left, m.bottom - m.top, SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_NOACTIVATE);
        }
    }

    /// Out of full screen: the style, then the placement kept. Sends `WM_SIZE`.
    pub fn leave(hwnd: HWND, saved: &Saved) {
        // SAFETY: our own window; the placement it had.
        unsafe {
            SetWindowLongPtrW(hwnd, GWL_STYLE, saved.style);
            let _ = SetWindowPlacement(hwnd, &saved.placement);
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_FRAMECHANGED | SWP_NOACTIVATE,
            );
        }
    }
}

// ------------------------------------------------------------------ the bar

#[derive(Clone, Copy, Debug)]
struct Slide {
    from: i32,
    to: i32,
    at: Instant,
}

type Key = (i32, u32, [Option<usize>; 2], bool, Option<bool>, u32);

/// The slide-down bar.
pub struct Bar {
    /// Made (on the first full screen).
    pub built: bool,
    pub visible: bool,
    /// Its top in client px: `-h` hidden, 0 down.
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub dpi: u32,
    /// Entry rectangles, bar px (`bar_rects`).
    pub items: Vec<Rect>,
    /// The entry under the pointer and the one held down.
    pub hot: Option<usize>,
    pub down: Option<usize>,
    /// The checkable entry's state (Crop / export), as the toolbar's.
    pub checked: bool,
    /// As `Texts::smooth`: the switch's entry is the last one, there while it is Some.
    smooth: Option<bool>,
    /// "Page 2 of 5" and its arrows, as in the status bar, which full screen hides:
    /// left of the exit button if there is room (their entries follow that one).
    pages: String,
    turns: [bool; 2],
    pages_at: Option<Rect>,
    /// They are others than the bar was laid out for, or the switch has come or gone.
    others: bool,
    slide: Option<Slide>,
    buf: Option<BackBuffer>,
    drawn: Option<Key>,
    /// Test mode: every y the bar was shown at, in order (at most 10 000).
    pub ys: Vec<i32>,
    pub log: bool,
}

impl Bar {
    pub fn new() -> Bar {
        Bar {
            built: false,
            visible: false,
            y: 0,
            w: 0,
            h: 0,
            dpi: 96,
            items: Vec::new(),
            hot: None,
            down: None,
            checked: false,
            smooth: None,
            pages: String::new(),
            turns: [false; 2],
            pages_at: None,
            others: false,
            slide: None,
            buf: None,
            drawn: None,
            ys: Vec::new(),
            log: false,
        }
    }

    /// What the status bar has of pages. True: it is another than before, and the
    /// bar is to be laid out again (`fit`).
    pub fn say_pages(&mut self, pages: &str, turns: [bool; 2]) -> bool {
        if self.pages == pages && self.turns == turns {
            return false;
        }
        (self.pages, self.turns, self.others) = (pages.into(), turns, true);
        true
    }

    /// What the toolbar has of smoothing. True: it is another than before (`fit`).
    pub fn say_smooth(&mut self, smooth: Option<bool>) -> bool {
        let was = std::mem::replace(&mut self.smooth, smooth);
        self.others |= was.is_some() != smooth.is_some();
        was != smooth
    }

    /// The place of the pages in a bar with the items `items`, the last before them
    /// ending at `before`.
    fn place_pages(&self, before: i32, dpi: u32, font: &Font) -> Option<Rect> {
        let px = |n: f64| scaled(n, dpi);
        let exit = self.items[EXIT];
        let w = font.width(&self.pages) + 2 * px(chrome::PAGE_TURN_W) + px(chrome::BUTTON_PAD);
        let x = exit.x - px(chrome::STATUS_GAP) - w;
        (!self.pages.is_empty() && x > before).then_some(Rect { x, w, ..exit })
    }

    /// Lay the bar out for a window `w` wide at `dpi` (made the first time),
    /// and draw it when anything it shows changed. A hidden bar stays at `-h`.
    pub fn fit(&mut self, w: i32, dpi: u32, font: &Font) {
        let h = scaled(TOOLBAR_H, dpi);
        if !self.built || w != self.w || dpi != self.dpi || h != self.h || std::mem::take(&mut self.others) {
            let adv = |t: &str| font.width(t);
            self.items = bar_rects(w, dpi, &adv);
            let mut beside = self.items.clone();
            let exit = beside.split_off(EXIT)[0];
            let switch = chrome::switch_rect(&mut beside, exit.x, dpi, &adv);
            // (Where they are also while there is no switch: they don't move for it.)
            self.pages_at = self.place_pages(switch.x + switch.w, dpi, font);
            self.items.extend(self.pages_at.into_iter().flat_map(|r| chrome::page_turns(r, dpi)));
            if self.smooth.is_some() {
                self.items[..EXIT].copy_from_slice(&beside);
                self.items.resize(SMOOTHING_AT, Rect::default());
                self.items.push(switch);
            }
            if !self.visible {
                self.y = -h;
            } else if let Some(s) = self.slide.as_mut() {
                // A slide under way goes on to the new height's ends.
                s.to = if s.to < 0 { -h } else { 0 };
                s.from = s.from.max(-h);
            }
            self.y = self.y.max(-h);
            self.w = w;
            self.h = h;
            self.dpi = dpi;
            self.buf = BackBuffer::new(w, h);
            self.drawn = None;
            self.built = true;
        }
        self.draw(font);
    }

    /// The words entry `i` shows now.
    pub fn shown(&self, i: usize) -> Option<&'static str> {
        match i {
            SMOOTHING_AT => self.smooth.map(words::smoothing),
            _ => entry_shown(i),
        }
    }

    /// Draw the bar into its buffer when what it shows changed.
    pub fn draw(&mut self, font: &Font) {
        let key: Key = (self.w, self.dpi, [self.hot, self.down], self.checked, self.smooth, style::wanted().0);
        if self.drawn == Some(key) {
            return;
        }
        let all: Vec<(Option<&str>, bool)> = (0..self.items.len()).map(|i| (self.shown(i), leads(self.turns, i))).collect();
        let Some(buf) = self.buf.as_mut() else { return };
        let buf = &mut Strip(buf);
        let strip = Rect { x: 0, y: 0, w: self.w, h: self.h };
        buf.fill(strip, WINDOW);
        for (i, r) in self.items.iter().enumerate() {
            if entry_text(i).is_none() || r.w <= 0 {
                continue;
            }
            let on = match i {
                SMOOTHING_AT => self.smooth == Some(true),
                _ => self.checked && i != EXIT && words::tool(i).is_some_and(|t| t.checkable),
            };
            if on || self.down == Some(i) {
                buf.fill(chrome::clip(*r, strip), pressed());
            } else if self.hot == Some(i) {
                buf.fill(chrome::clip(*r, strip), BUTTON);
            }
        }
        if let Some(mut p) = Painter::new(buf, font) {
            for ((text, leads), r) in all.into_iter().zip(&self.items) {
                if let Some(text) = text.filter(|_| r.w > 0) {
                    let colour = if leads { TEXT } else { chrome::EMPTY_TEXT };
                    p.text(chrome::clip(*r, strip), text, colour, Align::Centre);
                }
            }
            if let Some(r) = self.pages_at {
                p.text(chrome::clip(r, strip), &self.pages, TEXT, Align::Centre);
            }
        }
        self.drawn = Some(key);
    }

    /// Down, or on its way down (`top_bar_down`).
    pub fn down(&self) -> bool {
        if !self.visible {
            return false;
        }
        match self.slide {
            Some(s) => s.to == 0,
            None => self.y == 0,
        }
    }

    pub fn sliding(&self) -> bool {
        self.slide.is_some()
    }

    /// The part of the client area the bar covers now; None when hidden.
    pub fn rect(&self) -> Option<Rect> {
        if !self.visible || self.y + self.h <= 0 {
            return None;
        }
        let top = self.y.max(0);
        Some(Rect { x: 0, y: top, w: self.w, h: self.y + self.h - top })
    }

    /// The whole band the bar may cover (0 to its height), for invalidation.
    pub fn band(&self) -> Rect {
        Rect { x: 0, y: 0, w: self.w, h: self.h }
    }

    /// The entry under client (x, y), a button (not a separator), while shown.
    pub fn at(&self, x: i32, y: i32) -> Option<usize> {
        let r = self.rect()?;
        if !(y >= r.y && y < r.y + r.h && x >= 0 && x < self.w) {
            return None;
        }
        let by = y - self.y;
        self.items
            .iter()
            .position(|r| x >= r.x && x < r.x + r.w && by >= r.y && by < r.y + r.h)
            .filter(|&i| entry_text(i).is_some() && leads(self.turns, i))
    }

    /// The entries' rectangles in client px while the bar is down and still
    /// (their tooltips), else none.
    pub fn tips(&self) -> Vec<Rect> {
        if !self.visible || self.slide.is_some() || self.y != 0 {
            return Vec::new();
        }
        (0..self.items.len()).map(|i| if entry_text(i).is_some() { self.items[i] } else { Rect::default() }).collect()
    }

    fn logged(&mut self) {
        if self.log && self.visible && self.ys.len() < 10_000 {
            self.ys.push(self.y);
        }
    }

    /// `_slide_top_bar(down)`: start a slide (or, with `jump`, go there at
    /// once). True when a slide was started (the caller runs its steps).
    pub fn slide(&mut self, down: bool, jump: bool, now: Instant) -> bool {
        let end = if down { 0 } else { -self.h };
        if down && !self.visible {
            self.y = -self.h;
            self.visible = true;
            if !jump {
                self.logged();
            }
        }
        if !self.visible {
            return false;
        }
        match self.slide {
            Some(s) if s.to == end => return false,
            None if self.y == end => return false,
            _ => {}
        }
        if jump {
            self.slide = None;
            self.y = end;
            self.ended();
            return false;
        }
        self.slide = Some(Slide { from: self.y, to: end, at: now });
        true
    }

    /// Bring a slide up to `now`. True when the bar moved (or hid).
    pub fn tick(&mut self, now: Instant) -> bool {
        let Some(s) = self.slide else { return false };
        let t = (now.duration_since(s.at).as_secs_f64() * 1e3 / SLIDE_MS).min(1.0);
        let before = (self.y, self.visible);
        if t >= 1.0 {
            self.slide = None;
            self.y = s.to;
            self.ended();
        } else {
            self.y = (s.from as f64 + (s.to - s.from) as f64 * t).round() as i32;
            if self.y != before.0 {
                self.logged();
            }
        }
        before != (self.y, self.visible)
    }

    /// A slide (or jump) ended at `y`: hidden when above the top (`finished`).
    fn ended(&mut self) {
        if self.y < 0 {
            self.visible = false;
            self.hot = None;
            self.down = None;
        } else {
            self.logged();
        }
    }

    /// End a slide at once, where it was going (Remote Desktop came on).
    pub fn finish(&mut self) -> bool {
        if self.slide.is_none() {
            return false;
        }
        self.tick(Instant::now() + std::time::Duration::from_secs(1))
    }

    /// Hidden at once (leaving full screen).
    pub fn hide(&mut self) {
        self.slide = None;
        self.visible = false;
        self.y = -self.h;
        self.hot = None;
        self.down = None;
    }

    /// The bar as shown now: its client rectangle and its pixels (BGRX, rows
    /// packed); None when hidden.
    pub fn overlay(&self) -> Option<(Rect, Vec<u8>)> {
        let r = self.rect()?;
        let buf = self.buf.as_ref()?;
        Some((r, buf.copy_rect(Rect { x: 0, y: r.y - self.y, w: r.w, h: r.h })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_exit_entry_is_where_the_toolbar_has_full_screen() {
        assert_eq!(TOOLBAR[EXIT].act, Some(Act::FullScreen));
        assert_eq!(TOOLBAR.len(), EXIT + 1);
        assert_eq!(entry_text(EXIT), Some("\u{2715}  Exit full screen"));
        assert_eq!(entry_shown(EXIT), Some("\u{2715}  Exit full screen"));
        assert_eq!(entry_tip(EXIT), "Leave full screen (Esc, F11)");
        assert_eq!(entry_text(0), Some("Open\u{2026}"));
        assert_eq!(entry_shown(0), Some("Open"));
        assert_eq!(entry_text(10), Some("Crop / export"));
        assert_eq!(entry_text(4), None);
        assert_eq!(entry_act(EXIT), None);
        let texts: Vec<&str> = (0..=EXIT).filter_map(entry_text).collect();
        assert!(!texts.contains(&"Full screen"));
        assert!(texts.last().unwrap().ends_with("Exit full screen"));
    }

    #[test]
    fn bar_rects_are_the_toolbars_then_the_exit_button_at_the_right() {
        let adv = |t: &str| t.chars().count() as i32 * 6;
        for (dpi, s) in [(96u32, 1.0f64), (144, 1.5)] {
            let w = (1920.0 * s) as i32;
            let r = bar_rects(w, dpi, &adv);
            let tb = chrome::toolbar_rects(Rect { x: 0, y: 0, w, h: scaled(TOOLBAR_H, dpi) }, dpi, &adv);
            assert_eq!(r[..EXIT], tb[..EXIT], "dpi {dpi}");
            let exit = r[EXIT];
            assert_eq!(exit.x + exit.w, w - (4.0 * s).round() as i32, "dpi {dpi}");
            assert_eq!((exit.y, exit.h), (tb[0].y, tb[0].h));
            assert!(exit.x > tb[EXIT - 1].x + tb[EXIT - 1].w);
        }
        // Too narrow: the exit button after Crop / export, not over it.
        let r = bar_rects(200, 96, &adv);
        assert!(r[EXIT].x > r[EXIT - 1].x + r[EXIT - 1].w);
    }

    /// The switch is between the others and the exit button, and moves none of them; its
    /// entry is the last one, and its words are drawn.
    #[test]
    fn the_switch_in_the_bar() {
        for (w, dpi, pages) in [(1920, 96, ""), (1920, 96, "Page 2 of 5"), (1366, 120, "Page 2 of 5"), (620, 96, ""), (1000, 192, ""), (3840, 192, "Page 2 of 5")] {
            let font = Font::new(dpi).expect("a font");
            let mut b = Bar::new();
            b.say_pages(pages, [true, false]);
            b.fit(w, dpi, &font);
            let (without, pages_at) = (b.items.clone(), b.pages_at);
            let whole = |b: &Bar| b.buf.as_ref().unwrap().copy_rect(Rect { x: 0, y: 0, w, h: b.h });
            let first = whole(&b);
            assert!(b.say_smooth(Some(true)) && !b.say_smooth(Some(true)));
            b.fit(w, dpi, &font);
            let on = whole(&b);
            let at = b.items[SMOOTHING_AT];
            assert_eq!((b.items.len(), b.pages_at), (SMOOTHING_AT + 1, pages_at), "{w} at {dpi}");
            assert_eq!(pages_at.is_some(), !pages.is_empty(), "{w} at {dpi}");
            let gone = (0..without.len()).filter(|&i| b.items[i] != without[i]).map(|i| assert_eq!(b.items[i].w, 0)).count();
            // (How wide the words are is the system's font's.)
            let more = without[EXIT].x - without[EXIT - 1].x - without[EXIT - 1].w - at.w - scaled(2.0, dpi);
            assert!((gone == 0) == (more >= 0) && (gone == 0 || w <= 1000), "{w} at {dpi}: {gone} gone, {more}");
            assert!(b.items[..SMOOTHING_AT].iter().all(|r| r.w == 0 || r.x + r.w <= at.x || at.x + at.w <= r.x), "{at:?} {:?}", b.items);
            assert!(at.x + at.w < b.items[EXIT].x && b.items[EXIT] == without[EXIT]);
            assert!(b.say_smooth(Some(false)));
            b.fit(w, dpi, &font);
            let off = whole(&b);
            assert!(b.items[SMOOTHING_AT] == at && on != off && on != first && off != first);
            (b.visible, b.y) = (true, 0);
            assert_eq!((b.at(at.x + 1, at.y + 1), entry_act(SMOOTHING_AT)), (Some(SMOOTHING_AT), Some(Act::Smoothing)));
            assert!(b.say_smooth(None));
            b.fit(w, dpi, &font);
            assert!(whole(&b) == first && b.items == without);
        }
    }

    fn bar() -> Bar {
        let mut b = Bar::new();
        b.built = true;
        b.h = 31;
        b.w = 900;
        b.y = -31;
        b.log = true;
        b
    }

    #[test]
    fn it_slides_down_and_up_in_140_ms() {
        let mut b = bar();
        let t0 = Instant::now();
        assert!(!b.down());
        assert!(b.slide(true, false, t0));
        assert!(b.visible && b.down() && b.y == -31);
        // Asking again while it goes there starts nothing.
        assert!(!b.slide(true, false, t0));
        b.tick(t0 + std::time::Duration::from_millis(70));
        assert!((-17..=-14).contains(&b.y), "{}", b.y);
        b.tick(t0 + std::time::Duration::from_millis(140));
        assert_eq!((b.y, b.visible, b.sliding()), (0, true, false));
        let t1 = t0 + std::time::Duration::from_millis(200);
        assert!(b.slide(false, false, t1));
        assert!(!b.down() && b.visible);
        b.tick(t1 + std::time::Duration::from_millis(140));
        assert_eq!((b.y, b.visible), (-31, false));
        assert!(b.ys.iter().any(|&y| y > -31 && y < 0), "{:?}", b.ys);
        assert_eq!(b.rect(), None);
    }

    #[test]
    fn it_jumps_under_remote_desktop() {
        let mut b = bar();
        assert!(!b.slide(true, true, Instant::now()));
        assert_eq!((b.y, b.visible, b.sliding()), (0, true, false));
        assert_eq!(b.rect(), Some(Rect { x: 0, y: 0, w: 900, h: 31 }));
        assert!(!b.slide(false, true, Instant::now()));
        assert_eq!((b.y, b.visible), (-31, false));
        assert_eq!(b.ys, vec![0], "shown only at 0");
    }

    #[test]
    fn a_slide_turned_back_starts_where_it_is() {
        let mut b = bar();
        let t0 = Instant::now();
        b.slide(true, false, t0);
        b.tick(t0 + std::time::Duration::from_millis(70));
        let mid = b.y;
        assert!(b.slide(false, false, t0 + std::time::Duration::from_millis(70)));
        b.tick(t0 + std::time::Duration::from_millis(70));
        assert_eq!(b.y, mid);
        assert!(b.finish());
        assert_eq!((b.y, b.visible), (-31, false));
    }
}
