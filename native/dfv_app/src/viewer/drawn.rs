//! Pictures without pixels of their own (drawings: `Header::sizeless`, P6-F19)
//! on the screen. The frame held is all of one drawn as large as the view it was
//! opened for. At any other zoom that frame stands in, made larger or smaller,
//! while the part that is seen is drawn at that very zoom off this thread
//! (`region.rs`), a pixel of it for a pixel of the screen. Nothing here waits:
//! a new zoom has the drawing under way stop.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use dfv_engine::sizeless::{same, size_at};
use dfv_engine::Header;

use super::os::Msg;
use super::region::{Have, Span, REGION_MAX};
use super::render;
use super::view::{level_for, Geom, View};
use super::App;

/// The room a picture has in the window now, for the threads that open one.
#[derive(Default)]
pub struct Canvas {
    room: Mutex<Option<(f64, f64)>>,
    told: Condvar,
}

impl Canvas {
    /// The canvas has this size from now on.
    pub fn tell(&self, g: &Geom) {
        *self.room.lock().unwrap_or_else(|p| p.into_inner()) = Some(g.room());
        self.told.notify_all();
    }

    /// The room; while the window is being made (nothing can be shown before it is
    /// there) this waits for it a moment.
    pub fn room(&self) -> (f64, f64) {
        /// Longer than any window took to be made.
        const LONGEST: Duration = Duration::from_millis(250);
        /// And then as in the window of a usual start.
        const USUAL: (f64, f64) = (1180.0, 760.0);
        let g = self.room.lock().unwrap_or_else(|p| p.into_inner());
        let g = self.told.wait_timeout_while(g, LONGEST, |room| room.is_none()).unwrap_or_else(|p| p.into_inner()).0;
        g.unwrap_or(USUAL)
    }
}

/// How the frame held is drawn from for a view of the picture.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OnFrame {
    /// The view of the frame halved `halved` times.
    pub view: View,
    pub halved: u32,
    /// Pixels of the screen to one of the frame.
    pub zoom: f64,
}

impl OnFrame {
    /// `view` of the picture of `h`, on a canvas `cw` x `ch` pixels big. (Of a
    /// picture held reduced: from its held level, `top`, or below: P4-13.)
    pub fn new(h: &Header, view: &View, (cw, ch): (f64, f64)) -> OnFrame {
        match &h.sizeless {
            Some(s) => onto(view, s.scale, (0, 0), h.held_size(), (cw, ch)),
            None => {
                let k = level_for(view.zoom, h.deepest as u32).max(h.top as u32);
                OnFrame { view: view.at_level(k), halved: k - h.top as u32, zoom: view.zoom }
            }
        }
    }
}

/// Where the first pixel of a picture drawn as large as `view` has it lies on the
/// canvas: on a whole one, and a pan by whole pixels moves it by as many.
fn corner(view: &View, (cw, ch): (f64, f64)) -> (f64, f64) {
    let at = |side: f64, c: f64| (side / 2.0 - c * view.zoom + 0.5 + 1e-6).floor();
    (at(cw, view.cx), at(ch, view.cy))
}

/// How a part `size` pixels big from column and row `from` on of the picture
/// drawn `scale` times its size is drawn for `view`.
fn onto(view: &View, scale: f64, from: (u32, u32), size: (u32, u32), (cw, ch): (f64, f64)) -> OnFrame {
    let (x0, y0) = (from.0 as f64, from.1 as f64);
    if same(scale, view.zoom) {
        // Each pixel as it is.
        let (x, y) = corner(view, (cw, ch));
        let v = View { zoom: 1.0, cx: cw / 2.0 - x - x0, cy: ch / 2.0 - y - y0, fitted: view.fitted };
        return OnFrame { view: v, halved: 0, zoom: 1.0 };
    }
    let zoom = view.zoom / scale;
    let k = level_for(zoom, size.0.min(size.1).max(1).ilog2());
    let v = View { zoom, cx: view.cx * scale - x0, cy: view.cy * scale - y0, fitted: view.fitted };
    OnFrame { view: v.at_level(k), halved: k, zoom }
}

/// What `view` shows of a picture `own` pixels big, in the pixels of that zoom
/// (`need`), and the same with a quarter of the canvas more each way, so that a
/// short pan stays inside (`wide`). None: nothing of it. Both with `EDGE` more, which
/// is never seen: a thin line may be missing from the outermost pixels of a part.
fn spans(view: &View, (cw, ch): (f64, f64), own: (u32, u32)) -> Option<(Span, Span)> {
    const EDGE: f64 = 2.0;
    let (x, y) = corner(view, (cw, ch));
    let (w, h) = size_at(own, view.zoom);
    let span = |more: f64| {
        let side = |at: f64, side: f64, all: u32| {
            let more = (side * more).floor() + EDGE;
            let to = |v: f64| v.clamp(0.0, all as f64) as u32;
            (to(-at - more), to(side - at + more))
        };
        let ((x0, x1), (y0, y1)) = (side(x, cw, w), side(y, ch, h));
        Some(Span { x0, y0, x1, y1 }).filter(|s| s.x0 < s.x1 && s.y0 < s.y1)
    };
    let need = span(0.0).filter(|s| s.bytes() <= REGION_MAX)?;
    Some((need, span(0.25).filter(|s| s.bytes() <= REGION_MAX).unwrap_or(need)))
}

/// Whether `have` holds all that `need` is of the picture `zoom` times as big.
fn holds(have: &Have, need: &Span, zoom: f64) -> bool {
    if same(have.scale, zoom) {
        return have.span.covers(need);
    }
    let f = have.scale / zoom;
    let (s, n) = (&have.span, need);
    let from = |a: u32, b: u32| a == 0 || a as f64 <= b as f64 * f;
    // (The picture ends within a pixel of where another size of it does.)
    let to = |a: u32, b: u32| a as f64 + 1.0 >= b as f64 * f;
    from(s.x0, n.x0) && from(s.y0, n.y0) && to(s.x1, n.x1) && to(s.y1, n.y1)
}

/// As far apart as two scales are.
fn off(a: f64, b: f64) -> f64 {
    (a / b).ln().abs()
}

/// What of a picture without pixels a view needs drawn, and whether it is.
struct Wants {
    token: u64,
    zoom: f64,
    need: Span,
    wide: Span,
    there: bool,
}

/// A part that takes longer than this (ms) isn't drawn wider than it is seen.
const QUICK: f64 = 200.0;

impl App {
    /// The canvas has this size (`Canvas::tell`).
    pub(super) fn tell_canvas(&self) {
        self.opener.canvas.tell(&self.cache_canvas().geom(0, 0));
    }

    fn canvas_size(&self) -> (f64, f64) {
        let c = self.layout.canvas;
        (c.w.max(0) as f64, c.h.max(0) as f64)
    }

    /// What the view needs of a picture without pixels that its frame isn't; None:
    /// nothing, or the picture has pixels.
    fn wants(&self) -> Option<Wants> {
        let p = self.picture.as_ref()?;
        let h = p.store.header();
        let zoom = self.view.zoom;
        if h.sizeless.as_ref()?.is(zoom) {
            return None;
        }
        let (need, wide) = spans(&self.view, self.canvas_size(), (h.width, h.height))?;
        let there = self.regions.of(p.token).is_some_and(|r| same(r.scale, zoom) && r.span.covers(&need));
        Some(Wants { token: p.token, zoom, need, wide, there })
    }

    /// Have what the view shows of a picture without pixels drawn as it shows it,
    /// if it isn't yet; what was being drawn for another zoom stops. (The picture
    /// itself comes first: until its load has ended nothing is asked for.)
    pub(super) fn want_sharp(&mut self) {
        let sizeless = self.picture.as_ref().is_some_and(|p| p.store.header().sizeless.is_some());
        if !sizeless || !self.frame_made || self.loaded.is_none() || self.waiting.is_some() {
            return;
        }
        let Some(w) = self.wants() else { return self.regions.stop() };
        let win = self.win;
        let Some(p) = &self.picture else { return };
        // (Wider at once for a pan, where that is quickly done.)
        let quick = self.regions.of(w.token).is_some_and(|r| same(r.scale, w.zoom) && r.ms * 2.25 <= QUICK);
        #[cfg(test)]
        let quick = quick && !self.regions.slow;
        let span = if quick { w.wide } else { w.need };
        if w.there && (!quick || w.wide == w.need || self.regions.of(w.token).is_some_and(|r| r.span != w.need)) {
            return;
        }
        // (With no memory for that, what is seen.)
        let span = if !w.there && self.regions.cant_draw(w.zoom, span) { w.need } else { span };
        self.regions.draw(w.token, &p.store, w.zoom, (w.need, span), win);
    }

    /// Draw canvas rows `todo` from the part of a picture without pixels that was
    /// drawn for this view, or for the last one while that is nearer to it than the
    /// frame is. False: from the frame, then (as any picture that has pixels).
    pub(super) fn render_sharp(&mut self, todo: &[AtomicBool], cols: (usize, usize), drawn: &[AtomicBool], whole: bool) -> bool {
        if self.picture.as_ref().is_none_or(|p| p.store.header().sizeless.is_none()) {
            return false;
        }
        let wants = self.wants();
        if wants.is_none() {
            self.regions.stop();
        } else {
            // What is drawn for another zoom has the threads no longer; what this view
            // needs is asked for once the window shows it as well as it can be now.
            self.regions.only_for(self.view.zoom);
            self.win.post(Msg::Region);
        }
        if whole {
            self.region_drawn = wants.as_ref().is_some_and(|w| w.there);
        }
        let Some(w) = wants else { return false };
        let screen = self.screen();
        let size = self.canvas_size();
        let (Some(p), Some(buf)) = (&self.picture, self.buf.as_mut()) else { return false };
        let Some(held) = &p.store.header().sizeless else { return false };
        let Some(have) = self.regions.of(w.token) else { return false };
        if !w.there && !(holds(have, &w.need, w.zoom) && off(have.scale, w.zoom) < off(held.scale, w.zoom)) {
            return false;
        }
        let t = Instant::now();
        let span = have.span;
        let (rw, rh) = (span.x1 - span.x0, span.y1 - span.y0);
        let on = onto(&self.view, have.scale, (span.x0, span.y0), (rw, rh), size);
        let row = rw as usize * 3;
        let data: &[u8] = &have.rgb;
        let rows = move |y0: u32, y1: u32| data.get(y0 as usize * row..y1 as usize * row);
        let src = match on.halved {
            0 => render::Source::new(rw, rh, row, &rows),
            k => render::Source::halved(rw, rh, row, &rows, k),
        };
        let rows_c = todo.iter().filter(|t| t.load(Ordering::Relaxed)).count();
        let workers = dfv_engine::work::draw_workers(rows_c, cols.1.saturating_sub(cols.0), on.zoom);
        let stride = buf.stride();
        render::draw_canvas_with(&src, &on.view, buf.pixels(), stride, self.layout.canvas, cols, todo, drawn, workers, screen.as_deref());
        let ms = t.elapsed().as_secs_f64() * 1e3;
        self.scale_ms += ms;
        self.last_render_ms += ms;
        true
    }

    /// A part asked for by `want_sharp` is in: shown, unless it is what is shown
    /// already with more around it.
    pub(super) fn on_sharp(&mut self) -> bool {
        let there = self.wants().is_none_or(|w| w.there);
        let came = self.regions.take_done();
        let now = came && !there && self.frame_made;
        if now {
            self.redraw();
        }
        self.want_sharp();
        now
    }

    /// The colour at (x, y) of the canvas of a picture without pixels.
    pub(super) fn drawn_colour(&self, x: i32, y: i32) -> Option<[u8; 3]> {
        let p = self.picture.as_ref()?;
        let h = p.store.header();
        let held = h.sizeless.as_ref()?;
        let size = self.canvas_size();
        let zoom = self.view.zoom;
        let (left, top) = corner(&self.view, size);
        // The pixel of the picture as large as it is seen.
        let (px, py) = (x as f64 - left, y as f64 - top);
        let all = size_at((h.width, h.height), zoom);
        if px < 0.0 || py < 0.0 || px >= all.0 as f64 || py >= all.1 as f64 {
            return None;
        }
        let sharp = self.regions.of(p.token).filter(|r| same(r.scale, zoom)).and_then(|r| r.pixel(px as u32, py as u32));
        sharp.or_else(|| {
            let of = |v: f64, all: u32| ((v + 0.5) / zoom * held.scale).min(all as f64 - 1.0) as u32;
            let (fw, fh) = h.held_size();
            let (x, y) = (of(px, fw), of(py, fh));
            let row = p.frame.ready_rows(p.store.status(), y, y + 1)?;
            row.get(x as usize * 3..x as usize * 3 + 3).map(|c| [c[0], c[1], c[2]])
        })
    }
}

#[cfg(test)]
mod tests;
