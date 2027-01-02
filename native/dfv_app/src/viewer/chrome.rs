//! The toolbar and the status bar (PHASE3_DESIGN §6.5-6.7): their layout,
//! their texts and their drawing into the back buffer, and the tooltips
//! (comctl32's `TOOLTIPS_CLASS`, loaded and made on the first hover, §1.2).
//!
//! Layout, measured from the Python app (Qt 6, Fusion, Segoe UI 9 pt, 100%,
//! a 900 x 700 window; probes of 2026-12-12 and 2026-12-13), in logical px:
//! - Toolbar 31 high. Buttons from x = 4, at y = 4, 23 high, one px apart;
//!   a button is its shown text's advance + 14 wide (§6.5 said "+ 12,
//!   VERIFY": the probe gives 14 for every button, with Qt's `iconText()`,
//!   which drops the trailing `…` of `Open…` and `Save as…`); a separator is
//!   6 wide.
//!   Behind the last one, 6 and the gaps away, the switch for smoothing while the
//!   picture is enlarged (new, `switch_rect`).
//! - Status bar 29 high. Its items at y = 3, 24 high, from x = 2, 6 apart:
//!   the warning (when there is one; at least 40 wide, at most what leaves
//!   the message 40), the message (the rest, at least 40), the loading bar
//!   (140, when shown), the pixel label and the zoom label (each its text's
//!   advance, also when empty). They end 24 px from the right edge (Qt's
//!   size grip, not drawn here, §18), 1 px when the window is maximised
//!   (Qt hides the grip then).
//! At other DPIs the logical layout is scaled (`s` = dpi / 96) and rounded,
//! with the text advances taken in logical px as Qt does; no place in the
//! status bar comes out narrower than its words for that.

use super::render::{BackBuffer, Rect, WINDOW};
use super::text::{Align, Font};
use super::ui::strip::{Painter, Strip};
use super::words::{self, Act, PAGE_TURNS, SMOOTHING_AT, TOOLBAR};
#[cfg(windows)]
pub use tips::on_notify;
pub use tips::Tips;

/// WindowText (`dark_palette` 2954).
pub const TEXT: [u8; 3] = [225, 225, 230];
/// Button (2956): a button under the pointer.
pub const BUTTON: [u8; 3] = [52, 52, 57];
/// Highlight (2958): the loading bar's chunk; pressed and checked buttons at 40%.
pub const HIGHLIGHT: [u8; 3] = [64, 120, 220];
/// Base (2955): the loading bar's track.
pub const BASE: [u8; 3] = [26, 26, 29];
/// `AMBER` (70): the warning.
pub const AMBER: [u8; 3] = [0xe3, 0xb3, 0x41];
/// The RAW preview's chip (§12b): its face and its 1 logical px border.
pub const CHIP_FACE: [u8; 3] = [52, 52, 57];
pub const CHIP_BORDER: [u8; 3] = [90, 90, 96];
/// Logical px of room each side of the chip's text.
const CHIP_PAD: f64 = 6.0;
/// The empty canvas's text (596).
pub const EMPTY_TEXT: [u8; 3] = [120, 120, 128];

/// Highlight at 40% over the bar's colour: a pressed or checked button.
pub fn pressed() -> [u8; 3] {
    let mix = |a: u8, b: u8| ((a as f64) * 0.6 + (b as f64) * 0.4).round() as u8;
    [mix(WINDOW[0], HIGHLIGHT[0]), mix(WINDOW[1], HIGHLIGHT[1]), mix(WINDOW[2], HIGHLIGHT[2])]
}

// ------------------------------------------------------------------ layout (pure)

/// Logical px, measured at 100% (§6.5).
pub const BUTTON_X0: f64 = 4.0;
pub const BUTTON_Y: f64 = 4.0;
pub const BUTTON_H: f64 = 23.0;
pub const BUTTON_PAD: f64 = 14.0;
pub const BUTTON_GAP: f64 = 1.0;
pub const SEPARATOR_W: f64 = 6.0;
pub const STATUS_X0: f64 = 2.0;
pub const STATUS_Y: f64 = 3.0;
pub const STATUS_ITEM_H: f64 = 24.0;
pub const STATUS_GAP: f64 = 6.0;
pub const STATUS_RIGHT: f64 = 24.0;
pub const STATUS_RIGHT_MAXIMISED: f64 = 1.0;
pub const TEXT_MIN: f64 = 40.0;
pub const LOAD_BAR_W: f64 = 140.0;
/// The arrows beside the count of pages: as wide as the toolbar's.
pub const PAGE_TURN_W: f64 = 20.0;
/// The busy bar: a chunk this share of the track, moved this far a tick.
const BUSY_CHUNK: f64 = 0.25;
const BUSY_STEP: f64 = 4.0;

fn s_of(dpi: u32) -> f64 {
    dpi as f64 / 96.0
}

/// A logical span `a..b` in device px: both ends rounded, so neighbours meet.
pub fn span(a: f64, b: f64, s: f64) -> (i32, i32) {
    let (x0, x1) = ((a * s).round() as i32, (b * s).round() as i32);
    (x0, x1 - x0)
}

/// A device advance in logical px, as Qt's integer `horizontalAdvance`.
pub fn logical(device: i32, s: f64) -> f64 {
    (device as f64 / s).round()
}

/// The toolbar's item rectangles (client px), one per `TOOLBAR` item.
/// `advance`: a text's advance in device px.
pub fn toolbar_rects(toolbar: Rect, dpi: u32, advance: &dyn Fn(&str) -> i32) -> Vec<Rect> {
    let s = s_of(dpi);
    let (y, h) = span(BUTTON_Y, BUTTON_Y + BUTTON_H, s);
    let mut x = BUTTON_X0;
    TOOLBAR
        .iter()
        .map(|t| {
            let w = match t.text {
                Some(text) => logical(advance(words::shown(text)), s) + BUTTON_PAD,
                None => SEPARATOR_W,
            };
            let (dx, dw) = span(x, x + w, s);
            x += w + BUTTON_GAP;
            Rect { x: toolbar.x + dx, y: toolbar.y + y, w: dw, h }
        })
        .collect()
}

/// The place of the switch for smoothing (`words::SMOOTHING`) behind the last of
/// `items`, before `end`: none of them moves for it. Where there is no room it is at the
/// end, over as many as it needs, which are left out then; but not over the zoom buttons,
/// which are clicked again and again: then it is at the beginning. As wide as the longer
/// of its words, so that it stays as it is when they change.
pub fn switch_rect(items: &mut [Rect], end: i32, dpi: u32, advance: &dyn Fn(&str) -> i32) -> Rect {
    let s = s_of(dpi);
    let px = |n: f64| (n * s).round() as i32;
    let wide = advance(words::smoothing(true)).max(advance(words::smoothing(false)));
    let w = px(logical(wide, s) + BUTTON_PAD).max(wide);
    let right = |r: &Rect| r.x + r.w;
    let (Some(first), Some(last)) = (items.first().copied(), items.last().copied()) else { return Rect::default() };
    let zoom = TOOLBAR.iter().position(|t| t.act == Some(Act::ZoomIn)).and_then(|i| items.get(i)).map_or(0, right);
    let x = (right(&last) + px(SEPARATOR_W + 2.0 * BUTTON_GAP)).min(end - px(2.0) - w);
    let at = Rect { x: if x > zoom { x } else { first.x }, w, ..first };
    for r in items.iter_mut().filter(|r| r.x < right(&at) && at.x < right(r)) {
        *r = Rect::default();
    }
    at
}

/// The status bar's item rectangles (client px).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StatusRects {
    pub warn: Option<Rect>,
    pub msg: Rect,
    pub bar: Option<Rect>,
    pub pages: Option<Rect>,
    pub pixel: Rect,
    pub zoom: Rect,
}

/// What the status bar's layout depends on, device px.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StatusWidths {
    /// The warning's advance; None when there is no warning.
    pub warn: Option<i32>,
    pub bar: bool,
    /// The count of pages; None for a file with a single picture.
    pub pages: Option<i32>,
    pub pixel: i32,
    pub zoom: i32,
}

pub fn status_rects(strip: Rect, dpi: u32, maximised: bool, w: StatusWidths) -> StatusRects {
    let s = s_of(dpi);
    let (y, h) = span(STATUS_Y, STATUS_Y + STATUS_ITEM_H, s);
    let width = strip.w as f64 / s;
    let right = width - if maximised { STATUS_RIGHT_MAXIMISED } else { STATUS_RIGHT };
    let (pixel, zoom) = (logical(w.pixel, s), logical(w.zoom, s));
    let pages = w.pages.map(|a| logical(a, s));
    let bar = if w.bar { LOAD_BAR_W } else { 0.0 };
    let n = 3 + w.warn.is_some() as usize + w.bar as usize + w.pages.is_some() as usize;
    let room = (right - STATUS_X0 - STATUS_GAP * (n - 1) as f64 - bar - pages.unwrap_or(0.0) - pixel - zoom).max(0.0);
    let most = (room - TEXT_MIN).max(TEXT_MIN);
    let warn = w.warn.map(|a| logical(a, s).max(TEXT_MIN).min(most));
    let msg = (room - warn.unwrap_or(0.0)).max(TEXT_MIN);
    let rect = |a: f64, b: f64| {
        let (x, w) = span(a, b, s);
        Rect { x: strip.x + x, y: strip.y + y, w, h }
    };
    let mut x = STATUS_X0;
    let mut next = |w: f64| {
        let r = rect(x, x + w);
        x += w + STATUS_GAP;
        r
    };
    let warn = warn.map(&mut next);
    let msg = next(msg);
    let bar = w.bar.then(|| next(LOAD_BAR_W));
    let pages = pages.map(&mut next);
    let pixel = next(pixel);
    let zoom = next(zoom);
    // By way of logical px a place can come out a pixel or two narrower than
    // its words, which would be cut then: the gap beside it has that room.
    let whole = |r: Rect, words: i32| Rect { w: r.w.max(words), ..r };
    let warn = warn.zip(w.warn).map(|(r, a)| if logical(a, s) <= most { whole(r, a) } else { r });
    let pages = pages.zip(w.pages).map(|(r, a)| whole(r, a));
    StatusRects { warn, msg, bar, pages, pixel: whole(pixel, w.pixel), zoom: whole(zoom, w.zoom) }
}

/// The arrows at both ends of the place of "Page 2 of 5".
pub fn page_turns(pages: Rect, dpi: u32) -> [Rect; 2] {
    let w = ((PAGE_TURN_W * s_of(dpi)).round() as i32).min(pages.w / 2);
    [Rect { w, ..pages }, Rect { x: pages.x + pages.w - w, w, ..pages }]
}

// ------------------------------------------------------------------ the state

/// The loading bar (`load_bar`: range 0-100, or 0-0 for busy).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LoadBar {
    pub visible: bool,
    pub busy: bool,
    /// 0 to 100 (`int(progress * 100)`).
    pub value: u32,
    /// The busy chunk's place, in steps.
    pub phase: u32,
    /// Busy but standing still, the chunk in the middle (Remote Desktop, §12a).
    pub still: bool,
}

/// What the strips show.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Texts {
    pub warn: String,
    /// The warning's slot holds the RAW preview's chip (`warn` is its text).
    pub chip: bool,
    pub msg: String,
    /// "Page 2 of 5"; empty for a file with a single picture.
    pub pages: String,
    /// Whether there is a page before it, and one after it.
    pub turns: [bool; 2],
    pub pixel: String,
    pub zoom: String,
    pub bar: LoadBar,
    /// The button under the pointer, and the one held down (`words::tool`).
    pub hot: Option<usize>,
    pub down: Option<usize>,
    /// The checkable button's state (Crop / export).
    pub checked: bool,
    /// Whether the picture is smoothed; None: it isn't enlarged, there is no switch.
    pub smooth: Option<bool>,
}

/// The toolbar and the status bar: their texts, layout and font.
pub struct Chrome {
    /// None until the first frame is up (§3.2: no font before it).
    pub font: Option<Font>,
    pub texts: Texts,
    pub buttons: Vec<Rect>,
    /// The switch for smoothing; empty while there is none.
    pub switch: Rect,
    pub status: StatusRects,
    /// The warning and the message as drawn (cut with `…` to their rectangles).
    pub warn_shown: String,
    pub msg_shown: String,
    pub maximised: bool,
    /// What each strip showed when last drawn (to draw only what changed).
    drawn_toolbar: Option<ToolbarKey>,
    drawn_status: Option<StatusKey>,
    pub tips: Option<Tips>,
    /// The arrows over the canvas while shown (their tooltips), else empty.
    pub arrow_tips: [Rect; 2],
    /// Full screen (§6.8): the toolbar and the status bar are not shown
    /// (not laid out, not drawn, no tooltips).
    pub hidden: bool,
    /// The full-screen bar's entries (client px) while it is down, else
    /// empty: their tooltips (`fullscreen::Bar::tips`).
    pub bar_tips: Vec<Rect>,
}

type ToolbarKey = ([Option<usize>; 2], bool, Option<bool>, Vec<Rect>, [Rect; 2]);
type StatusKey = ([String; 5], LoadBar, StatusRects, Rect, [bool; 2], [Option<usize>; 2]);

/// Which strips changed when the chrome was brought up to date.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Changed {
    pub toolbar: bool,
    pub status: bool,
}

impl Chrome {
    pub fn new() -> Chrome {
        Chrome {
            font: None,
            texts: Texts { msg: words::VIEW_HINT.into(), ..Default::default() },
            buttons: Vec::new(),
            switch: Rect::default(),
            status: StatusRects::default(),
            warn_shown: String::new(),
            msg_shown: String::new(),
            maximised: false,
            drawn_toolbar: None,
            drawn_status: None,
            tips: None,
            arrow_tips: [Rect::default(); 2],
            hidden: false,
            bar_tips: Vec::new(),
        }
    }

    /// Make the font (again, when the DPI changed). False when there is none.
    pub fn ensure_font(&mut self, dpi: u32) -> bool {
        if self.font.as_ref().is_some_and(|f| f.dpi == dpi && f.is_current()) {
            return true;
        }
        self.font = Font::new(dpi);
        self.drawn_toolbar = None;
        self.drawn_status = None;
        self.font.is_some()
    }

    /// Lay the strips out for `toolbar` and `status` at the font's DPI.
    fn lay_out(&mut self, toolbar: Rect, status: Rect) {
        let Some(font) = &self.font else { return };
        let adv = |t: &str| font.width(t);
        self.buttons = toolbar_rects(toolbar, font.dpi, &adv);
        let t = &self.texts;
        self.switch = match t.smooth {
            Some(_) => switch_rect(&mut self.buttons, toolbar.x + toolbar.w, font.dpi, &adv),
            None => Rect::default(),
        };
        let widths = StatusWidths {
            warn: (!t.warn.is_empty()).then(|| {
                let pad = if t.chip { (2.0 * CHIP_PAD * s_of(font.dpi)).round() as i32 } else { 0 };
                font.width(&t.warn) + pad
            }),
            bar: t.bar.visible,
            pages: (!t.pages.is_empty()).then(|| font.width(&t.pages) + ((2.0 * PAGE_TURN_W + STATUS_GAP) * s_of(font.dpi)).round() as i32),
            pixel: font.width(&t.pixel),
            zoom: font.width(&t.zoom),
        };
        self.status = status_rects(status, font.dpi, self.maximised, widths);
        self.warn_shown = self.status.warn.map_or_else(String::new, |r| font.elided(&t.warn, r.w));
        self.msg_shown = font.elided(&t.msg, self.status.msg.w);
    }

    /// Lay out and draw what changed since the last draw into `buf`.
    /// `force`: both strips (a new buffer).
    pub fn update(&mut self, buf: &mut BackBuffer, toolbar: Rect, status: Rect, force: bool) -> Changed {
        if self.font.is_none() {
            return Changed::default();
        }
        if self.hidden {
            // Nothing of either strip is shown: no buttons to hover or click,
            // no tooltips over the canvas; both drawn anew when shown again.
            let had = !self.buttons.is_empty() || self.status != StatusRects::default();
            self.buttons.clear();
            self.switch = Rect::default();
            self.status = StatusRects::default();
            self.drawn_toolbar = None;
            self.drawn_status = None;
            if had {
                if let Some(tips) = &self.tips {
                    tips.update(self);
                }
            }
            return Changed::default();
        }
        self.lay_out(toolbar, status);
        let t = &self.texts;
        let of_pages = |i: &usize| (TOOLBAR.len()..SMOOTHING_AT).contains(i);
        let of_toolbar = |i: &usize| !of_pages(i);
        let tb: ToolbarKey = ([t.hot, t.down].map(|i| i.filter(of_toolbar)), t.checked, t.smooth, self.buttons.clone(), [self.switch, toolbar]);
        let words = [format!("{}{}", t.chip as u8, t.warn), t.msg.clone(), t.pages.clone(), t.pixel.clone(), t.zoom.clone()];
        let st: StatusKey = (words, t.bar, self.status, status, t.turns, [t.hot, t.down].map(|i| i.filter(of_pages)));
        let changed = Changed {
            toolbar: force || self.drawn_toolbar.as_ref() != Some(&tb),
            status: force || self.drawn_status.as_ref() != Some(&st),
        };
        if changed.toolbar {
            self.draw_toolbar(buf, toolbar);
            self.drawn_toolbar = Some(tb);
        }
        if changed.status {
            self.draw_status(buf, status);
            self.drawn_status = Some(st);
        }
        if let Some(tips) = &self.tips {
            if changed.toolbar || changed.status {
                tips.update(self);
            }
        }
        changed
    }

    fn draw_toolbar(&self, buf: &mut BackBuffer, strip: Rect) {
        let Some(font) = &self.font else { return };
        let buf = &mut Strip(buf);
        buf.fill(strip, WINDOW);
        // (A button there is no room for beside the switch is empty.)
        let shown = self.buttons.iter().enumerate().filter(|(i, r)| r.w > 0 && TOOLBAR[*i].text.is_some());
        let t = &self.texts;
        let switch = t.smooth.map(|on| (SMOOTHING_AT, self.switch, on, words::smoothing(on)));
        let all = shown.map(|(i, r)| (i, *r, TOOLBAR[i].checkable && t.checked, words::shown(TOOLBAR[i].text.unwrap_or("")))).chain(switch);
        for (i, r, on, _) in all.clone() {
            if on || t.down == Some(i) {
                buf.fill(clip(r, strip), pressed());
            } else if t.hot == Some(i) {
                buf.fill(clip(r, strip), BUTTON);
            }
        }
        let Some(mut p) = Painter::new(buf, font) else { return };
        for (_, r, _, words) in all {
            p.text(clip(r, strip), words, TEXT, Align::Centre);
        }
    }

    fn draw_status(&self, buf: &mut BackBuffer, strip: Rect) {
        let Some(font) = &self.font else { return };
        let buf = &mut Strip(buf);
        buf.fill(strip, WINDOW);
        let t = &self.texts;
        if let (Some(r), true) = (self.status.bar, t.bar.visible) {
            let r = clip(r, strip);
            buf.fill(r, BASE);
            if t.bar.busy && t.bar.still {
                let chunk = ((r.w as f64) * BUSY_CHUNK).round() as i32;
                buf.fill(Rect { x: r.x + (r.w - chunk) / 2, y: r.y, w: chunk, h: r.h }, HIGHLIGHT);
            } else if t.bar.busy {
                let chunk = ((r.w as f64) * BUSY_CHUNK).round() as i32;
                let step = (BUSY_STEP * s_of(font.dpi)).round().max(1.0) as i64;
                let travel = (r.w + chunk).max(1) as i64;
                let x = (t.bar.phase as i64 * step) % travel - chunk as i64;
                let (x0, x1) = ((r.x as i64 + x).max(r.x as i64), (r.x as i64 + x + chunk as i64).min((r.x + r.w) as i64));
                if x1 > x0 {
                    buf.fill(Rect { x: x0 as i32, y: r.y, w: (x1 - x0) as i32, h: r.h }, HIGHLIGHT);
                }
            } else {
                let w = (r.w as i64 * t.bar.value.min(100) as i64 / 100) as i32;
                buf.fill(Rect { w, ..r }, HIGHLIGHT);
            }
        }
        if let (Some(r), true) = (self.status.warn, t.chip) {
            // The chip: its face inside a 1 logical px border.
            let r = clip(r, strip);
            let b = s_of(font.dpi).round().max(1.0) as i32;
            buf.fill(r, CHIP_BORDER);
            buf.fill(Rect { x: r.x + b, y: r.y + b, w: (r.w - 2 * b).max(0), h: (r.h - 2 * b).max(0) }, CHIP_FACE);
        }
        let turns = self.status.pages.map(|r| page_turns(r, font.dpi));
        for (i, r) in turns.iter().flatten().enumerate() {
            let on = |at: Option<usize>| at == Some(TOOLBAR.len() + i);
            if on(t.down) {
                buf.fill(clip(*r, strip), pressed());
            } else if on(t.hot) {
                buf.fill(clip(*r, strip), BUTTON);
            }
        }
        let Some(mut p) = Painter::new(buf, font) else { return };
        if let Some(r) = self.status.warn {
            if t.chip {
                p.text(clip(r, strip), &self.warn_shown, TEXT, Align::Centre);
            } else {
                p.text(clip(r, strip), &self.warn_shown, AMBER, Align::Left);
            }
        }
        p.text(clip(self.status.msg, strip), &self.msg_shown, TEXT, Align::Left);
        if let (Some(r), Some(turns)) = (self.status.pages, turns) {
            p.text(clip(Rect { x: r.x + turns[0].w, w: r.w - 2 * turns[0].w, ..r }, strip), &t.pages, TEXT, Align::Centre);
            for (i, r) in turns.iter().enumerate() {
                p.text(clip(*r, strip), PAGE_TURNS[i].text.unwrap_or(""), if t.turns[i] { TEXT } else { EMPTY_TEXT }, Align::Centre);
            }
        }
        p.text(clip(self.status.pixel, strip), &t.pixel, TEXT, Align::Left);
        p.text(clip(self.status.zoom, strip), &t.zoom, TEXT, Align::Left);
    }

    /// The toolbar item under client (x, y), a button (not a separator) or the switch; or an
    /// arrow beside the count of pages, if it leads anywhere (`words::tool`).
    pub fn button_at(&self, x: i32, y: i32) -> Option<usize> {
        let inside = |r: &Rect| x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h;
        let turn = || (0..2).find(|&i| self.texts.turns[i] && self.turns().is_some_and(|t| inside(&t[i])));
        let there = self.buttons.iter().position(inside).filter(|&i| TOOLBAR[i].text.is_some());
        let switch = || inside(&self.switch).then_some(SMOOTHING_AT);
        there.or_else(switch).or_else(|| turn().map(|i| TOOLBAR.len() + i))
    }

    /// The arrows beside the count of pages, while it is shown.
    pub fn turns(&self) -> Option<[Rect; 2]> {
        Some(page_turns(self.status.pages?, self.font.as_ref()?.dpi))
    }

    /// Whether client (x, y) is over something with a tooltip.
    pub fn has_tip_at(&self, x: i32, y: i32) -> bool {
        let inside = |r: &Rect| x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h;
        self.button_at(x, y).is_some()
            || self.status.warn.as_ref().is_some_and(inside)
            || (!self.hidden && inside(&self.status.msg))
            || self.bar_tips.iter().any(|r| r.w > 0 && inside(r))
            || self.arrow_tips.iter().any(|r| r.w > 0 && inside(r))
    }
}

/// `r` cut to `bound`.
pub fn clip(r: Rect, bound: Rect) -> Rect {
    let (x0, y0) = (r.x.max(bound.x), r.y.max(bound.y));
    let (x1, y1) = (r.x.saturating_add(r.w).min(bound.x + bound.w), r.y.saturating_add(r.h).min(bound.y + bound.h));
    Rect { x: x0, y: y0, w: (x1 - x0).max(0), h: (y1 - y0).max(0) }
}

// ------------------------------------------------------------------ tooltips

/// Tool ids: `words::tool` i is i + 1; the warning and the message these.
pub const TIP_WARN: usize = 100;
pub const TIP_MSG: usize = 101;
/// The previous and next arrows over the canvas (§6.4).
pub const TIP_PREV: usize = 102;
pub const TIP_NEXT: usize = 103;
/// The full-screen bar's entry i is TIP_BAR + i (§6.8).
pub const TIP_BAR: usize = 200;

/// The text of tool `id` (as the tooltip shows it).
pub fn tip_text(chrome: &Chrome, id: usize) -> String {
    match id {
        TIP_WARN if chrome.texts.chip => words::RAW_CHIP_TIP.to_string(),
        TIP_WARN => chrome.texts.warn.clone(),
        TIP_MSG => chrome.texts.msg.clone(),
        TIP_PREV => words::ARROW_PREV_TIP.to_string(),
        TIP_NEXT => words::ARROW_NEXT_TIP.to_string(),
        i if i >= TIP_BAR => super::fullscreen::entry_tip(i - TIP_BAR).to_string(),
        i => words::tool(i.wrapping_sub(1)).map_or_else(String::new, |t| t.tip.to_string()),
    }
}

/// The tools there are.
pub fn tip_ids() -> Vec<usize> {
    let all = SMOOTHING_AT + 1;
    (1..=all)
        .filter(|&i| words::tool(i - 1).is_some_and(|t| t.text.is_some()))
        .chain([TIP_WARN, TIP_MSG, TIP_PREV, TIP_NEXT])
        .chain((0..all).filter(|&i| super::fullscreen::entry_text(i).is_some()).map(|i| TIP_BAR + i))
        .collect()
}

/// Where tool `id` is now.
pub fn tip_rect(chrome: &Chrome, id: usize) -> Rect {
    match id {
        TIP_WARN => chrome.status.warn.unwrap_or_default(),
        TIP_MSG => chrome.status.msg,
        TIP_PREV => chrome.arrow_tips[0],
        TIP_NEXT => chrome.arrow_tips[1],
        i if i >= TIP_BAR => chrome.bar_tips.get(i - TIP_BAR).copied().unwrap_or_default(),
        i if i == SMOOTHING_AT + 1 => chrome.switch,
        i if i > TOOLBAR.len() => chrome.turns().map_or(Rect::default(), |t| t[i - 1 - TOOLBAR.len()]),
        i => chrome.buttons.get(i - 1).copied().unwrap_or_default(),
    }
}

/// No tooltips where the system has none to give: `Win::tips` makes none.
#[cfg(not(windows))]
mod tips {
    pub struct Tips {}

    impl Tips {
        pub fn update(&self, _: &super::Chrome) {}
    }
}

/// The tooltips of comctl32, which is loaded for the first of them.
#[cfg(windows)]
mod tips {
    use std::cell::RefCell;

    use windows::core::PWSTR;
    use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
    use windows::Win32::UI::Controls::{
        INITCOMMONCONTROLSEX, ICC_BAR_CLASSES, NMHDR, NMTTDISPINFOW, TOOLTIPS_CLASSW, TTF_SUBCLASS, TTM_ADDTOOLW,
        TTM_NEWTOOLRECTW, TTN_GETDISPINFOW, TTS_ALWAYSTIP, TTS_NOPREFIX, TTTOOLINFOW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, SendMessageW, SetWindowPos, CW_USEDEFAULT, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE,
        SWP_NOSIZE, WINDOW_STYLE, WS_EX_TOPMOST, WS_POPUP,
    };

    use super::{tip_ids, tip_rect, tip_text, Chrome, Rect};
    use crate::viewer::lazy::COMCTL32;
    use crate::viewer::startup;

    thread_local! {
        /// Each tool's text, NUL-terminated, for `TTN_GETDISPINFOW` (kept apart
        /// from the window's state: the tooltip may ask while a handler runs).
        static TIP_TEXT: RefCell<Vec<(usize, Vec<u16>)>> = const { RefCell::new(Vec::new()) };
    }

    /// The tooltip window (one, with a tool per button, the warning and the message).
    pub struct Tips {
        pub hwnd: HWND,
        owner: HWND,
        ids: Vec<usize>,
    }

    /// `TTTOOLINFOW` without `lpReserved`: the size comctl32 5.8 (no manifest) takes.
    const TOOLINFO_SIZE: u32 = std::mem::offset_of!(TTTOOLINFOW, lpReserved) as u32;
    /// `LPSTR_TEXTCALLBACKW`.
    const TEXT_CALLBACK: PWSTR = PWSTR(-1isize as *mut u16);

    impl Tips {
        /// Load comctl32 and make the tooltip window (the first hover, §6.5).
        pub fn create(owner: HWND, chrome: &Chrome) -> Option<Tips> {
            type InitCommonControlsEx = unsafe extern "system" fn(*const INITCOMMONCONTROLSEX) -> i32;
            let init = COMCTL32.proc(b"InitCommonControlsEx\0")?;
            // SAFETY: the documented signature of InitCommonControlsEx.
            let init: InitCommonControlsEx = unsafe { std::mem::transmute(init) };
            let icc = INITCOMMONCONTROLSEX { dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32, dwICC: ICC_BAR_CLASSES };
            // SAFETY: a filled-in INITCOMMONCONTROLSEX.
            unsafe { init(&icc) };
            // SAFETY: the class comctl32 registered; our window as owner.
            let hwnd = unsafe {
                CreateWindowExW(
                    WS_EX_TOPMOST,
                    TOOLTIPS_CLASSW,
                    None,
                    WS_POPUP | WINDOW_STYLE(TTS_ALWAYSTIP | TTS_NOPREFIX),
                    CW_USEDEFAULT,
                    CW_USEDEFAULT,
                    CW_USEDEFAULT,
                    CW_USEDEFAULT,
                    Some(owner),
                    None,
                    Some(startup::instance()),
                    None,
                )
            }
            .ok()?;
            // SAFETY: the tooltip window just made.
            unsafe {
                let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
            let tips = Tips { hwnd, owner, ids: tip_ids() };
            for &id in &tips.ids {
                let mut ti = tips.info(id, tip_rect(chrome, id));
                // SAFETY: a TTTOOLINFOW of the size given, alive for the call.
                unsafe { SendMessageW(hwnd, TTM_ADDTOOLW, Some(WPARAM(0)), Some(LPARAM(&mut ti as *mut _ as isize))) };
            }
            tips.update(chrome);
            Some(tips)
        }

        fn info(&self, id: usize, r: Rect) -> TTTOOLINFOW {
            TTTOOLINFOW {
                cbSize: TOOLINFO_SIZE,
                uFlags: TTF_SUBCLASS,
                hwnd: self.owner,
                uId: id,
                rect: RECT { left: r.x, top: r.y, right: r.x + r.w, bottom: r.y + r.h },
                lpszText: TEXT_CALLBACK,
                ..Default::default()
            }
        }

        /// The tools' rectangles and texts as the chrome has them now.
        pub fn update(&self, chrome: &Chrome) {
            for &id in &self.ids {
                let mut ti = self.info(id, tip_rect(chrome, id));
                // SAFETY: as in create.
                unsafe { SendMessageW(self.hwnd, TTM_NEWTOOLRECTW, Some(WPARAM(0)), Some(LPARAM(&mut ti as *mut _ as isize))) };
            }
            TIP_TEXT.with(|t| {
                *t.borrow_mut() = self.ids.iter().map(|&id| (id, tip_text(chrome, id).encode_utf16().chain(Some(0)).collect())).collect();
            });
        }
    }

    /// `WM_NOTIFY` from the tooltip: `TTN_GETDISPINFOW` is answered with the
    /// tool's text. True when handled.
    ///
    /// # Safety
    /// `lp` must be the lParam of a `WM_NOTIFY` (an `NMHDR`, and for
    /// `TTN_GETDISPINFOW` an `NMTTDISPINFOW`).
    pub unsafe fn on_notify(lp: LPARAM) -> bool {
        // SAFETY: the caller's promise.
        let hdr = unsafe { &*(lp.0 as *const NMHDR) };
        if hdr.code != TTN_GETDISPINFOW {
            return false;
        }
        // SAFETY: TTN_GETDISPINFOW carries an NMTTDISPINFOW.
        let info = unsafe { &mut *(lp.0 as *mut NMTTDISPINFOW) };
        TIP_TEXT.with(|t| {
            let t = t.borrow();
            if let Some((_, text)) = t.iter().find(|(id, _)| *id == hdr.idFrom) {
                // The text lives in TIP_TEXT until the next update.
                info.lpszText = PWSTR(text.as_ptr() as *mut u16);
            } else {
                info.szText[0] = 0;
                info.lpszText = PWSTR(info.szText.as_mut_ptr());
            }
        });
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Python app's toolbar at 100% (§6.5): (x, w) of each item, y 4, h 23.
    const MEASURED: [(i32, i32); 12] =
        [(4, 43), (48, 52), (101, 20), (122, 20), (143, 6), (150, 27), (178, 42), (221, 22), (244, 22), (267, 6), (274, 84), (359, 70)];

    #[cfg(windows)]
    #[test]
    fn toolbar_at_96_dpi_with_gdi_equals_the_measured_table() {
        let f = Font::new(96).expect("Segoe UI");
        let rects = toolbar_rects(Rect { x: 0, y: 0, w: 900, h: 31 }, 96, &|t| f.width(t));
        for (i, (r, (x, w))) in rects.iter().zip(MEASURED).enumerate() {
            println!("toolbar {:?}: {:?} (measured x {x} w {w})", TOOLBAR[i].text, r);
            assert!((r.x - x).abs() <= 2 && (r.w - w).abs() <= 2 && (r.y - 4).abs() <= 2 && (r.h - 23).abs() <= 2, "{i}: {r:?} vs ({x}, {w})");
        }
        // In fact equal.
        assert_eq!(rects.iter().map(|r| (r.x, r.w)).collect::<Vec<_>>(), MEASURED.to_vec());
    }

    /// The Qt advances of the probe (deep_field_viewer's own font, 100%).
    fn qt_advance(t: &str) -> i32 {
        match t {
            "Open" => 29,
            "Save as" => 38,
            "\u{25c0}" | "\u{25b6}" => 6,
            "Fit" => 13,
            "100%" => 28,
            "\u{2212}" | "+" => 8,
            "Crop / export" => 70,
            "Full screen" => 56,
            other => panic!("{other}"),
        }
    }

    #[test]
    fn layout_rectangles_by_dpi() {
        for (dpi, s) in [(96u32, 1.0f64), (120, 1.25), (144, 1.5), (192, 2.0)] {
            let tb = Rect { x: 0, y: 0, w: 1800, h: (31.0 * s).round() as i32 };
            // Advances that scale with the font (device px).
            let adv = |t: &str| (qt_advance(t) as f64 * s).round() as i32;
            let r = toolbar_rects(tb, dpi, &adv);
            for (i, (x, w)) in MEASURED.iter().enumerate() {
                let (ex, ew) = ((*x as f64 * s).round() as i32, ((*x + *w) as f64 * s).round() as i32 - (*x as f64 * s).round() as i32);
                assert_eq!((r[i].x, r[i].w), (ex, ew), "dpi {dpi} item {i}");
                assert_eq!((r[i].y, r[i].h), ((4.0 * s).round() as i32, (27.0 * s).round() as i32 - (4.0 * s).round() as i32));
            }
            // Neighbours one logical px apart, never overlapping.
            for p in r.windows(2) {
                assert!(p[1].x >= p[0].x + p[0].w, "dpi {dpi}");
            }
        }
    }

    /// Beside the switch every button is where it was, or, in a window too narrow for
    /// both, not there; the zoom buttons always are.
    #[test]
    fn no_button_moves_for_the_switch() {
        // (Much as the words are: the switch is the longest but for none.)
        for (dpi, s) in [(96u32, 1.0f64), (120, 1.25), (144, 1.5), (192, 2.0), (288, 3.0)] {
            let adv = |t: &str| (if t.starts_with("Smoothing") { t.len() as i32 * 6 } else { qt_advance(t) } as f64 * s).round() as i32;
            let wide = (14.0 * 6.0 * s).round() as i32;
            let mut seen = [0; 3];
            for w in (100..900).map(|w| (w as f64 * s) as i32) {
                let tb = Rect { x: 0, y: 0, w, h: (31.0 * s) as i32 };
                let alone = toolbar_rects(tb, dpi, &adv);
                let mut beside = alone.clone();
                let at = switch_rect(&mut beside, w, dpi, &adv);
                assert!(at.w >= wide && (at.y, at.h) == (alone[0].y, alone[0].h));
                let gone: Vec<usize> = (0..12).filter(|&i| beside[i] != alone[i]).collect();
                assert!(gone.iter().all(|&i| beside[i].w == 0), "{gone:?}");
                assert!(beside.iter().all(|r| r.w == 0 || r.x + r.w <= at.x || at.x + at.w <= r.x), "{w} at {dpi}: {at:?} {beside:?}");
                assert!((5..9).all(|i| beside[i].w > 0), "{w} at {dpi}: {gone:?}");
                let ends = (at.x + at.w) as f64 / s;
                match gone.first() {
                    None => seen[0] += 1,
                    Some(0) => seen[1] += 1,
                    Some(_) => seen[2] += 1,
                }
                // All of it is in the window; and it takes no more than it needs.
                assert!(ends <= w as f64 / s - 1.0 || w as f64 <= 110.0 * s, "{w} at {dpi}: {at:?}");
                let more = (w - alone[11].x - alone[11].w - at.w) as f64 - 2.0 * s;
                assert!(gone.is_empty() == (more >= 0.0) || more.abs() < 2.0, "{w} at {dpi}: {gone:?}");
            }
            assert!(seen.iter().all(|n| *n > 50), "{seen:?}");
        }
    }

    /// It is there while the picture is enlarged, says how it is, and is drawn anew when
    /// that changes; the rest of the toolbar stays as it was to the last pixel.
    #[test]
    fn the_switch_says_how_it_is() {
        let mut c = Chrome::new();
        assert!(c.ensure_font(96));
        let mut buf = BackBuffer::new(700, 31).unwrap();
        let strip = Rect { x: 0, y: 0, w: 700, h: 31 };
        let mut draw = |smooth: Option<bool>, hot: Option<usize>, down: Option<usize>| {
            (c.texts.smooth, c.texts.hot, c.texts.down) = (smooth, hot, down);
            let changed = c.update(&mut buf, strip, Rect::default(), false).toolbar;
            (changed, c.switch, buf.copy_rect(strip), c.button_at(c.switch.x + 2, c.switch.y + 2))
        };
        let none = draw(None, None, None);
        let (on, off) = (draw(Some(true), None, None), draw(Some(false), None, None));
        assert!(none.0 && on.0 && off.0 && !draw(Some(false), None, None).0);
        assert_eq!((none.1, on.1, on.3, on.1.w > 60), (Rect::default(), off.1, Some(SMOOTHING_AT), true));
        let all = [&none, &on, &off, &draw(Some(false), Some(SMOOTHING_AT), None), &draw(Some(false), None, Some(SMOOTHING_AT))].map(|d| d.2.clone());
        let px = |of: &[u8], x: i32, y: i32| <[u8; 4]>::try_from(&of[((y * 700 + x) * 4) as usize..][..4]).unwrap();
        for i in 1..all.len() {
            for (y, x) in (0..31).flat_map(|y| (0..700).map(move |x| (y, x))) {
                let inside = (on.1.x..on.1.x + on.1.w).contains(&x) && (on.1.y..on.1.y + on.1.h).contains(&y);
                assert!(inside || px(&all[0], x, y) == px(&all[i], x, y), "{i}: ({x}, {y})");
            }
            assert!(all[..i].iter().all(|a| *a != all[i]), "{i} looks like another");
        }
        let face = |c: [u8; 3]| [c[2], c[1], c[0], 0];
        let corner = |i: usize| px(&all[i], on.1.x + 1, on.1.y + 1);
        assert_eq!([corner(1), corner(2), corner(3), corner(4)], [face(pressed()), face(WINDOW), face(BUTTON), face(pressed())]);
    }

    #[test]
    fn status_rectangles_equal_the_probe() {
        let strip = Rect { x: 0, y: 671, w: 900, h: 29 };
        // Warning, message, loading bar, pixel and zoom labels (probe "all").
        let r = status_rects(strip, 96, false, StatusWidths { warn: Some(172), bar: true, pages: None, pixel: 109, zoom: 40 });
        let at = |r: Rect| (r.x, r.y - 671, r.w, r.h);
        assert_eq!(at(r.warn.unwrap()), (2, 3, 172, 24));
        assert_eq!(at(r.msg), (180, 3, 389, 24));
        assert_eq!(at(r.bar.unwrap()), (575, 3, 140, 24));
        assert_eq!(at(r.pixel), (721, 3, 109, 24));
        assert_eq!(at(r.zoom), (836, 3, 40, 24));
        // A long warning leaves the message 40.
        let r = status_rects(strip, 96, false, StatusWidths { warn: Some(3000), bar: true, pages: None, pixel: 109, zoom: 40 });
        assert_eq!((at(r.warn.unwrap()), at(r.msg)), ((2, 3, 521, 24), (529, 3, 40, 24)));
        // A short one is 40 at least.
        let r = status_rects(strip, 96, false, StatusWidths { warn: Some(9), bar: true, pages: None, pixel: 0, zoom: 0 });
        assert_eq!((at(r.warn.unwrap()), at(r.msg), at(r.bar.unwrap())), ((2, 3, 40, 24), (48, 3, 670, 24), (724, 3, 140, 24)));
        // Nothing but the message: empty labels keep their gaps (probe "both empty").
        let r = status_rects(strip, 96, false, StatusWidths { warn: None, bar: false, pages: None, pixel: 0, zoom: 0 });
        assert_eq!((at(r.msg), at(r.pixel), at(r.zoom)), ((2, 3, 862, 24), (870, 3, 0, 24), (876, 3, 0, 24)));
        // Maximised: no size grip, the labels end 1 px from the edge.
        let r = status_rects(strip, 96, true, StatusWidths { warn: None, bar: false, pages: None, pixel: 0, zoom: 34 });
        assert_eq!(at(r.zoom), (865, 3, 34, 24));
        // 144 dpi: everything 1.5 times.
        let strip = Rect { x: 0, y: 1000, w: 1350, h: 44 };
        let r = status_rects(strip, 144, false, StatusWidths { warn: None, bar: true, pages: None, pixel: 0, zoom: 60 });
        assert_eq!((r.msg.x, r.msg.y - 1000, r.msg.h), (3, 5, 36));
        assert_eq!(r.zoom.x + r.zoom.w, 1314); // (900 - 24) * 1.5
        assert_eq!(r.bar.unwrap().w, 210);
    }

    /// A file with pages has their count left of the pixel's place, and the
    /// message gives it the room.
    #[test]
    fn the_count_of_pages() {
        let strip = Rect { x: 0, y: 671, w: 900, h: 29 };
        let widths = StatusWidths { warn: Some(172), bar: true, pages: None, pixel: 109, zoom: 40 };
        let without = status_rects(strip, 96, false, widths);
        let with = status_rects(strip, 96, false, StatusWidths { pages: Some(70), ..widths });
        assert_eq!((without.pages, with.pages), (None, Some(Rect { x: 645, w: 70, ..without.msg })));
        assert_eq!(with.msg, Rect { w: without.msg.w - 76, ..without.msg });
        assert_eq!((with.warn, with.pixel, with.zoom), (without.warn, without.pixel, without.zoom));
        // Its words are drawn, and drawn again when they change.
        let mut c = Chrome::new();
        assert!(c.ensure_font(96));
        let mut buf = BackBuffer::new(900, 700).unwrap();
        let mut draw = |pages: &str| {
            c.texts.pages = pages.into();
            let changed = c.update(&mut buf, Rect { x: 0, y: 0, w: 900, h: 31 }, strip, false).status;
            (changed, c.status.pages.map(|r| buf.copy_rect(r)))
        };
        let (first, second) = (draw("Page 9 of 10"), draw("Page 10 of 10"));
        assert!(first.0 && second.0 && first.1.is_some() && first.1 != second.1);
        assert_eq!(draw("Page 10 of 10"), (false, second.1));
        assert_eq!(draw(""), (true, None));
    }

    /// "100%" was "100..." at 144 dpi: its 65 px gave a place of 64.
    #[test]
    fn no_place_is_narrower_than_its_words() {
        for dpi in (96..=288).step_by(12) {
            for (width, maximised) in (1500..1504).flat_map(|w| [(w, false), (w, true)]) {
                let strip = Rect { x: 0, y: 0, w: width * dpi as i32 / 96, h: 99 };
                for a in 0..250 {
                    let (warn, pixel, zoom) = (100 + 3 * a, a, 250 - a);
                    let r = status_rects(strip, dpi, maximised, StatusWidths { warn: Some(warn), bar: true, pages: None, pixel, zoom });
                    let all = [r.warn.unwrap(), r.msg, r.bar.unwrap(), r.pixel, r.zoom];
                    let what = format!("{a} at {dpi} dpi, {width} wide: {all:?}");
                    assert!(all[0].w >= warn && r.pixel.w >= pixel && r.zoom.w >= zoom, "{what}");
                    // Nor does one reach the next, or the last one the edge.
                    assert!(all.windows(2).all(|p| p[0].x + p[0].w < p[1].x) && r.zoom.x + r.zoom.w <= strip.w, "{what}");
                }
            }
        }
        // A warning there is no room for is still cut to what there is.
        let strip = Rect { x: 0, y: 0, w: 900, h: 44 };
        let r = status_rects(strip, 144, false, StatusWidths { warn: Some(3000), bar: false, pages: None, pixel: 65, zoom: 65 });
        assert!(r.warn.unwrap().w < 700 && r.msg.w == 60, "{r:?}");
    }

    #[test]
    fn each_tooltip_is_where_its_words_belong() {
        let mut c = Chrome::new();
        let at = |x: usize| Rect { x: x as i32, y: 1, w: 2, h: 3 };
        c.buttons = (0..TOOLBAR.len()).map(at).collect();
        c.switch = at(40);
        c.status.warn = Some(at(50));
        c.status.msg = at(51);
        // (`arrow_rects`: the previous picture's arrow first.)
        c.arrow_tips = [at(52), at(53)];
        c.bar_tips = (0..TOOLBAR.len() + 3).map(|i| at(60 + i)).collect();
        assert!(c.ensure_font(96));
        c.status.pages = Some(Rect { w: 100, ..at(200) });
        c.texts.warn = "careful".into();
        for id in tip_ids() {
            let (x, text) = (tip_rect(&c, id).x as usize, tip_text(&c, id));
            let want = match x {
                40 => words::SMOOTHING.tip,
                50 => "careful",
                51 => words::VIEW_HINT,
                52 => words::ARROW_PREV_TIP,
                53 => words::ARROW_NEXT_TIP,
                200 => PAGE_TURNS[0].tip,
                280 => PAGE_TURNS[1].tip,
                x if x >= 60 => super::super::fullscreen::entry_tip(x - 60),
                x => TOOLBAR[x].tip,
            };
            assert_eq!(text, want, "{id}");
        }
    }

    #[test]
    fn pressed_is_highlight_at_40_percent() {
        assert_eq!(pressed(), [48, 70, 112]);
    }
}
