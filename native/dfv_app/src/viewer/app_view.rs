//! The window's drawing: the layout and the back buffer, the canvas at the
//! view's level, the first frame, the timers, the size and the painting.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use dfv_engine::Frame;

use super::bands::Levels;
use super::drawn::OnFrame;
use super::os::{self, Msg};
use super::render::{BackBuffer, Layout, Rect, CANVAS, WINDOW};
use super::tools::slot::News;
use super::ui::style;
use super::view::{enlarged, level_for, Geom, View};
use super::{
    bands, colour, first, placement, previews, region, remote, render, steps, testctl, trace, App, ACTIVATE_TIMER,
    BANDS_MS, BANDS_TIMER, BUSY_TIMER, CAP_TIMER, FADE_TIMER, FIRST_TIMER, REST_TIMER, SLIDE_TIMER, UNCLOAK_TIMER,
    WATCH_TIMER,
};

/// Source pixels for each worker in `render_part`.
const PER_WORKER: f64 = 4e6;

impl App {
    pub(super) fn dpi(&self) -> u32 {
        if let Some(d) = self.test_dpi {
            return d;
        }
        if let Some(d) = self.dpi_seen {
            // The last change's (the window's, from then on).
            return d;
        }
        self.win.dpi()
    }

    pub(super) fn invalidate(&self, part: Option<Rect>) {
        if self.tools.any() {
            self.tools.stale(part);
        }
        self.win.invalidate(part);
    }

    /// The strips, the canvas and a tool's panel for a `w` x `h` client area
    /// now: full screen has no strips (§6.8).
    fn layout_for(&self, w: i32, h: i32) -> Layout {
        let l = if self.full { Layout::full(w, h) } else { Layout::new(w, h, style::strip_dpi(w, self.dpi())) };
        match self.tools.panel() {
            Some((_, width)) => l.with_panel(width, self.dpi()),
            None => l,
        }
    }

    /// A back buffer for the client area as it is now, with the strips and
    /// the canvas in their colours, and no canvas row drawn. (Not `blank`: the caller
    /// writes the whole canvas.)
    fn new_buffer(&mut self, blank: bool) -> bool {
        let (w, h) = self.win.client();
        self.layout = self.layout_for(w, h);
        self.tell_canvas();
        // (One that is there is better than a new one, whose memory comes page by page.)
        let kept = [self.tools.over.take(), self.spare.take()].into_iter().flatten().find(|b| (b.w, b.h) == (w, h));
        self.buf = kept.or_else(|| BackBuffer::new(w, h));
        let Some(buf) = self.buf.as_mut() else { return false };
        let behind = style::strips(WINDOW);
        buf.fill(self.layout.toolbar, behind);
        buf.fill(self.layout.status, behind);
        let c = self.layout.canvas;
        if c.w < w {
            // The panel, and the gap beside it.
            buf.fill(Rect { x: c.x + c.w, w: w - c.x - c.w, ..c }, behind);
        }
        if blank {
            buf.fill(c, CANVAS);
        }
        self.drawn = (0..self.layout.canvas.h.max(0)).map(|_| AtomicBool::new(false)).collect();
        self.fallback = vec![false; self.drawn.len()];
        self.preview_rows = vec![false; self.drawn.len()];
        self.filled.clear();
        if let Some(g) = self.geom() {
            // `Canvas.resizeEvent`: refit when fitted (the first frame is), else clamp.
            self.view.resized(&g);
        }
        self.empty_text = None;
        self.draw_empty_canvas();
        self.refresh_chrome(true);
        self.fit_bar();
        true
    }

    /// If the user has set other colours or another size of the text since this was
    /// asked last, all that is ours is drawn anew (the picture stays as it is), and it
    /// is true. A minimised window has no size to do it for: it is owed until `sized`.
    /// So it is when the viewer was busy as Windows told of it, until the next paint.
    pub(super) fn restyle(&mut self) -> bool {
        let (times, (w, h)) = (style::wanted().0, self.win.client());
        if self.styled == times || w == 0 || h == 0 {
            return false;
        }
        self.styled = times;
        if !self.on_size() {
            // (Each in its place.)
            let c = self.layout.canvas;
            if let Some(buf) = self.buf.as_mut().filter(|b| self.frame_made && c.w < w && b.w == w) {
                buf.fill(Rect { x: c.x + c.w, w: w - c.x - c.w, ..c }, style::strips(WINDOW));
            }
            if self.picture.is_none() {
                self.redraw();
                self.draw_empty_canvas();
            }
            self.refresh_chrome(true);
        }
        self.fit_bar();
        self.invalidate(None);
        self.tell(News::Dpi);
        true
    }

    /// The picture and canvas sizes for the view maths; None without a picture.
    pub(super) fn geom(&self) -> Option<Geom> {
        let h = self.picture.as_ref()?.store.header();
        let c = self.layout.canvas;
        Some(super::cache::Canvas { w: c.w, h: c.h, dpi: self.dpi() }.geom_of(h))
    }

    /// The level the view draws from (`level_for`): the stored level where
    /// it is built, else the same level made from level 0 as it is drawn
    /// (P4-6, `render::Source::halved`).
    pub(super) fn level(&self) -> u32 {
        let Some(p) = &self.picture else { return 0 };
        level_for(self.view.zoom, p.store.header().deepest as u32)
    }

    /// P4-6 (PHASE4_DESIGN 4.3): the levels are built once a drawing other
    /// than the picture's first look needs one (`k > 0`: a zoom, a pan, a
    /// resize), so that redrawing at that zoom again reads the stored level;
    /// an open-and-look builds none. (Above 100 MP they are built from the
    /// first frame on: `start_levels`.)
    fn want_levels_for(&mut self, k: u32) {
        let look = (self.view, self.layout.canvas);
        let Some(p) = self.picture.as_mut() else { return };
        let first = *p.first_look.get_or_insert(look);
        // (A picture held reduced has levels below `top` only: P4-13.)
        if k <= p.store.header().top as u32 || first == look || p.levels.as_ref().is_none_or(|l| l.wanted()) {
            return;
        }
        self.want_levels();
    }

    /// Want the picture's levels now (made by `start_levels`): their memory,
    /// and the builder that follows the load. False when there are none to
    /// want or no memory for them.
    pub(super) fn want_levels(&mut self) -> bool {
        let win = self.win;
        let Some(p) = self.picture.as_mut() else { return false };
        let Some(l) = p.levels.clone() else { return false };
        if l.wanted() {
            return true;
        }
        if !l.want() {
            return false;
        }
        self.levels_cleared = l.cleared.load(Ordering::Acquire);
        p.builder = bands::start(win, p.store.clone(), p.frame.clone(), l);
        self.opener.set_held(self.held_bytes());
        true
    }

    /// The memory of the levels given back, where a picture finds none: the same is
    /// drawn without them, only slower. False when they held nothing. (P6-W5.)
    pub(super) fn give_levels_back(&mut self) -> bool {
        let Some(p) = self.picture.as_mut() else { return false };
        if let Some(b) = p.builder.take() {
            b.stop();
        }
        p.levels_tried = true;
        let held = p.levels.take().is_some_and(|l| {
            self.opener.leaves(l.gone(), l.bytes());
            l.bytes() > 0
        });
        self.opener.set_held(self.held_bytes());
        held
    }

    /// Whether the picture can be smoothed or not: it is enlarged, and has pixels (a
    /// drawing without is drawn for each zoom).
    pub(super) fn smoothable(&self) -> bool {
        enlarged(self.view.zoom) && self.picture.as_ref().is_some_and(|p| p.store.header().sizeless.is_none())
    }

    /// The enlarged picture is smooth: as chosen for it, else as the settings say.
    pub(super) fn smoothing(&self) -> bool {
        self.smooth_here.as_ref().map_or(self.smooth, |h| h.1)
    }

    /// Its pixels are drawn as squares: also those of the smaller copy that is held when it
    /// is too big for memory and can't be read finer. (Not a preview's.)
    fn sharp(&self) -> bool {
        !self.smoothing() && self.smoothable()
    }

    /// The switch: for this picture alone. True when the window should be updated now.
    pub(super) fn switch_smoothing(&mut self) -> bool {
        if !self.smoothable() {
            return false;
        }
        let on = !self.smoothing();
        self.smooth_here = self.picture.as_ref().map(|p| (p.store.header().path.clone(), on));
        self.draw_smoothing();
        true
    }

    /// Another picture is there: it starts as the settings say. (A page or a frame of
    /// the same file, or that file read again, is none.)
    pub(super) fn forget_smoothing(&mut self) {
        let path = self.picture.as_ref().map(|p| &p.store.header().path);
        if self.smooth_here.as_ref().is_some_and(|h| Some(&h.0) != path) {
            self.smooth_here = None;
        }
    }

    /// The setting, for the picture on screen too, whatever was chosen for it; kept at once.
    pub(super) fn set_smooth(&mut self, on: bool) {
        (self.smooth, self.smooth_here) = (on, None);
        if self.test_size.is_none() {
            let line = ("smooth".to_string(), if on { "on" } else { "off" }.to_string());
            let _ = super::placement::write(None, &[("view", vec![line])]);
        }
        self.draw_smoothing();
    }

    fn draw_smoothing(&mut self) {
        self.refresh_chrome(false);
        if self.smoothable() && self.frame_made {
            self.redraw();
        }
    }

    /// Resample canvas rows `y` with `todo[y]`, columns `cols`, into the back
    /// buffer: from the level `level_for` gives, and (with `fallback_ok`) from
    /// level 0 where that level's rows are not built yet (§5.2); `drawn[y]`
    /// set for each row drawn. Rows whose level-0 rows are not loaded are left
    /// alone. `whole`: `cols` is the whole width (the row's `fallback` flag is
    /// then set anew, else only added to).
    fn render(&mut self, todo: &[AtomicBool], cols: (usize, usize), drawn: &[AtomicBool], whole: bool) {
        let k = self.level();
        if self.render_frame(todo, cols, drawn, k, usize::MAX) {
            return;
        }
        self.want_levels_for(k);
        if self.render_sharp(todo, cols, drawn, whole) {
            return;
        }
        // A picture held reduced (P4-13): levels finer than `top` come from
        // level 0 read again (a region), else the held level stands in.
        let top = self.picture.as_ref().map_or(0, |p| p.store.header().top as u32);
        if top > 0 && whole {
            self.region_drawn = false;
        }
        if top > 0 && k < top && self.render_region(todo, cols, drawn, k) {
            if whole {
                self.region_drawn = true;
                for (y, (t, d)) in todo.iter().zip(drawn).enumerate() {
                    if t.load(Ordering::Relaxed) && d.load(Ordering::Relaxed) {
                        if let Some(f) = self.fallback.get_mut(y) {
                            *f = false;
                        }
                    }
                }
            }
            return;
        }
        // From here on, the level drawn from is one held: `top` and down
        // (the held frame is level `top`, its levels the ones below).
        let k = k.max(top);
        let (screen, sharp) = (self.screen(), self.sharp());
        let screen = screen.as_deref();
        let (Some(p), Some(buf)) = (&self.picture, self.buf.as_mut()) else { return };
        let header = p.store.header();
        let status = p.store.status();
        // Workers by the work: the rows and columns to draw, below 1:1 the
        // source pixels they read (PHASE4_DESIGN 3.6).
        let (canvas, stride) = (self.layout.canvas, buf.stride());
        let cols_c = cols.1.saturating_sub(cols.0);
        let rows_c = todo.iter().filter(|t| t.load(Ordering::Relaxed)).count();
        let t = Instant::now();
        let mut todo_0: Option<Vec<AtomicBool>> = None;
        if let Some(l) = p.levels.as_ref().filter(|l| k > top && l.wanted() && l.built() > 0) {
            let (lw, lh) = l.size(k - top);
            let rows = move |y0: u32, y1: u32| l.rows(k - top, y0, y1);
            let src = render::Source::new(lw, lh, lw as usize * 3, &rows);
            let v = self.view.at_level(k);
            let workers = dfv_engine::work::draw_workers(rows_c, cols_c, v.zoom);
            render::draw_canvas_with(&src, &v, buf.pixels(), stride, canvas, cols, todo, drawn, workers, screen);
            let rest: Vec<AtomicBool> = todo
                .iter()
                .zip(drawn)
                .map(|(t, d)| AtomicBool::new(t.load(Ordering::Relaxed) && !d.load(Ordering::Relaxed)))
                .collect();
            todo_0 = Some(rest);
        }
        let todo_0: &[AtomicBool] = todo_0.as_deref().unwrap_or(todo);
        let left = todo_0.iter().filter(|t| t.load(Ordering::Relaxed)).count();
        if whole {
            for (y, (t, d)) in todo.iter().zip(drawn).enumerate() {
                if t.load(Ordering::Relaxed) && d.load(Ordering::Relaxed) {
                    if let Some(f) = self.fallback.get_mut(y) {
                        *f = false;
                    }
                }
            }
        }
        if left > 0 {
            // Level k where it is not stored (yet): made from level 0 as it
            // is drawn, the stored level's pixels exactly (P4-6), so no row
            // is drawn from a stand-in level.
            // A picture shown from its file's mapping lets go of the rows
            // drawn (PHASE4_DESIGN 6.1, `render::draw_from_level0`).
            let frame: &Frame = &p.frame;
            let on = OnFrame::new(header, &self.view, (canvas.w.max(0) as f64, canvas.h.max(0) as f64));
            let workers = dfv_engine::work::draw_workers(left, cols_c, on.zoom);
            render::draw_from_level0(frame, status, on.halved, sharp, &on.view, buf.pixels(), stride, canvas, cols, todo_0, drawn, workers, screen);
        }
        // Rows whose picture rows are not in yet: the preview underneath
        // (`_paint_image` 613-616), until the load ends. It holds sRGB
        // already, so it is never converted. Whole rows only, once each.
        if let (Some(pv), true, true) = (p.preview.as_deref(), whole, self.loaded.is_none()) {
            let wanted: Vec<AtomicBool> = (0..todo.len())
                .map(|y| {
                    AtomicBool::new(
                        todo[y].load(Ordering::Relaxed)
                            && !drawn[y].load(Ordering::Relaxed)
                            && !self.preview_rows.get(y).copied().unwrap_or(true),
                    )
                })
                .collect();
            if wanted.iter().any(|w| w.load(Ordering::Relaxed)) {
                let pstride = pv.w as usize * 3;
                let rgb = &pv.rgb;
                let rows = move |y0: u32, y1: u32| rgb.get(y0 as usize * pstride..y1 as usize * pstride);
                let src = render::Source::new(pv.w, pv.h, pstride, &rows);
                // The preview has the picture's shape: laid where the picture is.
                let (sx, sy) = (pv.w as f64 / header.width.max(1) as f64, pv.h as f64 / header.height.max(1) as f64);
                let v = View { zoom: self.view.zoom / sx, cx: self.view.cx * sx, cy: self.view.cy * sy, fitted: false };
                let done: Vec<AtomicBool> = wanted.iter().map(|_| AtomicBool::new(false)).collect();
                let rows_p = wanted.iter().filter(|w| w.load(Ordering::Relaxed)).count();
                let workers = dfv_engine::work::draw_workers(rows_p, cols_c, v.zoom);
                render::draw_canvas(&src, &v, buf.pixels(), stride, canvas, cols, &wanted, &done, workers);
                for (y, d) in done.iter().enumerate() {
                    if d.load(Ordering::Relaxed) {
                        if let Some(r) = self.preview_rows.get_mut(y) {
                            *r = true;
                        }
                    }
                }
            }
        }
        // No preview: the load's own coarse look underneath instead
        // (PHASE4_DESIGN 6.7, a progressive JPEG's DC look), converted for
        // the screen as the picture is. Kept apart as the preview's rows are.
        let look = if p.preview.is_none() && whole && self.loaded.is_none() { status.coarse() } else { None };
        if let Some(look) = look {
            let wanted: Vec<AtomicBool> = (0..todo.len())
                .map(|y| {
                    AtomicBool::new(
                        todo[y].load(Ordering::Relaxed)
                            && !drawn[y].load(Ordering::Relaxed)
                            && !self.preview_rows.get(y).copied().unwrap_or(true),
                    )
                })
                .collect();
            if wanted.iter().any(|w| w.load(Ordering::Relaxed)) {
                let done: Vec<AtomicBool> = wanted.iter().map(|_| AtomicBool::new(false)).collect();
                render::draw_coarse(&look, &self.view, buf.pixels(), stride, canvas, &wanted, &done, screen);
                for (y, d) in done.iter().enumerate() {
                    if d.load(Ordering::Relaxed) {
                        if let Some(r) = self.preview_rows.get_mut(y) {
                            *r = true;
                        }
                    }
                }
                self.coarse_for = Some(p.token);
            }
        }
        // A spread load (PHASE4_DESIGN 8.2): the rows still not drawn get
        // the nearest drawn row's pixels (nearest-row fill), until their own
        // band comes; counted as fallback rows.
        if whole && self.loaded.is_none() && status.spread() {
            let rows = todo.len();
            if self.filled.len() != rows {
                self.filled = vec![render::NOT_FILLED; rows];
            }
            let drawn_now: Vec<bool> = drawn.iter().map(|d| d.load(Ordering::Relaxed)).collect();
            let copied = render::fill_rows(
                buf.pixels(),
                stride,
                canvas,
                &self.view,
                header.height,
                &drawn_now,
                &self.preview_rows,
                &mut self.filled,
            );
            self.fallback_rows += copied.len() as u64;
            self.fill_changed.extend(copied);
        }
        let ms = t.elapsed().as_secs_f64() * 1e3;
        self.scale_ms += ms;
        self.last_render_ms += ms;
        #[cfg(unix)]
        self.look_for_loss();
    }

    /// `render` for a part that a tool has other pixels for, many times a second
    /// in a film: on this thread alone unless it reads much (waking others for
    /// 1 ms of work costs as much again).
    pub(super) fn render_part(&mut self, todo: &[AtomicBool], cols: (usize, usize), done: &[AtomicBool], k: u32) {
        let rows = todo.iter().filter(|t| t.load(Ordering::Relaxed)).count();
        let read = (rows * (cols.1 - cols.0)) as f64 / self.view.zoom.min(1.0).powi(2);
        if !self.render_frame(todo, cols, done, k, 1 + (read / PER_WORKER) as usize) {
            self.render(todo, cols, done, false);
        }
    }

    /// Draw canvas rows `todo` from a tool's pixels in place of the picture's,
    /// if one has any (`Tool::frame`): level `k` halved from them as it is drawn,
    /// by `most` workers at most.
    fn render_frame(&mut self, todo: &[AtomicBool], cols: (usize, usize), drawn: &[AtomicBool], k: u32, most: usize) -> bool {
        let (screen, sharp) = (self.screen(), self.sharp());
        let (Some(p), Some(buf)) = (&self.picture, self.buf.as_mut()) else { return false };
        let (w, h) = (p.store.header().width, p.store.header().height);
        let Some(rgb) = self.tools.frame(w, h) else { return false };
        let t = Instant::now();
        let n = w as usize * 3;
        let rows = move |y0: u32, y1: u32| rgb.get(y0 as usize * n..y1 as usize * n);
        let src = render::Source::halved(w, h, n, &rows, k).sharp(sharp);
        let v = self.view.at_level(k);
        let stride = buf.stride();
        let rows_c = todo.iter().filter(|t| t.load(Ordering::Relaxed)).count();
        let workers = dfv_engine::work::draw_workers(rows_c, cols.1.saturating_sub(cols.0), self.view.zoom).min(most);
        render::draw_canvas_with(&src, &v, buf.pixels(), stride, self.layout.canvas, cols, todo, drawn, workers, screen.as_deref());
        self.last_render_ms += t.elapsed().as_secs_f64() * 1e3;
        true
    }

    /// P4-13: draw canvas rows `todo` of a picture held reduced, at a level
    /// `k` finer than the one held, from the region of level 0 the view
    /// needs (halved on the fly to level `k`): true when it was there and
    /// was drawn. Else the region is asked for (`Msg::Region` says when it
    /// is in; the canvas is then drawn again) and false is given: the held
    /// level stands in meanwhile.
    fn render_region(&mut self, todo: &[AtomicBool], cols: (usize, usize), drawn: &[AtomicBool], k: u32) -> bool {
        let (screen, sharp) = (self.screen(), self.sharp());
        let screen = screen.as_deref();
        let win = self.win;
        let (Some(p), Some(buf)) = (&self.picture, self.buf.as_mut()) else { return false };
        let h = p.store.header();
        let canvas = self.layout.canvas;
        let Some((need, ask)) = region::wanted(&self.view, canvas, h.width, h.height, h.top as u32) else { return false };
        let token = p.token;
        let Some(have) = self.regions.covering(token, &need) else {
            self.regions.ask(token, &p.store, ask, win);
            return false;
        };
        let t = Instant::now();
        let span = have.span;
        let (rw, rh) = (span.x1 - span.x0, span.y1 - span.y0);
        let rstride = rw as usize * 3;
        let data: &[u8] = &have.rgb;
        let rows = move |y0: u32, y1: u32| data.get(y0 as usize * rstride..y1 as usize * rstride);
        let src = if k == 0 {
            render::Source::new(rw, rh, rstride, &rows)
        } else {
            render::Source::halved(rw, rh, rstride, &rows, k)
        }
        .sharp(sharp);
        let f = (1u64 << k) as f64;
        let v = View { zoom: self.view.zoom * f, cx: (self.view.cx - span.x0 as f64) / f, cy: (self.view.cy - span.y0 as f64) / f, fitted: false };
        let stride = buf.stride();
        let rows_c = todo.iter().filter(|t| t.load(Ordering::Relaxed)).count();
        let workers = dfv_engine::work::draw_workers(rows_c, cols.1.saturating_sub(cols.0), v.zoom);
        render::draw_canvas_with(&src, &v, buf.pixels(), stride, canvas, cols, todo, drawn, workers, screen);
        let ms = t.elapsed().as_secs_f64() * 1e3;
        self.scale_ms += ms;
        self.last_render_ms += ms;
        true
    }

    /// A region asked for is in (P4-13): the canvas is drawn again from it.
    pub(super) fn on_region(&mut self) -> bool {
        if self.picture.as_ref().is_some_and(|p| p.store.header().sizeless.is_some()) {
            return self.on_sharp();
        }
        let came = self.regions.take_done();
        // (Else nobody would know why it stays blurred: P6-L10.)
        if self.regions.short != self.regions.told && self.picture.is_some() {
            self.regions.told = self.regions.short;
            self.say(if self.regions.short { super::words::NOT_SHARP.into() } else { self.loaded_note.clone() });
            self.refresh_chrome(false);
        }
        if !came || !self.frame_made || self.picture.is_none() {
            return false;
        }
        self.redraw();
        true
    }

    /// The screen conversion of the picture on screen (or the test's).
    pub(super) fn screen(&self) -> Option<Arc<colour::Screen>> {
        match &self.colour_override {
            Some(o) => o.clone(),
            None => self.picture.as_ref().and_then(|p| p.colour.clone()),
        }
    }

    /// The waiting preview (`_paint_waiting` 573-585): only it, on the
    /// canvas colour, fitted with pad 10 (at most 100% for a picture smaller
    /// than PREVIEW_MAX, which is its own preview); the picture it replaces
    /// is no longer drawn.
    pub(super) fn draw_waiting(&mut self) {
        let Some(pv) = self.waiting.clone() else { return };
        let c = self.layout.canvas;
        let pad = 10.0 * self.dpi() as f64 / 96.0;
        let Some(buf) = self.buf.as_mut() else { return };
        buf.fill(c, CANVAS);
        for d in &self.drawn {
            d.store(false, Ordering::Relaxed);
        }
        self.fallback.fill(false);
        self.preview_rows.fill(false);
        self.filled.clear();
        let mut z = ((c.w as f64 - 2.0 * pad) / pv.w as f64).min((c.h as f64 - 2.0 * pad) / pv.h as f64);
        if pv.w.max(pv.h) < previews::PREVIEW_MAX {
            z = z.min(1.0);
        }
        if z > 0.0 && c.w > 0 && c.h > 0 {
            let pstride = pv.w as usize * 3;
            let rgb = &pv.rgb;
            let rows = move |y0: u32, y1: u32| rgb.get(y0 as usize * pstride..y1 as usize * pstride);
            let src = render::Source::new(pv.w, pv.h, pstride, &rows);
            let v = View { zoom: z, cx: pv.w as f64 / 2.0, cy: pv.h as f64 / 2.0, fitted: false };
            let todo: Vec<AtomicBool> = (0..c.h).map(|_| AtomicBool::new(true)).collect();
            let done: Vec<AtomicBool> = (0..c.h).map(|_| AtomicBool::new(false)).collect();
            let stride = buf.stride();
            let workers = dfv_engine::work::draw_workers(c.h.max(0) as usize, c.w.max(0) as usize, v.zoom);
            render::draw_canvas(&src, &v, buf.pixels(), stride, c, (0, c.w as usize), &todo, &done, workers);
        }
        self.invalidate(Some(self.canvas_rect()));
    }

    /// Draw the canvas rows not drawn yet whose source rows are in. Gives the
    /// range of client rows that changed.
    pub(super) fn draw_new_rows(&mut self) -> Option<(i32, i32)> {
        if self.waiting.is_some() {
            // Only the waiting preview is shown (§6.6).
            return None;
        }
        let p = self.picture.as_ref()?;
        self.buf.as_ref()?;
        let resets = p.store.status().resets();
        let cleared = p.levels.as_ref().map_or(0, |l| l.cleared.load(Ordering::Acquire));
        if resets != self.resets_seen || cleared != self.levels_cleared {
            // A road gave up and draws its rows again: start the canvas again.
            self.resets_seen = resets;
            self.levels_cleared = cleared;
            let c = self.layout.canvas;
            if let Some(buf) = self.buf.as_mut() {
                buf.fill(c, CANVAS);
            }
            for d in &self.drawn {
                d.store(false, Ordering::Relaxed);
            }
            self.fallback.fill(false);
            self.preview_rows.fill(false);
            self.filled.clear();
        }
        let before: Vec<bool> = self.drawn.iter().map(|d| d.load(Ordering::Relaxed)).collect();
        if before.iter().all(|d| *d) {
            return None;
        }
        let under = self.preview_rows.clone();
        let todo: Vec<AtomicBool> = before.iter().map(|d| AtomicBool::new(!d)).collect();
        let drawn = std::mem::take(&mut self.drawn);
        self.fill_changed.clear();
        self.render(&todo, (0, self.layout.canvas.w.max(0) as usize), &drawn, true);
        self.drawn = drawn;
        let filled = std::mem::take(&mut self.fill_changed);
        let changed: Vec<usize> = (0..before.len())
            .filter(|&y| {
                (!before[y] && self.drawn[y].load(Ordering::Relaxed))
                    || (self.preview_rows.get(y) == Some(&true) && under.get(y) != Some(&true))
                    || filled.binary_search(&y).is_ok()
            })
            .collect();
        let (first, last) = (*changed.first()?, *changed.last()?);
        let y0 = self.layout.canvas.y;
        Some((y0 + first as i32, y0 + last as i32 + 1))
    }

    /// The canvas's rectangle in client px.
    pub(super) fn canvas_rect(&self) -> Rect {
        self.layout.canvas
    }

    /// Draw the whole canvas again (a new zoom, new levels).
    pub(super) fn redraw(&mut self) {
        if self.waiting.is_some() {
            self.draw_waiting();
            return;
        }
        let c = self.layout.canvas;
        let Some(buf) = self.buf.as_mut() else { return };
        buf.fill(c, CANVAS);
        for d in &self.drawn {
            d.store(false, Ordering::Relaxed);
        }
        self.fallback.fill(false);
        self.preview_rows.fill(false);
        self.filled.clear();
        self.full_draws += 1;
        self.draw_new_rows();
        self.invalidate(Some(self.canvas_rect()));
    }

    /// Show the view `new`: a pan by whole device px moves the back buffer
    /// and draws the strips it uncovers; anything else draws the canvas
    /// again. True when the window should be updated now.
    pub(super) fn apply_view(&mut self, new: View) -> bool {
        let old = self.view;
        self.view = new;
        self.last_render_ms = 0.0;
        if (new.zoom, new.cx, new.cy) != (old.zoom, old.cx, old.cy) {
            self.refresh_chrome(false);
            self.zoomed_in();
        }
        if !self.frame_made || self.buf.is_none() || self.picture.is_none() || self.waiting.is_some() {
            // (While the waiting preview is shown the view changes unseen, as Python's.)
            return false;
        }
        if (new.zoom, new.cx, new.cy) == (old.zoom, old.cx, old.cy) {
            return false;
        }
        if new.zoom == old.zoom {
            // What was at device x is now at x + (old.cx - new.cx) * zoom.
            let (sx, sy) = ((old.cx - new.cx) * new.zoom, (old.cy - new.cy) * new.zoom);
            let (rx, ry) = (sx.round(), sy.round());
            if (sx - rx).abs() < 1e-6 && (sy - ry).abs() < 1e-6 && rx.abs() < 1e9 && ry.abs() < 1e9 {
                self.pan_buffer(rx as i32, ry as i32);
                return true;
            }
        }
        self.redraw();
        true
    }

    /// Move the canvas by (`sx`, `sy`) device px in the back buffer (§4.3),
    /// then draw what that uncovered.
    fn pan_buffer(&mut self, sx: i32, sy: i32) {
        let c = self.layout.canvas;
        let t = Instant::now();
        let Some(buf) = self.buf.as_mut() else { return };
        let (w, h, stride) = (buf.w, buf.h, buf.stride());
        if self.spare.as_ref().is_none_or(|s| (s.w, s.h) != (w, h)) {
            self.spare = BackBuffer::new(w, h);
        }
        match self.spare.as_mut() {
            Some(spare) => {
                // SAFETY of the aliasing: two different DIB sections.
                let src: &[u8] = buf.pixels();
                let src: &[u8] = unsafe { std::slice::from_raw_parts(src.as_ptr(), src.len()) };
                let workers = dfv_engine::work::workers_for(c.h.max(0) as usize, dfv_engine::work::DRAW_ROWS);
                render::shift_into(src, spare.pixels(), stride, c, sx, sy, workers);
                std::mem::swap(buf, spare);
            }
            // No memory for a second buffer: the move in place, on one thread.
            None => render::shift(buf.pixels(), stride, c, sx, sy),
        }
        let ch = c.h.max(0);
        let old: Vec<bool> = self.drawn.iter().map(|d| d.load(Ordering::Relaxed)).collect();
        // Row y now shows what row y - sy showed; the uncovered rows are blank.
        let moved: Vec<bool> = (0..ch).map(|y| (0..ch).contains(&(y - sy)) && old[(y - sy) as usize]).collect();
        let old_fallback = std::mem::take(&mut self.fallback);
        self.fallback = (0..ch).map(|y| (0..ch).contains(&(y - sy)) && old_fallback[(y - sy) as usize]).collect();
        // Rows showing the preview are not drawn: drawn whole again below.
        self.preview_rows = vec![false; ch as usize];
        self.filled.clear();
        if sx != 0 && sx.abs() < c.w {
            // The uncovered columns of the rows that were drawn.
            let cols = if sx > 0 { (0, sx as usize) } else { ((c.w + sx) as usize, c.w as usize) };
            let todo: Vec<AtomicBool> = moved.iter().map(|&m| AtomicBool::new(m)).collect();
            let done: Vec<AtomicBool> = moved.iter().map(|_| AtomicBool::new(false)).collect();
            self.last_render_ms += t.elapsed().as_secs_f64() * 1e3;
            self.render(&todo, cols, &done, false);
            for (d, (m, ok)) in self.drawn.iter().zip(moved.iter().zip(&done)) {
                // A row whose strip could not be drawn is drawn whole later.
                d.store(*m && ok.load(Ordering::Relaxed), Ordering::Relaxed);
            }
        } else {
            for (d, m) in self.drawn.iter().zip(&moved) {
                d.store(*m && sx == 0, Ordering::Relaxed);
            }
            self.last_render_ms += t.elapsed().as_secs_f64() * 1e3;
        }
        self.shifts += 1;
        // The uncovered rows (and any row whose bands came in meanwhile).
        let rows = self.draw_new_rows();
        let area = self.canvas_rect();
        // (What a tool draws doesn't all move with the picture.)
        if self.remote.on && !self.tools.draw() && self.win.scroll(area, sx, sy) {
            // Under Remote Desktop (§12a): the screen moved itself (a
            // screen-to-screen copy); present the strips it uncovered, the
            // rows drawn anew, and the overlays (moved with the canvas by the
            // scroll: where they were and where the scroll put them).
            self.scrolls += 1;
            for r in remote::uncovered(area, sx, sy) {
                self.invalidate(Some(r));
            }
            if let Some((y0, y1)) = rows {
                self.invalidate(Some(Rect { x: area.x, y: y0, w: area.w, h: y1 - y0 }));
            }
            let mut over: Vec<Rect> = self.arrow_rects().to_vec();
            if self.bar.visible {
                over.push(self.bar.band());
            }
            for r in over {
                for (dx, dy) in [(0, 0), (sx, sy)] {
                    self.invalidate(Some(Rect { x: r.x + dx, y: r.y + dy, w: r.w, h: r.h }));
                }
            }
        } else {
            self.invalidate(Some(area));
        }
    }

    /// New levels built (or thrown away): draw what can be drawn.
    pub(super) fn on_bands(&mut self) -> bool {
        if !self.frame_made {
            return false;
        }
        let new = self.draw_new_rows();
        let redone = self.redo_fallback();
        let changed = match (new, redone) {
            (Some(a), Some(b)) => Some((a.0.min(b.0), a.1.max(b.1))),
            (a, b) => a.or(b),
        };
        self.present_rows(changed);
        changed.is_some()
    }

    /// Draw again, from the level wanted, the rows that were drawn from level
    /// 0 because it was not built there yet. Gives the client rows changed.
    fn redo_fallback(&mut self) -> Option<(i32, i32)> {
        if self.waiting.is_some() || !self.fallback.iter().any(|f| *f) {
            return None;
        }
        if self.level() == 0 {
            // Level 0 is the level wanted now: nothing to draw again.
            self.fallback.fill(false);
            return None;
        }
        let todo: Vec<AtomicBool> = self.fallback.iter().map(|&f| AtomicBool::new(f)).collect();
        let done: Vec<AtomicBool> = todo.iter().map(|_| AtomicBool::new(false)).collect();
        self.render(&todo, (0, self.layout.canvas.w.max(0) as usize), &done, true);
        let rows: Vec<usize> = (0..done.len()).filter(|&y| done[y].load(Ordering::Relaxed)).collect();
        let (first, last) = (*rows.first()?, *rows.last()?);
        let y0 = self.layout.canvas.y;
        Some((y0 + first as i32, y0 + last as i32 + 1))
    }

    /// Make the picture's levels, once (§3.5 step 2): no memory until they
    /// are wanted (P4-6), except above 100 MP, where the builder starts now.
    pub(super) fn start_levels(&mut self) {
        let Some(p) = self.picture.as_mut() else { return };
        if p.levels_tried {
            return;
        }
        p.levels_tried = true;
        let h = p.store.header();
        let st = p.store.status();
        // (A picture held reduced: the levels below the held one, P4-13.)
        p.levels = Levels::for_frame(&p.frame, (h.deepest - h.top) as u32, st.band_h(), st.bands()).map(Arc::new);
        if let Some(l) = &p.levels {
            self.levels_cleared = l.cleared.load(Ordering::Acquire);
        }
        // (They take a third of what the picture does. Its load comes first, and needs
        // some beside it: where that would be missing, they wait to be wanted. P6-W5.)
        let rows = p.frame.stride() as u64 * p.frame.height() as u64;
        if bands::eager(h.width, h.height) && dfv_engine::sys::memory().is_none_or(|left| left >= rows / 2) {
            self.want_levels();
        }
        self.opener.set_held(self.held_bytes());
    }

    /// Canvas rows showing a nearest-row fill now (PHASE4_DESIGN 8.2; the
    /// pipe's `filled_rows`).
    pub(super) fn filled_rows(&self) -> usize {
        self.filled
            .iter()
            .zip(&self.drawn)
            .filter(|(f, d)| **f != render::NOT_FILLED && !d.load(Ordering::Relaxed))
            .count()
    }

    /// Something of the picture can be drawn: a band, or the load's coarse
    /// look (PHASE4_DESIGN 6.7), which the first frame's rule takes as a band.
    fn any_look_in(&self) -> bool {
        // A spread load (PHASE4_DESIGN 8.1) waits for its first pass, or
        // `SPREAD_WAIT` (`Status::look_in`).
        self.picture.as_ref().is_some_and(|p| p.store.status().look_in())
    }

    /// The first frame (§3.3): fit, draw what is in, present at once.
    /// True when the window should be updated now.
    pub(super) fn first_frame(&mut self) -> bool {
        if self.frame_made {
            return false;
        }
        if let Some(f) = self.first.clone() {
            match f.claim(self.opener) {
                first::Claim::Pending => return false, // Msg::First comes
                first::Claim::Ready(d) => {
                    self.first = None;
                    if self.adopt(*d) {
                        return true;
                    }
                }
                first::Claim::Mine => {
                    self.first = None;
                    self.first_miss = match f.why() {
                        "" => "claimed before the hand-over",
                        why => why,
                    };
                }
            }
        }
        if !self.new_buffer(true) {
            return false;
        }
        self.frame_made = true;
        if self.picture.is_some() {
            self.draw_new_rows();
            self.check_complete();
        } else {
            self.complete = true;
        }
        steps::stamp(steps::Step::FirstFrameDrawn);
        self.invalidate(None);
        true
    }

    /// The first frame the `dfv-first` thread drew (P4-5): taken as the back
    /// buffer when it was drawn for this picture, this client area, this DPI
    /// and the store's resets as they are; the rows that came in since are
    /// drawn here. False: the window draws the first frame itself.
    fn adopt(&mut self, d: first::Drawn) -> bool {
        let Some(p) = &self.picture else {
            self.first_miss = "no picture";
            return false;
        };
        let (w, h) = self.win.client();
        let miss = if p.token != d.token {
            "token"
        } else if self.waiting.is_some() || self.full {
            "waiting"
        } else if (w, h) != (d.target.w, d.target.h) || (d.buf.w, d.buf.h) != (w, h) {
            "size"
        } else if self.dpi() != d.target.dpi {
            "dpi"
        } else if self.layout_for(w, h) != d.layout {
            "layout"
        } else if p.store.status().resets() != d.resets {
            "resets"
        } else {
            ""
        };
        if !miss.is_empty() {
            self.first_miss = miss;
            return false;
        }
        self.layout = d.layout;
        self.buf = Some(d.buf);
        self.spare = None;
        self.drawn = d.drawn.iter().map(|&x| AtomicBool::new(x)).collect();
        self.fallback_rows += d.fallback.iter().filter(|&&f| f).count() as u64;
        self.fallback = d.fallback;
        if d.under.iter().any(|&u| u) {
            self.coarse_for = Some(p.token);
        }
        self.preview_rows = d.under;
        self.preview_rows.resize(self.drawn.len(), false);
        self.fallback_rows += d.filled.iter().filter(|&&f| f != render::NOT_FILLED).count() as u64;
        self.filled = d.filled;
        self.view = d.view;
        self.empty_text = None;
        self.scale_ms += d.ms;
        self.refresh_chrome(true);
        self.fit_bar();
        self.frame_made = true;
        self.first_adopted = true;
        self.draw_new_rows();
        self.check_complete();
        steps::stamp(steps::Step::FirstFrameDrawn);
        self.invalidate(None);
        true
    }

    /// `Msg::First`: the thread's frame is ready: the picture taken from
    /// the opener (if it is not yet) and the frame presented.
    pub(super) fn on_first(&mut self) -> bool {
        let Some(f) = self.first.clone() else { return false };
        if self.frame_made {
            return false;
        }
        let made = if f.ready() {
            self.on_opened();
            if self.picture.is_none() {
                return false;
            }
            self.first_frame()
        } else if f.over() {
            // The thread gave up: the window draws the first frame itself
            // once its rule is met (else its timers or the load's end do).
            self.first = None;
            self.first_miss = f.why();
            let due = self.loaded.is_some() || (self.first_due && self.any_look_in());
            self.picture.is_some() && due && self.first_frame()
        } else {
            false
        };
        if made && !self.complete {
            self.start_bands_timer();
        }
        made
    }

    pub(super) fn check_complete(&mut self) {
        if !self.complete && self.loaded.is_some() {
            // The load has ended: whatever could be drawn is drawn.
            self.complete = true;
        }
        self.want_sharp();
    }

    /// Look for new rows until the load ends. (Once it has ended nothing would
    /// stop this: the 30 ms of the first frame can be over later than that.)
    pub(super) fn start_bands_timer(&mut self) {
        if !self.bands_timer && self.loaded.is_none() {
            self.bands_timer = true;
            self.win.timer(BANDS_TIMER, BANDS_MS);
        }
    }

    pub(super) fn stop_bands_timer(&mut self) {
        if self.bands_timer {
            self.bands_timer = false;
            self.win.stop_timer(BANDS_TIMER);
        }
    }

    /// Present canvas rows `y0..y1` drawn anew. Under Remote Desktop at most
    /// every 33 ms (§12a): rows that come sooner are held and presented by
    /// `CAP_TIMER` once the 33 ms are over.
    pub(super) fn present_rows(&mut self, changed: Option<(i32, i32)>) {
        let Some((y0, y1)) = changed else { return };
        if !self.remote.on {
            self.rows_now(y0, y1);
            return;
        }
        let (a, b) = self.held_rows.map_or((y0, y1), |(a, b)| (a.min(y0), b.max(y1)));
        self.held_rows = Some((a, b));
        self.flush_rows();
    }

    /// The rows held back by the 33 ms rule, presented now if the 33 ms
    /// since the last rows are over, else `CAP_TIMER` is set for the rest
    /// (a timer may come a little early: it looks again). True when presented.
    fn flush_rows(&mut self) -> bool {
        let Some((y0, y1)) = self.held_rows else { return false };
        let since = self.rows_presented.map_or(f64::INFINITY, |t| t.elapsed().as_secs_f64() * 1e3);
        if since < remote::PRESENT_MS {
            if !self.cap_timer {
                self.cap_timer = true;
                let wait = (remote::PRESENT_MS - since).ceil().max(1.0) as u32;
                self.win.timer(CAP_TIMER, wait);
            }
            return false;
        }
        self.held_rows = None;
        self.rows_now(y0, y1);
        true
    }

    fn rows_now(&mut self, y0: i32, y1: i32) {
        let c = self.layout.canvas;
        self.invalidate(Some(Rect { x: c.x, y: y0, w: c.w, h: y1 - y0 }));
        self.rows_presented = Some(Instant::now());
        if self.test_mode && self.row_presents.len() < 10_000 {
            self.row_presents.push(trace::now());
        }
    }

    pub(super) fn on_timer(&mut self, id: usize) -> bool {
        match id {
            FIRST_TIMER => {
                self.win.stop_timer(FIRST_TIMER);
                self.first_due = true;
                if self.frame_made || self.picture.is_none() {
                    // Not opened yet: the open starts the band watch (on_opened).
                    return false;
                }
                if self.any_look_in() {
                    self.start_bands_timer();
                    return self.first_frame();
                }
                // Nothing in yet: the first band makes the first frame.
                self.start_bands_timer();
                false
            }
            BANDS_TIMER => {
                if self.picture.is_none() {
                    self.stop_bands_timer();
                    return false;
                }
                if !self.frame_made {
                    return self.any_look_in() && self.first_frame();
                }
                if self.remote.on {
                    // Progressive steps at most every 33 ms (§12a).
                    if self.last_tick.is_some_and(|t| t.elapsed().as_secs_f64() * 1e3 < remote::PRESENT_MS) {
                        return false;
                    }
                    self.last_tick = Some(Instant::now());
                }
                let changed = self.draw_new_rows();
                // `tick` while loading: the bar's value, the warning.
                self.refresh_chrome(false);
                if changed.is_some() {
                    self.present_rows(changed);
                    return true;
                }
                false
            }
            REST_TIMER => {
                self.rest_timer = false;
                self.win.stop_timer(REST_TIMER);
                self.rest_arrows();
                false
            }
            FADE_TIMER => {
                self.fade_tick();
                false
            }
            BUSY_TIMER => {
                self.chrome.texts.bar.phase = self.chrome.texts.bar.phase.wrapping_add(1);
                self.refresh_chrome(false);
                false
            }
            WATCH_TIMER => {
                self.watch_top();
                false
            }
            SLIDE_TIMER => {
                self.slide_tick();
                false
            }
            ACTIVATE_TIMER => {
                self.win.stop_timer(ACTIVATE_TIMER);
                self.activate();
                false
            }
            UNCLOAK_TIMER => {
                self.win.stop_timer(UNCLOAK_TIMER);
                if self.cloaked {
                    self.cloaked = false;
                    self.win.cloak(false);
                }
                false
            }
            CAP_TIMER => {
                self.cap_timer = false;
                self.win.stop_timer(CAP_TIMER);
                let presented = self.flush_rows();
                self.maybe_send_trace();
                presented
            }
            _ => false,
        }
    }

    /// Show variant b (P4-5): the window, shown without activation, is
    /// activated (once): the process was started by the foreground one, so
    /// it may take the foreground (Windows' rules for that).
    pub(super) fn activate(&mut self) {
        if !self.activate_pending {
            return;
        }
        self.activate_pending = false;
        self.win.stop_timer(ACTIVATE_TIMER);
        self.win.front();
    }

    pub(super) fn on_size(&mut self) -> bool {
        if !self.frame_made {
            #[cfg(any(test, not(windows)))]
            if let (Some(f), (w @ 1.., h @ 1..)) = (&self.first, self.win.client()) {
                f.aim(self.opener, first::Target::new(w, h, self.dpi()));
            }
            return false;
        }
        let (w, h) = self.win.client();
        if w == 0 || h == 0 {
            return false;
        }
        if self.buf.as_ref().is_some_and(|b| (b.w, b.h) == (w, h)) && self.layout == self.layout_for(w, h) {
            return false;
        }
        // In a window that keeps its size (a tool's panel comes or goes) the canvas as it
        // was stands in for the new one, with what it didn't show of the picture drawn
        // beside it: what came is there at once, and the picture is drawn when that is
        // painted, however long it takes (`on_bands`).
        let (canvas, view) = (self.layout.canvas, self.view);
        let whole = self.loaded.is_some() && self.waiting.is_none() && self.drawn.iter().all(|d| d.load(Ordering::Relaxed));
        let old = self.buf.take_if(|b| whole && (b.w, b.h) == (w, h));
        if !self.new_buffer(old.is_none()) {
            return false;
        }
        if self.waiting.is_some() {
            self.draw_waiting();
        }
        match (old, self.buf.as_mut()) {
            (Some(mut old), Some(buf)) => {
                let c = self.layout.canvas;
                let workers = dfv_engine::work::workers_for(c.h.max(0) as usize, dfv_engine::work::DRAW_ROWS);
                let had = render::stretch((&mut old, canvas, &view), buf, (c, &self.view), workers);
                // (Its memory is what the tools draw in next.)
                self.tools.over = Some(old).filter(|_| self.tools.draw());
                self.draw_beside(had);
                self.win.post(Msg::Bands);
            }
            _ => drop(self.draw_new_rows()),
        }
        self.invalidate(None);
        // The cache's views are made again for this canvas (§9).
        self.cache.set_canvas(self.cache_canvas());
        self.tell(News::Layout);
        true
    }

    /// The canvas has the picture in its part `had` (`render::stretch`): draw the rest
    /// of the picture that it shows, where the panel was. (`drawn` hears nothing of it.)
    fn draw_beside(&mut self, had: Rect) {
        let Some(g) = self.geom() else { return };
        let (x0, y0) = self.view.to_widget(0.0, 0.0, g.cw, g.ch);
        let (x1, y1) = self.view.to_widget(g.w as f64, g.h as f64, g.cw, g.ch);
        // The pixels whose middle is on the picture: before those that are there, and behind.
        let missing = |from: f64, to: f64, all: f64, at: i32, n: i32| {
            let end = |v: f64| (v - 0.5).ceil().clamp(0.0, all) as usize;
            let (from, to, at, past) = (end(from), end(to), at as usize, (at + n) as usize);
            [(from, to.min(at)), (from.max(past), to)]
        };
        let (rows, cols) = (missing(y0, y1, g.ch, had.y, had.h), missing(x0, x1, g.cw, had.x, had.w));
        let whole = |all: f64| (0, all as usize);
        for (rows, cols) in rows.map(|r| (r, whole(g.cw))).into_iter().chain(cols.map(|c| (whole(g.ch), c))) {
            if rows.0 < rows.1 && cols.0 < cols.1 {
                let todo: Vec<_> = (0..self.drawn.len()).map(|y| AtomicBool::new((rows.0..rows.1).contains(&y))).collect();
                let done: Vec<_> = todo.iter().map(|_| AtomicBool::new(false)).collect();
                self.render(&todo, cols, &done, false);
            }
        }
    }

    pub(super) fn paint(&mut self) {
        self.restyle();
        let win = self.win;
        let paint = os::Paint::begin(win);
        self.compose();
        let overlays = self.overlays();
        let presented = match (self.front(), self.frame_made) {
            (Some(buf), true) => {
                paint.show(buf, &overlays);
                true
            }
            _ => {
                // Before the first frame: the strips and the canvas, no text.
                let (w, h) = win.client();
                paint.blank(&Layout::new(w, h, style::strip_dpi(w, self.dpi())));
                false
            }
        };
        paint.flush();
        let painted = trace::now();
        paint.end();
        if !presented {
            return;
        }
        let paints = first::PAINTS.fetch_add(1, Ordering::AcqRel) + 1;
        self.last_paint = Some(painted);
        if self.cloaked {
            // Lost-paint variant b (P4-5): the window appears with its first frame.
            self.cloaked = false;
            win.cloak(false);
        }
        if self.activate_pending {
            // Show variant b (P4-5): activated once the first frame is up.
            win.post(Msg::Activate);
        }
        if self.first_paint_done.is_none() {
            self.first_paint_done = Some(painted);
            steps::stamp(steps::Step::FirstPaint);
            if self.test_mode {
                self.modules = Some(os::loaded_modules());
            }
            win.post(Msg::AfterFirst);
        }
        // The lost-paint fix (§3.4, PHASE4_DESIGN 3.7): once per window,
        // after the first picture paint, wait off-thread for the next
        // composition, then repaint the kept back buffer. With
        // `Lost::Present` (the default since FIX 1) the buffer is also
        // presented again every `first::PRESENT_TICK` until that
        // composition: a paint made while another process's first read of
        // this window's surface is blocked (the bench's `GetDC` + `BitBlt`,
        // 15 to 30 ms after the show) is dropped by Windows, so the
        // picture is put back as soon as the read lets go, not one
        // composition after `DwmFlush` returns.
        if !self.repaint_asked {
            self.repaint_asked = true;
            // Test mode (P4-5): what was presented, to be compared with the
            // screen at the next composition, before the repaint.
            let check = if self.test_mode { self.buf.as_ref().map(|b| (self.layout.canvas, b.copy_rect(self.layout.canvas))) } else { None };
            let composed = Arc::new(AtomicBool::new(false));
            if first::lost_variant() == first::Lost::Present {
                let c = composed.clone();
                if std::thread::Builder::new()
                    .name("present".into())
                    .spawn(move || {
                        first::present_until(&c, || {
                            win.post(Msg::Repaint);
                        });
                    })
                    .is_ok()
                {
                    steps::spawned();
                }
            }
            if std::thread::Builder::new()
                .name("repaint".into())
                .spawn(move || {
                    win.wait_composed();
                    composed.store(true, Ordering::Release);
                    if let Some((c, want)) = check {
                        first::check_screen(win, c, &want, painted, paints);
                    }
                    win.post(Msg::Repaint);
                })
                .is_ok()
            {
                steps::spawned();
            }
        }
        // (Rows held back by the 33 ms rule are not on screen yet.)
        let complete = self.complete && self.held_rows.is_none();
        if complete && self.full_paint_done.is_none() {
            self.full_paint_done = Some(painted);
        }
        // The picture's own line (§3.6): its first paint with rows drawn, and
        // the paint once all of it is drawn.
        let rows = self.drawn.iter().any(|d| d.load(Ordering::Relaxed));
        let error = self.picture.is_none();
        if let Some(s) = self.shot.as_mut() {
            if s.first_paint.is_none() && (rows || complete || error) {
                s.first_paint = Some(painted);
                if let Some(t) = self.tracer.as_mut() {
                    t.painted(s.seq);
                }
            }
            if complete && s.full_paint.is_none() && s.first_paint.is_some() {
                s.full_paint = Some(painted);
            }
        }
        self.maybe_send_trace();
        self.maybe_ask_real();
    }

    /// §3.5 after the first frame (what exists so far): text, the levels,
    /// drag and drop, the test pipe, then the boxes waiting (shown by the
    /// `app_events::after`, outside the handler: their modal loop paints this window).
    pub(super) fn after_first(&mut self) {
        steps::stamp(steps::Step::AfterFirstBegin);
        // 1. Fonts and text: the toolbar, the status bar, the empty canvas.
        self.text_ready = true;
        self.after_first_done = true;
        self.draw_empty_canvas();
        self.refresh_chrome(true);
        if self.empty_text.is_some() {
            self.invalidate(Some(self.canvas_rect()));
        }
        self.start_levels();
        self.picture_tools();
        // The preview cache: the picture named at start, read now if it is
        // still coming (never before the first frame, §3.2), or written.
        if let Some(path) = self.pending_path.clone() {
            if let Some(r) = &self.request {
                self.read_preview(r.token, path);
            }
        } else if let Some(p) = &self.picture {
            if self.loaded.is_none() {
                self.read_preview(p.token, p.store.header().path.clone());
            }
        }
        if self.loaded.is_some() {
            self.write_preview();
            self.start_prefetch();
        }
        // 3. Drag and drop (lazy shell32).
        self.drop_on = self.win.accept_files();
        // The taskbar's relaunch properties and ID, and the window icon (§6.10).
        let t = self.win.identify();
        if let Some(icon) = &t.icon {
            self.icons = self.win.set_icons(icon, self.win.dpi(), self.icons);
        }
        self.taskbar = Some(t);
        if self.test_mode && !self.pipe {
            self.pipe = testctl::start(self.win);
        }
        for text in std::mem::take(&mut self.pending_boxes) {
            self.queue_box(text);
        }
        self.note_memory();
        steps::stamp(steps::Step::AfterFirstEnd);
    }

    /// The window is closed (§10.1): window.ini gets the window's normal
    /// rectangle and maximised state, except in full screen (as Python's
    /// `closeEvent`), and what the tools gave for it. Nothing under
    /// `DFV_TEST_SIZE` (a test's window is not the user's place).
    pub(super) fn save_place(&mut self) {
        if self.test_size.is_some() {
            return;
        }
        let place = if self.full { None } else { self.win.place() };
        if place.is_some() || !self.tools.given.is_empty() {
            let _ = placement::write(place.as_ref(), &self.tools.given);
        }
    }
}
