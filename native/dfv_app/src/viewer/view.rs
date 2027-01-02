//! The canvas maths of `Canvas` (deep_field_viewer.py:497-571), in device
//! pixels (PHASE3_DESIGN §6.1): fit, zoom at a point, pan, clamp, and the
//! zoom level to draw from.
//!
//! `zoom` is device pixels per image pixel (1.0 = one image pixel per screen
//! pixel, the Python app's 100%); `cx`, `cy` is the image point at the
//! canvas's centre. Python works in logical (widget) px with `zl = zoom /
//! devicePixelRatio`; here every length is device px and the logical
//! constants (the fit pad, the pan slack) are scaled by `s = dpi / 96`, which
//! gives the same `zoom`, `cx` and `cy` for the same input.

/// `Canvas.fit_zoom`'s pad, logical px (deep_field_viewer.py:512).
pub const FIT_PAD: f64 = 10.0;
/// `Canvas._clamp`'s slack, logical px (deep_field_viewer.py:555).
pub const PAN_SLACK: f64 = 40.0;
/// `MAX_ZOOM` (deep_field_viewer.py:38).
pub const MAX_ZOOM: f64 = 64.0;
/// One wheel notch (`Canvas.wheel`, 844) and the toolbar's zoom step (1400-1401).
pub const WHEEL_STEP: f64 = 1.25;
pub const ZOOM_STEP: f64 = 1.5;

/// Whether pixels are shown larger than they are (and not at 100% but for rounding).
pub fn enlarged(zoom: f64) -> bool {
    zoom > 1.0 + 1e-9
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub zoom: f64,
    pub cx: f64,
    pub cy: f64,
    pub fitted: bool,
}

impl Default for View {
    fn default() -> View {
        View { zoom: 1.0, cx: 0.0, cy: 0.0, fitted: true }
    }
}

/// What the view maths need to know of the picture and the canvas: the
/// picture's size, the canvas's size in device px, and `s` = dpi / 96.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Geom {
    pub w: u32,
    pub h: u32,
    pub cw: f64,
    pub ch: f64,
    pub s: f64,
    /// The picture has no pixels of its own: it is shown as large as there is room.
    pub grows: bool,
}

impl Geom {
    /// What there is for a fitted picture: the canvas without the pad.
    pub fn room(&self) -> (f64, f64) {
        let pad = FIT_PAD * self.s;
        (self.cw - 2.0 * pad, self.ch - 2.0 * pad)
    }

    /// The zoom that fits: `fit_zoom`, or without its end at 100%.
    pub fn fit(&self) -> f64 {
        if !self.grows || self.w == 0 || self.h == 0 {
            return fit_zoom(self.w, self.h, self.cw, self.ch, self.s);
        }
        let (w, h) = self.room();
        (w / self.w as f64).min(h / self.h as f64).max(1e-4)
    }

    /// `MAX_ZOOM`, or for an icon as much nearer as is worth it.
    fn most(&self) -> f64 {
        /// Times the fitted size.
        const NEARER: f64 = 16.0;
        if self.grows { MAX_ZOOM.max(self.fit() * NEARER) } else { MAX_ZOOM }
    }
}

/// `Canvas.fit_zoom` (509-515): the zoom at which a `w` x `h` picture fits a
/// `cw` x `ch` device-pixel canvas with `pad * s` device px all round, never
/// above 1.0 (a small picture is shown at 100%), never below 1e-4. `s` is
/// dpi / 96 (Qt's devicePixelRatio).
pub fn fit_zoom(w: u32, h: u32, cw: f64, ch: f64, s: f64) -> f64 {
    if w == 0 || h == 0 {
        return 1.0;
    }
    let pad = FIT_PAD * s;
    let z = ((cw - 2.0 * pad) / w as f64).min((ch - 2.0 * pad) / h as f64);
    z.min(1.0).max(1e-4)
}

/// `zoom` held to `[min(fit * 0.5, 0.05), MAX_ZOOM]`.
fn zoom_held(zoom: f64, g: &Geom) -> f64 {
    (g.fit() * 0.5).min(0.05).max(g.most().min(zoom))
}

impl View {
    #[cfg(test)]
    /// `Canvas.fit_view` (517-523): fit, centre, `fitted`.
    pub fn fit(w: u32, h: u32, cw: f64, ch: f64, s: f64) -> View {
        View { zoom: fit_zoom(w, h, cw, ch, s), cx: w as f64 / 2.0, cy: h as f64 / 2.0, fitted: true }
    }

    /// `fit` for a `Geom`.
    pub fn fitted(g: &Geom) -> View {
        View { zoom: g.fit(), cx: g.w as f64 / 2.0, cy: g.h as f64 / 2.0, fitted: true }
    }

    /// The view of a picture of `to` pixels that shows what this one shows of a
    /// picture of `from`: a RAW file's JPEG, and the sensor's picture in its place
    /// (P6-V13). A camera that is set to another shape cuts the JPEG alone, on two
    /// sides; and a few pixels more or less are an edge cut, not another scale.
    pub fn carried(&self, from: (u32, u32), to: (u32, u32), g: &Geom) -> View {
        if self.fitted {
            return View::fitted(g);
        }
        let near = |a: f64, b: f64, by: f64| (a / b - 1.0).abs() <= by;
        let ((fw, fh), (tw, th)) = ((from.0.max(1) as f64, from.1.max(1) as f64), (to.0.max(1) as f64, to.1.max(1) as f64));
        let (x, y) = (tw / fw, th / fh);
        let scale = match (near(x, 1.0, 0.01) && near(y, 1.0, 0.01), near(x, y, 0.025)) {
            (true, _) => 1.0,
            (_, true) => x,
            _ => x.min(y),
        };
        let mut v = View { zoom: zoom_held(self.zoom / scale, g), cx: (self.cx - fw / 2.0) * scale + tw / 2.0, cy: (self.cy - fh / 2.0) * scale + th / 2.0, fitted: false };
        v.clamp(g);
        v
    }

    /// `Canvas.to_widget` (501-503), device px relative to the canvas.
    pub fn to_widget(&self, x: f64, y: f64, cw: f64, ch: f64) -> (f64, f64) {
        ((x - self.cx) * self.zoom + cw / 2.0, (y - self.cy) * self.zoom + ch / 2.0)
    }

    /// `Canvas.to_image` (505-507).
    pub fn to_image(&self, px: f64, py: f64, cw: f64, ch: f64) -> (f64, f64) {
        ((px - cw / 2.0) / self.zoom + self.cx, (py - ch / 2.0) / self.zoom + self.cy)
    }

    /// `Canvas.set_zoom` (525-539): clamp the zoom to
    /// `[min(fit * 0.5, 0.05), MAX_ZOOM]`, keep the image point under `at`
    /// (device px from the canvas's top-left; None = the centre) where it is,
    /// no longer fitted, then `_clamp`.
    pub fn set_zoom(&mut self, zoom: f64, at: Option<(f64, f64)>, g: &Geom) {
        let zoom = zoom_held(zoom, g);
        let (ax, ay) = at.unwrap_or((g.cw / 2.0, g.ch / 2.0));
        let (ix, iy) = self.to_image(ax, ay, g.cw, g.ch);
        self.zoom = zoom;
        self.cx = ix - (ax - g.cw / 2.0) / zoom;
        self.cy = iy - (ay - g.ch / 2.0) / zoom;
        self.fitted = false;
        self.clamp(g);
    }

    /// `Canvas.pan_by` (541-549): move the view by (dx, dy) device px.
    pub fn pan_by(&mut self, dx: f64, dy: f64, g: &Geom) {
        self.cx += dx / self.zoom;
        self.cy += dy / self.zoom;
        self.fitted = false;
        self.clamp(g);
    }

    /// `Canvas._clamp` (551-562): along each axis, centred when the picture
    /// fits the canvas, else kept within `[half - slack, size - half + slack]`
    /// (`half` the canvas's half size, `slack` 40 logical px, in image px).
    pub fn clamp(&mut self, g: &Geom) {
        let z = self.zoom;
        let slack = PAN_SLACK * g.s / z;
        for (c, size, span) in [(&mut self.cx, g.w as f64, g.cw), (&mut self.cy, g.h as f64, g.ch)] {
            let half = span / 2.0 / z;
            if size * z <= span {
                *c = size / 2.0;
            } else {
                // min(max(c, lo), hi), as Python's: hi wins when lo > hi.
                *c = c.max(half - slack).min(size - half + slack);
            }
        }
    }

    /// `Canvas.resizeEvent` (564-570), after the canvas got its new size:
    /// refit when fitted, else clamp.
    pub fn resized(&mut self, g: &Geom) {
        if self.fitted {
            *self = View::fitted(g);
        } else {
            self.clamp(g);
        }
    }

    /// `Canvas.wheel` (834-844) without the crop box: `delta` in 1/120 notches,
    /// at device position `at`.
    pub fn wheel(&mut self, delta: f64, at: (f64, f64), g: &Geom) {
        self.set_zoom(self.zoom * WHEEL_STEP.powf(delta / 120.0), Some(at), g);
    }

    /// `Canvas.double_click` (846-852) without the crop box: below 0.999 to
    /// 100% at the point, else fit. (An icon that is fitted is above 100%: to that.)
    pub fn double_click(&mut self, at: (f64, f64), g: &Geom) {
        if self.zoom < 0.999 || self.fitted && self.zoom > 1.001 {
            self.set_zoom(1.0, Some(at), g);
        } else {
            *self = View::fitted(g);
        }
    }

    /// The view of level `k` (the picture halved `k` times): the same device
    /// pixels, `2**k` times the zoom, the centre in level px.
    pub fn at_level(&self, k: u32) -> View {
        let f = (1u64 << k) as f64;
        View { zoom: self.zoom * f, cx: self.cx / f, cy: self.cy / f, fitted: self.fitted }
    }
}

/// `ImageStore.level_for` (imaging.py:1906-1910): the level whose pixels are
/// at least as many as the screen's, clamped to `[0, deepest]`. Unlike
/// Python's, not clamped to `top`: for a picture held reduced (P4-13) a
/// level finer than `top` is drawn from a region of level 0 read again
/// (`region.rs`), and the held level only stands in until it is in.
pub fn level_for(zoom: f64, deepest: u32) -> u32 {
    if zoom >= 1.0 {
        return 0;
    }
    let k = ((1.0 / zoom).log2() + 1e-9).floor();
    (k.max(0.0) as u32).min(deepest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_like_canvas_fit_zoom() {
        // photo.jpg (5202 x 3464) into a 1920 x 1018 canvas at 100%.
        let z = fit_zoom(5202, 3464, 1920.0, 1018.0, 1.0);
        assert_eq!(z, ((1920.0 - 20.0) / 5202.0f64).min((1018.0 - 20.0) / 3464.0));
        assert!((z - 998.0 / 3464.0).abs() < 1e-15);
        // 150%: the pad is 15 device px.
        assert_eq!(fit_zoom(5202, 3464, 1920.0, 1018.0, 1.5), (1018.0 - 30.0) / 3464.0);
        // A small picture stays at 100%.
        assert_eq!(fit_zoom(320, 240, 1920.0, 1018.0, 1.0), 1.0);
        // Never below 1e-4, also for a canvas smaller than the pad.
        assert_eq!(fit_zoom(100_000, 100_000, 5.0, 5.0, 1.0), 1e-4);
        assert_eq!(fit_zoom(0, 10, 100.0, 100.0, 1.0), 1.0);
    }

    /// A RAW file's JPEG and the sensor's picture: what lies at the middle of the one
    /// lies at the middle of the other, and as large on the screen, wherever the view is.
    #[test]
    fn carried_to_the_sensors_picture() {
        let geom = |(w, h): (u32, u32)| Geom { w, h, cw: 1600.0, ch: 900.0, s: 1.0, grows: false };
        let jpeg = (5184, 3456);
        // As large; a few pixels more, for which nothing is scaled; mRAW and sRAW; a JPEG
        // cut to 16:9; and Sony's, which is a small one cut a little.
        for (to, from, scale) in [
            (jpeg, jpeg, 1.0),
            ((5202, 3464), jpeg, 1.0),
            ((3888, 2592), jpeg, 0.75),
            ((2592, 1728), jpeg, 0.5),
            (jpeg, (5184, 2920), 1.0),
            ((6000, 4000), (1616, 1080), 6000.0 / 1616.0),
        ] {
            let mut v = View::fitted(&geom(from));
            assert_eq!(v.carried(from, to, &geom(to)), View::fitted(&geom(to)));
            v.set_zoom(1.25, Some((700.0, 500.0)), &geom(from));
            let new = v.carried(from, to, &geom(to));
            for at in [(0.0, 0.0), (700.0, 500.0), (1600.0, 900.0)] {
                let (x, y) = v.to_image(at.0, at.1, 1600.0, 900.0);
                let (x, y) = ((x - from.0 as f64 / 2.0) * scale + to.0 as f64 / 2.0, (y - from.1 as f64 / 2.0) * scale + to.1 as f64 / 2.0);
                let on = new.to_widget(x, y, 1600.0, 900.0);
                assert!((on.0 - at.0).abs() < 1e-6 && (on.1 - at.1).abs() < 1e-6, "{to:?}: {at:?} is at {on:?}");
            }
            assert!((new.zoom - 1.25 / scale).abs() < 1e-12 && !new.fitted);
        }
        // Never closer than any other view may be.
        let mut v = View::fitted(&geom(jpeg));
        v.set_zoom(MAX_ZOOM, None, &geom(jpeg));
        assert_eq!(v.carried(jpeg, (2592, 1728), &geom((2592, 1728))).zoom, MAX_ZOOM);
    }

    #[test]
    fn fit_view_centres() {
        let v = View::fit(1919, 1079, 1600.0, 900.0, 1.0);
        assert_eq!((v.cx, v.cy, v.fitted), (959.5, 539.5, true));
        assert_eq!(v.zoom, (900.0 - 20.0) / 1079.0f64, "the height is the tighter side");
    }

    #[test]
    fn to_widget_and_to_image_round_trip() {
        let v = View { zoom: 0.37, cx: 812.25, cy: 40.5, fitted: false };
        for (x, y) in [(0.0, 0.0), (812.25, 40.5), (5000.0, 3000.0), (-3.0, 17.75)] {
            let (px, py) = v.to_widget(x, y, 1500.0, 801.0);
            let (bx, by) = v.to_image(px, py, 1500.0, 801.0);
            assert!((bx - x).abs() < 1e-9 && (by - y).abs() < 1e-9);
        }
        // The centre of the canvas is (cx, cy).
        assert_eq!(v.to_image(750.0, 400.5, 1500.0, 801.0), (812.25, 40.5));
    }

    #[test]
    fn level_for_like_python() {
        // imaging.py: 0 if zoom >= 1 else floor(log2(1 / zoom) + 1e-9), clamped.
        for (zoom, k) in [(1.0, 0), (4.0, 0), (0.999, 0), (0.5, 1), (0.5000001, 0), (0.25, 2), (0.26, 1), (0.2, 2), (0.01, 6), (1e-4, 7)] {
            assert_eq!(level_for(zoom, 7), k, "zoom {zoom}");
        }
        assert_eq!(level_for(0.01, 3), 3);
        assert_eq!(level_for(0.01, 0), 0);
        // Powers of two land on their level despite rounding (the 1e-9).
        for k in 0..8u32 {
            assert_eq!(level_for(1.0 / (1u64 << k) as f64, 7), k);
        }
    }

    /// A 6000 x 4000 picture in a 900 x 640 canvas at 100%.
    fn geom() -> Geom {
        Geom { w: 6000, h: 4000, cw: 900.0, ch: 640.0, s: 1.0, grows: false }
    }

    /// Python's set_zoom, transcribed with zl = zoom / dpr, for the check below.
    fn python_set_zoom(v: &mut View, zoom: f64, at: Option<(f64, f64)>, g: &Geom) {
        let dpr = g.s;
        let (wl, hl) = (g.cw / dpr, g.ch / dpr);
        let fit = {
            let pad = 10.0;
            let z = ((wl - 2.0 * pad) * dpr / g.w as f64).min((hl - 2.0 * pad) * dpr / g.h as f64);
            z.min(1.0).max(1e-4)
        };
        let zoom = (fit * 0.5).min(0.05).max(MAX_ZOOM.min(zoom));
        let (ax, ay) = at.unwrap_or((wl / 2.0, hl / 2.0));
        let zl = v.zoom / dpr;
        let (ix, iy) = ((ax - wl / 2.0) / zl + v.cx, (ay - hl / 2.0) / zl + v.cy);
        v.zoom = zoom;
        let zl = zoom / dpr;
        v.cx = ix - (ax - wl / 2.0) / zl;
        v.cy = iy - (ay - hl / 2.0) / zl;
        v.fitted = false;
        let slack = 40.0 / zl;
        for (c, size, span) in [(&mut v.cx, g.w as f64, wl), (&mut v.cy, g.h as f64, hl)] {
            let half = span / 2.0 / zl;
            if size * zl <= span {
                *c = size / 2.0;
            } else {
                *c = c.max(half - slack).min(size - half + slack);
            }
        }
    }

    #[test]
    fn set_zoom_keeps_the_point_and_clamps_the_zoom() {
        let g = geom();
        let mut v = View::fitted(&g);
        let fit = v.zoom;
        // The image point under (200, 100) stays there.
        let before = v.to_image(200.0, 100.0, g.cw, g.ch);
        v.set_zoom(0.5, Some((200.0, 100.0)), &g);
        assert!(!v.fitted && v.zoom == 0.5);
        let after = v.to_image(200.0, 100.0, g.cw, g.ch);
        assert!((before.0 - after.0).abs() < 1e-9 && (before.1 - after.1).abs() < 1e-9, "{before:?} {after:?}");
        // Never above 64, never below min(fit / 2, 0.05).
        v.set_zoom(1000.0, None, &g);
        assert_eq!(v.zoom, MAX_ZOOM);
        v.set_zoom(1e-6, None, &g);
        assert_eq!(v.zoom, (fit * 0.5).min(0.05));
        // A small picture: fit 1.0, the floor is 0.05.
        let small = Geom { w: 300, h: 200, ..g };
        let mut v = View::fitted(&small);
        v.set_zoom(0.001, None, &small);
        assert_eq!(v.zoom, 0.05);
        assert_eq!((v.cx, v.cy), (150.0, 100.0), "fits: centred");
    }

    #[test]
    fn clamp_with_40_px_of_slack() {
        let g = geom();
        let mut v = View { zoom: 1.0, cx: 0.0, cy: 0.0, fitted: false };
        v.clamp(&g);
        // half 450 / 320 image px, slack 40: the picture's edge 40 px in from the canvas's.
        assert_eq!((v.cx, v.cy), (410.0, 280.0));
        v.cx = 1e9;
        v.cy = 1e9;
        v.clamp(&g);
        assert_eq!((v.cx, v.cy), (6000.0 - 410.0, 4000.0 - 280.0));
        // At 150% the slack is 60 device px: 40 logical.
        let g15 = Geom { s: 1.5, ..g };
        let mut v = View { zoom: 2.0, cx: 0.0, cy: 0.0, fitted: false };
        v.clamp(&g15);
        assert_eq!((v.cx, v.cy), (450.0 / 2.0 - 30.0, 320.0 / 2.0 - 30.0));
        // Along an axis where the picture fits, centred.
        let wide = Geom { w: 6000, h: 300, ..g };
        let mut v = View { zoom: 1.0, cx: 17.0, cy: 17.0, fitted: false };
        v.clamp(&wide);
        assert_eq!((v.cx, v.cy), (410.0, 150.0));
    }

    #[test]
    fn same_numbers_as_python_at_any_scale() {
        // The device-px maths against Python's logical-px maths at 100%, 125%,
        // 150% and 200%: the same zoom, cx and cy for the same input (positions
        // given to Python in logical px).
        for s in [1.0, 1.25, 1.5, 2.0] {
            let g = Geom { w: 6000, h: 4000, cw: 900.0 * s, ch: 640.0 * s, s, grows: false };
            let mut a = View::fitted(&g);
            let mut b = a;
            for (zoom, at) in [(0.4, Some((100.0, 80.0))), (3.3, Some((700.0, 500.0))), (0.01, None), (64.0, Some((1.0, 639.0)))] {
                a.set_zoom(zoom, at.map(|(x, y): (f64, f64)| (x * s, y * s)), &g);
                python_set_zoom(&mut b, zoom, at, &g);
                for (p, q) in [(a.zoom, b.zoom), (a.cx, b.cx), (a.cy, b.cy)] {
                    assert!((p - q).abs() <= 1e-9 * q.abs().max(1.0), "s {s}: {a:?} vs {b:?}");
                }
            }
        }
    }

    #[test]
    fn pan_wheel_double_click_and_resize() {
        let g = geom();
        let mut v = View::fitted(&g);
        // Panning a fitted picture that fits: nothing moves, but it is no longer fitted.
        v.pan_by(50.0, 50.0, &g);
        assert_eq!((v.cx, v.cy, v.fitted), (3000.0, 2000.0, false));
        v.set_zoom(1.0, None, &g);
        v.pan_by(-30.0, 12.0, &g);
        assert_eq!((v.cx, v.cy), (2970.0, 2012.0));
        // One wheel notch is 1.25x at the pointer; minus one undoes it.
        let z = v.zoom;
        v.wheel(120.0, (100.0, 100.0), &g);
        assert!((v.zoom - z * 1.25).abs() < 1e-12);
        v.wheel(-120.0, (100.0, 100.0), &g);
        assert!((v.zoom - z).abs() < 1e-12 && (v.cx - 2970.0).abs() < 1e-9 && (v.cy - 2012.0).abs() < 1e-9);
        // Double-click: at 100% it fits; below 0.999 it goes to 100% at the point.
        v.double_click((10.0, 10.0), &g);
        assert!(v.fitted && v.zoom < 0.999);
        let under = v.to_image(10.0, 600.0, g.cw, g.ch);
        v.double_click((10.0, 600.0), &g);
        assert_eq!(v.zoom, 1.0);
        let now = v.to_image(10.0, 600.0, g.cw, g.ch);
        // The point stays unless the clamp moves it (here it does, horizontally).
        assert!((now.1 - under.1).abs() < 1e-9 || v.cy == 4000.0 - 280.0);
        // Resize: not fitted, clamped; fitted, refitted.
        let bigger = Geom { cw: 1200.0, ch: 900.0, ..g };
        v.cx = 0.0;
        v.resized(&bigger);
        assert_eq!(v.cx, 560.0);
        let mut f = View::fitted(&g);
        f.resized(&bigger);
        assert_eq!(f, View::fitted(&bigger));
    }

    #[test]
    fn level_views_show_the_same_place() {
        let v = View { zoom: 0.3, cx: 1234.5, cy: 678.25, fitted: false };
        for k in 0..5 {
            let l = v.at_level(k);
            let f = (1u64 << k) as f64;
            let (x, y) = v.to_image(17.0, 33.0, 900.0, 640.0);
            let (lx, ly) = l.to_image(17.0, 33.0, 900.0, 640.0);
            assert!((lx * f - x).abs() < 1e-9 && (ly * f - y).abs() < 1e-9);
        }
    }
}
