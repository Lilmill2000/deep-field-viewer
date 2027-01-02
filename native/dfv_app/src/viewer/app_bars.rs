//! The strips, the arrows over the canvas and the full-screen bar.

use std::time::Instant;

use dfv_engine::{plain_words, Doing, Kind};

use super::render::Rect;
use super::tools::pages::{Pages, Turn};
use super::tools::save::Ahead;
use super::ui::style;
use super::{
    arrows, base_name, chrome, fullscreen, opener, render, text, words, App, BUSY_MS, BUSY_TIMER, FADE_MS,
    FADE_TIMER, REST_TIMER, SLIDE_TIMER, WATCH_TIMER,
};

impl App {
    // -------------------------------------------------------------- the strips (P3-4)

    /// The empty canvas's text (`Canvas.paintEvent` 594-598), once text may
    /// be drawn: no picture (none named, or it could not be opened).
    pub(super) fn draw_empty_canvas(&mut self) {
        if !self.text_ready || self.picture.is_some() || !self.frame_made {
            return;
        }
        let c = self.layout.canvas;
        if !self.strip_font() {
            return;
        }
        let (Some(buf), Some(font)) = (self.buf.as_mut(), self.chrome.font.as_ref()) else { return };
        if let Some(mut p) = text::Painter::new(buf, font) {
            p.text(c, words::EMPTY_CANVAS, style::on_canvas(chrome::EMPTY_TEXT), text::Align::Centre);
        }
        let (w, h) = (font.width(words::EMPTY_CANVAS).min(c.w), font.height().min(c.h));
        self.empty_text = Some(Rect { x: c.x + (c.w - w) / 2, y: c.y + (c.h - h) / 2, w, h });
    }

    /// The strips' font, as large as the user wants the text. False: there is none.
    fn strip_font(&mut self) -> bool {
        // (Not of the client area's width, which is 0 while the window is minimised.)
        let Some(w) = self.buf.as_ref().map(|b| b.w) else { return false };
        let dpi = style::strip_dpi(w, self.dpi());
        self.chrome.ensure_font(dpi)
    }

    /// The window's thread goes before the workers for as long as the loading bar says
    /// that they are at it: on a small PC they are as many as its CPUs (P6-N4). Of a JPEG
    /// or a WebP most is done by one of them, and what is drawn meanwhile has its helpers.
    pub(super) fn goes_first(&mut self) {
        let loads = self.chrome.texts.bar.visible.then(|| {
            let kind = self.picture.as_ref().filter(|_| self.pending_path.is_none()).map(|p| p.store.header().kind);
            kind.is_some_and(|k| !matches!(k, Kind::Jpeg | Kind::Webp))
        });
        if loads != self.ahead.as_ref().map(|a| a.0) {
            self.ahead = loads.map(|all| (all, Ahead::of_a_load(all)));
        }
    }

    /// The warning (`show_warning` 1707-1716), the zoom label
    /// (`update_zoom_label` 1799-1800) and the loading bar's value (`tick`
    /// 2079) from the picture as it is now; then lay out and draw the strips
    /// that changed and invalidate them. `force`: both strips drawn anew.
    pub(super) fn refresh_chrome(&mut self, force: bool) {
        self.goes_first();
        let tool_bar = self.tool_bar();
        let turns = [Turn::Back, Turn::On].map(|to| self.pages_here().is_some_and(|p| p.turn(to).is_some()));
        let smooth = self.smoothable().then(|| self.smoothing());
        let t = &mut self.chrome.texts;
        match &self.picture {
            Some(p) => {
                let st = p.store.status();
                // A RAW preview's chip takes the warning's slot (§12b), unless that
                // preview is damaged and all there will be.
                t.chip = p.raw == opener::Raw::Preview && !(p.real_failed && p.damaged());
                t.warn = if t.chip {
                    words::RAW_CHIP.to_string()
                } else {
                    let read = || st.error().filter(|_| p.real_failed).map(|e| plain_words(&e, Doing::Read));
                    let wrong = st.warning().or_else(read);
                    wrong.map_or_else(String::new, |w| words::warning(&base_name(&p.store.header().path), &w))
                };
                t.zoom = words::zoom_label(Some(self.view.zoom));
                t.pages = Pages::in_file(p.store.header(), p.store.pages()).map_or_else(String::new, |p| p.words());
                t.turns = turns;
                if t.bar.visible && !t.bar.busy {
                    t.bar.value = (st.progress() * 100.0).clamp(0.0, 100.0) as u32;
                }
            }
            None => {
                t.chip = false;
                t.warn.clear();
                t.pages.clear();
                t.turns = [false; 2];
                t.zoom.clear();
            }
        }
        if let Some(bar) = tool_bar {
            t.bar = bar;
        }
        // "Crop / export" is ticked while its tool is open.
        t.checked = self.tools.of(words::Act::Crop).is_some();
        t.smooth = smooth;
        if smooth.is_none() {
            // (Nothing is over what isn't there.)
            for i in [&mut t.hot, &mut t.down, &mut self.bar.hot, &mut self.bar.down] {
                *i = i.filter(|&i| i != words::SMOOTHING_AT);
            }
        }
        if t.checked != self.bar.checked {
            self.bar.checked = t.checked;
            if self.full {
                self.redraw_bar();
            }
        }
        let t = &self.chrome.texts;
        let other = self.bar.say_smooth(t.smooth) | self.bar.say_pages(&t.pages, t.turns);
        if other && self.full {
            self.fit_bar();
            self.invalidate_bar();
        }
        let t = &mut self.chrome.texts;
        // Under Remote Desktop the busy bar stands still (§12a): no timer.
        t.bar.still = self.remote.on;
        let busy = t.bar.visible && t.bar.busy && !self.remote.on;
        if busy != self.busy_timer {
            self.busy_timer = busy;
            if busy {
                self.win.timer(BUSY_TIMER, BUSY_MS);
            } else {
                self.win.stop_timer(BUSY_TIMER);
            }
        }
        // (With a style that is owed, `restyle` draws both.)
        if !self.text_ready || !self.frame_made || self.styled != style::wanted().0 {
            return;
        }
        if !self.strip_font() {
            return;
        }
        self.chrome.maximised = self.win.maximised();
        self.chrome.hidden = self.full;
        let (tb, sb) = (self.layout.toolbar, self.layout.status);
        let Some(buf) = self.buf.as_mut() else { return };
        let changed = self.chrome.update(buf, tb, sb, force);
        if changed.toolbar {
            self.invalidate(Some(tb));
        }
        if changed.status {
            self.invalidate(Some(sb));
        }
    }

    /// There is another font now: the system's answer came after the first words
    /// were drawn without it.
    #[cfg(target_os = "linux")]
    pub(super) fn font_came(&mut self) {
        if self.picture.is_none() {
            self.redraw();
            self.draw_empty_canvas();
        }
        self.refresh_chrome(false);
        self.fit_bar();
    }

    /// The message (`say`).
    pub(super) fn say(&mut self, text: String) {
        self.chrome.texts.msg = text;
    }

    // -------------------------------------------------------------- the arrows (§6.4)

    pub(super) fn arrow_rects(&self) -> [Rect; 2] {
        arrows::rects(self.layout.canvas, self.dpi())
    }

    /// The arrow under client (x, y), if it is shown.
    pub(super) fn arrow_at(&self, x: i32, y: i32) -> Option<usize> {
        let rects = self.arrow_rects();
        (0..2).find(|&i| self.arrows[i].visible && arrows::inside(rects[i], x, y))
    }

    /// Where the pointer is now, in client px: the test's (`pointer`, or
    /// the last move it posted), else the real one.
    fn pointer(&self) -> Option<(i32, i32)> {
        if let Some(p) = self.pointer_override {
            return Some(p);
        }
        if self.test_mode && !self.pointer_real {
            return self.last_pointer;
        }
        self.win.pointer()
    }

    pub(super) fn invalidate_arrows(&self) {
        for r in self.arrow_rects() {
            self.invalidate(Some(r));
        }
    }

    /// The arrows' tooltips follow where they are shown.
    fn arrow_tips(&mut self) {
        let rects = self.arrow_rects();
        let tips = [0, 1].map(|i| if self.arrows[i].visible { rects[i] } else { Rect::default() });
        if tips != self.chrome.arrow_tips {
            self.chrome.arrow_tips = tips;
            if let Some(t) = &self.chrome.tips {
                t.update(&self.chrome);
            }
        }
    }

    fn fade_arrows(&mut self, target: f64) {
        let now = Instant::now();
        let mut changed = false;
        for a in &mut self.arrows {
            changed |= a.fade_to(target, now);
            if self.remote.on {
                // Under Remote Desktop: hidden or fully shown, no fade (§12a).
                changed |= a.tick(now, true);
            }
        }
        if self.arrows.iter().any(|a| a.fading()) && !self.fade_timer {
            self.fade_timer = true;
            self.win.timer(FADE_TIMER, FADE_MS);
        }
        if changed {
            self.arrow_tips();
            self.invalidate_arrows();
        }
    }

    fn set_rest_timer(&mut self, on: bool) {
        if on {
            self.win.timer(REST_TIMER, arrows::REST_MS);
        } else if self.rest_timer {
            self.win.stop_timer(REST_TIMER);
        }
        self.rest_timer = on;
    }

    /// `show_arrows`: fade in, for a moment, if there is a picture to page from
    /// (the waiting preview is one too) and no crop box.
    pub(super) fn show_arrows(&mut self) {
        if self.picture.is_none() && self.waiting.is_none() || self.tools.hide_arrows() {
            self.hide_arrows();
            return;
        }
        self.fade_arrows(1.0);
        self.set_rest_timer(true);
    }

    /// `hide_arrows`.
    pub(super) fn hide_arrows(&mut self) {
        self.set_rest_timer(false);
        self.fade_arrows(0.0);
    }

    /// `_rest_arrows`: the pointer on one keeps them.
    pub(super) fn rest_arrows(&mut self) {
        if self.pointer().and_then(|(x, y)| self.arrow_at(x, y)).is_some() {
            self.set_rest_timer(true);
        } else {
            self.hide_arrows();
        }
    }

    pub(super) fn fade_tick(&mut self) {
        let now = Instant::now();
        let mut changed = false;
        for a in &mut self.arrows {
            changed |= a.tick(now, false);
        }
        if !self.arrows.iter().any(|a| a.fading()) {
            self.fade_timer = false;
            self.win.stop_timer(FADE_TIMER);
        }
        if changed {
            if !self.arrows.iter().any(|a| a.visible) {
                self.arrow_hot = None;
            }
            self.arrow_tips();
            self.invalidate_arrows();
        }
    }

    /// Each shown arrow, drawn over a copy of what is shown beneath it
    /// (client rectangle, BGRX pixels).
    pub(super) fn overlays(&self) -> Vec<(Rect, Vec<u8>)> {
        let Some(buf) = self.front() else { return Vec::new() };
        if !self.frame_made {
            return Vec::new();
        }
        let rects = self.arrow_rects();
        let dpi = self.dpi();
        let c = self.layout.canvas;
        let mut out = Vec::new();
        for i in 0..2 {
            let a = self.arrows[i];
            if !a.visible || a.opacity <= 0.0 {
                continue;
            }
            let r = rects[i];
            // Inside the canvas and the buffer only.
            if r.x < c.x || r.y < c.y || r.x + r.w > c.x + c.w || r.y + r.h > c.y + c.h || r.w <= 0 || r.h <= 0 {
                continue;
            }
            let mut px = buf.copy_rect(r);
            let look = arrows::Look { step: a.step, opacity: a.opacity, hot: self.arrow_hot == Some(i), down: self.arrow_down == Some(i) };
            arrows::draw(&mut px, r.w as usize * 4, r, dpi, look);
            out.push((r, px));
        }
        // The full-screen bar, over everything (§6.8).
        if let Some((r, px)) = self.bar.overlay() {
            if r.x >= 0 && r.y >= 0 && r.x + r.w <= buf.w && r.y + r.h <= buf.h && r.w > 0 && r.h > 0 && !px.is_empty() {
                out.push((r, px));
            }
        }
        out
    }

    // -------------------------------------------------------------- full screen (§6.8)

    pub(super) fn is_foreground(&self) -> bool {
        self.foreground_override || self.win.is_front()
    }

    fn timer(&mut self, id: usize, ms: u32, on: bool) {
        let flag = match id {
            WATCH_TIMER => &mut self.watch_timer,
            SLIDE_TIMER => &mut self.slide_timer,
            _ => return,
        };
        if on == *flag {
            return;
        }
        *flag = on;
        if on {
            self.win.timer(id, ms);
        } else {
            self.win.stop_timer(id);
        }
    }

    /// Lay the bar out for the window as it is (once it has been made: on
    /// the first full screen), and draw it.
    pub(super) fn fit_bar(&mut self) {
        if !fullscreen::BAR || !self.full && !self.bar.built {
            return;
        }
        let Some(buf) = &self.buf else { return };
        let (w, dpi) = (buf.w, style::strip_dpi(buf.w, self.dpi()));
        if !self.text_ready || !self.chrome.ensure_font(dpi) {
            return;
        }
        let Some(font) = self.chrome.font.as_ref() else { return };
        self.bar.fit(w, dpi, font);
        self.bar_tips();
    }

    /// The bar drawn again (hover, press) and presented.
    pub(super) fn redraw_bar(&mut self) {
        if let Some(font) = self.chrome.font.as_ref() {
            self.bar.draw(font);
        }
        self.invalidate_bar();
    }

    fn invalidate_bar(&self) {
        self.invalidate(Some(self.bar.band()));
    }

    /// The bar's tooltips follow it (shown only while it is down and still).
    fn bar_tips(&mut self) {
        let tips = self.bar.tips();
        if tips != self.chrome.bar_tips {
            self.chrome.bar_tips = tips;
            if let Some(t) = &self.chrome.tips {
                t.update(&self.chrome);
            }
        }
    }

    /// `_slide_top_bar`: under Remote Desktop it jumps (§12a).
    pub(super) fn slide_bar(&mut self, down: bool) {
        self.fit_bar();
        if !self.bar.built {
            return;
        }
        let started = self.bar.slide(down, self.remote.on, Instant::now());
        self.timer(SLIDE_TIMER, fullscreen::STEP_MS, started || self.bar.sliding());
        self.bar_tips();
        self.invalidate_bar();
    }

    pub(super) fn slide_tick(&mut self) {
        let moved = self.bar.tick(Instant::now());
        let ended = !self.bar.sliding();
        if ended {
            self.timer(SLIDE_TIMER, 0, false);
        }
        // The tooltips also when the slide ends where its last step already
        // put the bar (a step rounded to y = 0 before the 140 ms were up).
        if moved || ended {
            self.bar_tips();
        }
        if moved {
            self.invalidate_bar();
        }
    }

    /// `_watch_top` (2276-2287): the pointer at the top edge of this screen
    /// (not on a screen above it) with the window in front brings the bar
    /// down; well below it, it goes back up (not while a box, the open dialog
    /// or a tool's list is up).
    pub(super) fn watch_top(&mut self) {
        if !self.full {
            return;
        }
        let Some((x, y)) = self.pointer() else { return };
        let (w, _) = self.win.client();
        let dpi = self.dpi();
        if !self.bar.down() {
            if (0..render::scaled(fullscreen::TOP_EDGE, dpi)).contains(&y) && (0..w).contains(&x) && self.is_foreground() {
                self.slide_bar(true);
            }
        } else if y > self.bar.h + render::scaled(fullscreen::HIDE_MARGIN, dpi) && !self.modal && !self.tools.popup() {
            self.slide_bar(false);
        }
    }

    /// Just in or out of full screen (the window has its new style and
    /// size): the timers, the bar, and the canvas laid out again.
    pub(super) fn full_changed(&mut self) -> bool {
        if self.full {
            self.bar.log = self.test_mode;
            self.timer(WATCH_TIMER, fullscreen::WATCH_MS, fullscreen::BAR);
        } else {
            self.timer(WATCH_TIMER, 0, false);
            self.timer(SLIDE_TIMER, 0, false);
            self.bar.hide();
        }
        self.chrome.hidden = self.full;
        self.on_size();
        self.fit_bar();
        self.bar_tips();
        self.refresh_chrome(true);
        self.invalidate(None);
        true
    }

    /// The Remote Desktop rule looked at again; animations under way end
    /// at once when it came on.
    pub(super) fn check_remote(&mut self) {
        if self.remote.check() && self.remote.on {
            let now = Instant::now();
            let mut changed = false;
            for a in &mut self.arrows {
                changed |= a.tick(now, true);
            }
            if changed {
                self.arrow_tips();
                self.invalidate_arrows();
            }
            if self.bar.finish() {
                self.bar_tips();
                self.invalidate_bar();
            }
        }
        self.refresh_chrome(false);
    }
}
