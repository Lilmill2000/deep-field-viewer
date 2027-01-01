//! The previous / next arrows (PHASE3_DESIGN §6.4; `NavArrow` 336-403,
//! `Canvas` 451-482), drawn in software over the canvas.
//!
//! Two round buttons, 44 logical px, 12 px in from the canvas's left and
//! right edges, vertically centred (`_place_arrows`). They are not windows
//! (so they never take the focus) and not part of the back buffer: the
//! window's paint hands the canvas to the screen around them and each arrow,
//! blended over a copy of the pixels beneath it, on its own (`compose`), so a
//! fade never has to restore what was under it.
//!
//! The drawing follows `NavArrow.paintEvent` with an anti-aliased signed
//! distance per pixel: the disc (r = 20.5 logical px, the widget's rect
//! less 1.5 on each side) filled (70,70,76,235) pressed, (48,48,54,225) under
//! the pointer, (24,24,28,170) otherwise; its 1 px ring (255,255,255,70); the
//! chevron, a 2.4 px polyline with round caps and joins, white at 240 under
//! the pointer and 200 otherwise, `s = 44 * 0.15` from the centre shifted by
//! `s * 0.12` towards its side, points `(back, cy - s)`, `(tip, cy)`,
//! `(back, cy + s)` with tip and back at `+- s / 2`. Every alpha is times the
//! fade's opacity (QPainter.setOpacity).
//!
//! The fade (`fade_to`, a 150 ms linear QVariantAnimation): opacity moves
//! from where it is to the target; an arrow is shown (it gets clicks and is
//! drawn) from the start of a fade in until a fade out ends at 0.

use std::time::Instant;

use super::render::Rect;

/// NavArrow.SIZE, the margin, the fade and the rest (logical px, ms).
pub const SIZE: f64 = 44.0;
pub const MARGIN: f64 = 12.0;
pub const FADE_MS: f64 = 150.0;
pub const REST_MS: u32 = 1500;

/// One arrow: -1 previous, +1 next.
#[derive(Clone, Copy, Debug)]
pub struct Arrow {
    pub step: i32,
    pub opacity: f64,
    pub visible: bool,
    fade: Option<Fade>,
}

#[derive(Clone, Copy, Debug)]
struct Fade {
    from: f64,
    to: f64,
    at: Instant,
}

impl Arrow {
    pub const fn new(step: i32) -> Arrow {
        Arrow { step, opacity: 0.0, visible: false, fade: None }
    }

    /// `NavArrow.fade_to`: start a fade to `target` unless one to it runs or
    /// it is there already. True when something changed.
    pub fn fade_to(&mut self, target: f64, now: Instant) -> bool {
        let mut changed = false;
        if target > 0.0 {
            changed = !self.visible;
            self.visible = true;
        } else if !self.visible {
            return false;
        }
        match self.fade {
            Some(f) if f.to == target => return changed,
            None if self.opacity == target => return changed,
            _ => {}
        }
        self.fade = Some(Fade { from: self.opacity, to: target, at: now });
        true
    }

    /// Bring the fade up to `now`. True when the opacity or visibility changed.
    pub fn tick(&mut self, now: Instant, instant: bool) -> bool {
        let Some(f) = self.fade else { return false };
        let t = if instant { 1.0 } else { (now.duration_since(f.at).as_secs_f64() * 1e3 / FADE_MS).min(1.0) };
        let before = (self.opacity, self.visible);
        if t >= 1.0 {
            self.opacity = f.to;
            self.fade = None;
            // `fade.finished`: hidden at the end of a fade to 0.
            self.visible = self.opacity > 0.0;
        } else {
            self.opacity = f.from + (f.to - f.from) * t;
        }
        before != (self.opacity, self.visible)
    }

    pub fn fading(&self) -> bool {
        self.fade.is_some()
    }
}

/// Where the arrows are in client px, for a canvas `c` at `dpi`
/// (`_place_arrows`: `y = (height - SIZE) // 2`, left at 12, right at
/// `width - 12 - SIZE`).
pub fn rects(c: Rect, dpi: u32) -> [Rect; 2] {
    let s = dpi as f64 / 96.0;
    let size = (SIZE * s).round() as i32;
    let margin = (MARGIN * s).round() as i32;
    let y = c.y + (c.h - size).div_euclid(2);
    [Rect { x: c.x + margin, y, w: size, h: size }, Rect { x: c.x + c.w - margin - size, y, w: size, h: size }]
}

pub fn inside(r: Rect, x: i32, y: i32) -> bool {
    x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h
}

/// The state an arrow is drawn in.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    pub step: i32,
    pub opacity: f64,
    pub hot: bool,
    pub down: bool,
}

/// The distance from a point to the line from `a` to `b`.
pub fn seg_dist(px: f64, py: f64, a: (f64, f64), b: (f64, f64)) -> f64 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len2 = dx * dx + dy * dy;
    let t = if len2 > 0.0 { (((px - a.0) * dx + (py - a.1) * dy) / len2).clamp(0.0, 1.0) } else { 0.0 };
    let (qx, qy) = (a.0 + t * dx - px, a.1 + t * dy - py);
    (qx * qx + qy * qy).sqrt()
}

/// Source-over of `rgb` at `alpha` (0..1) onto a BGRX pixel.
pub fn over(px: &mut [u8], rgb: [u8; 3], alpha: f64) {
    if alpha <= 0.0 {
        return;
    }
    let a = alpha.min(1.0);
    for (i, c) in [rgb[2], rgb[1], rgb[0]].into_iter().enumerate() {
        let v = px[i] as f64 * (1.0 - a) + c as f64 * a;
        px[i] = v.round().clamp(0.0, 255.0) as u8;
    }
}

/// Draw the arrow `look` over `pix` (BGRX, `stride` bytes a row), whose
/// top-left is the arrow's rectangle `r` (client px) at `dpi`.
pub fn draw(pix: &mut [u8], stride: usize, r: Rect, dpi: u32, look: Look) {
    if look.opacity <= 0.0 {
        return;
    }
    let s = dpi as f64 / 96.0;
    let k = r.w as f64 / SIZE; // device px per logical px of the widget
    let _ = s;
    // In the arrow's own logical units (the 44 x 44 widget).
    let (cx, cy) = (SIZE / 2.0, SIZE / 2.0);
    let radius = SIZE / 2.0 - 1.5;
    let fill = if look.down {
        ([70, 70, 76], 235.0)
    } else if look.hot {
        ([48, 48, 54], 225.0)
    } else {
        ([24, 24, 28], 170.0)
    };
    let ring = ([255u8, 255, 255], 70.0);
    let chevron_a = if look.hot { 240.0 } else { 200.0 };
    let sz = SIZE * 0.15;
    let sign = if look.step > 0 { 1.0 } else { -1.0 };
    let x = cx + sign * sz * 0.12;
    let tip = x + sign * sz * 0.5;
    let back = x - sign * sz * 0.5;
    let pts = [(back, cy - sz), (tip, cy), (back, cy + sz)];
    let half_pen = 2.4 / 2.0;
    let o = look.opacity;
    // One device px in logical units: the width of the anti-aliased edge.
    let px_l = 1.0 / k;
    let cover = |d: f64| (0.5 - d / px_l).clamp(0.0, 1.0); // d < 0 inside
    for j in 0..r.h.max(0) {
        let row = &mut pix[j as usize * stride..];
        for i in 0..r.w.max(0) {
            let (lx, ly) = ((i as f64 + 0.5) / k, (j as f64 + 0.5) / k);
            let d = ((lx - cx).powi(2) + (ly - cy).powi(2)).sqrt();
            let p = &mut row[i as usize * 4..i as usize * 4 + 4];
            over(p, fill.0, fill.1 / 255.0 * o * cover(d - radius));
            // The pen, 1 px wide, centred on the ellipse's edge.
            over(p, ring.0, ring.1 / 255.0 * o * cover((d - radius).abs() - 0.5));
            let dc = seg_dist(lx, ly, pts[0], pts[1]).min(seg_dist(lx, ly, pts[1], pts[2]));
            over(p, [255, 255, 255], chevron_a / 255.0 * o * cover(dc - half_pen));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn placed_as_place_arrows() {
        let c = Rect { x: 0, y: 31, w: 900, h: 640 };
        let [l, r] = rects(c, 96);
        assert_eq!(l, Rect { x: 12, y: 31 + 298, w: 44, h: 44 });
        assert_eq!(r, Rect { x: 900 - 12 - 44, y: 31 + 298, w: 44, h: 44 });
        let [l, _] = rects(Rect { x: 0, y: 0, w: 900, h: 641 }, 96);
        assert_eq!(l.y, 298, "(height - SIZE) // 2");
        let [l, r] = rects(Rect { x: 0, y: 47, w: 1350, h: 960 }, 144);
        assert_eq!((l.x, l.w, r.x), (18, 66, 1350 - 18 - 66));
    }

    #[test]
    fn fades_as_fade_to() {
        let t0 = Instant::now();
        let mut a = Arrow::new(1);
        assert!(!a.fade_to(0.0, t0), "hidden: a fade out does nothing");
        assert!(a.fade_to(1.0, t0) && a.visible && a.opacity == 0.0);
        assert!(!a.fade_to(1.0, t0), "already fading to 1");
        a.tick(t0 + Duration::from_millis(75), false);
        assert!((a.opacity - 0.5).abs() < 1e-9, "{}", a.opacity);
        a.tick(t0 + Duration::from_millis(150), false);
        assert!(a.opacity == 1.0 && a.visible && !a.fading());
        assert!(!a.fade_to(1.0, t0), "there already");
        let t1 = t0 + Duration::from_millis(500);
        assert!(a.fade_to(0.0, t1));
        a.tick(t1 + Duration::from_millis(30), false);
        assert!(a.visible && a.opacity > 0.0 && a.opacity < 1.0);
        a.tick(t1 + Duration::from_millis(200), false);
        assert!(!a.visible && a.opacity == 0.0);
        assert!(a.fade_to(1.0, t1) && a.tick(t1, true) && a.opacity == 1.0, "instant (RDP)");
    }

    #[test]
    fn drawn_like_the_navarrow() {
        let r = Rect { x: 0, y: 0, w: 44, h: 44 };
        let base = [18u8, 16, 16, 0];
        let mut pix: Vec<u8> = (0..44 * 44).flat_map(|_| base).collect();
        draw(&mut pix, 44 * 4, r, 96, Look { step: 1, opacity: 1.0, hot: false, down: false });
        let at = |x: usize, y: usize| [pix[(y * 44 + x) * 4 + 2], pix[(y * 44 + x) * 4 + 1], pix[(y * 44 + x) * 4]];
        // Outside the disc: untouched.
        assert_eq!(at(0, 0), [16, 16, 18]);
        // Inside, off the chevron: (24,24,28) at 170 over the canvas.
        let want = |c: f64, b: f64| (b * (1.0 - 170.0 / 255.0) + c * 170.0 / 255.0).round() as u8;
        assert_eq!(at(10, 22), [want(24.0, 16.0), want(24.0, 16.0), want(28.0, 18.0)]);
        // On the chevron's tip (x = 22 + 0.792 + 3.3): near white at 200.
        let tip = at(26, 21);
        assert!(tip[0] > 150, "{tip:?}");
        // Pointing left for the previous arrow: the tip is left of centre.
        let mut left: Vec<u8> = (0..44 * 44).flat_map(|_| base).collect();
        draw(&mut left, 44 * 4, r, 96, Look { step: -1, opacity: 1.0, hot: false, down: false });
        assert!(left[(21 * 44 + 17) * 4] > 150 && left[(21 * 44 + 26) * 4] < 60);
        // Opacity 0: nothing.
        let mut none: Vec<u8> = (0..44 * 44).flat_map(|_| base).collect();
        draw(&mut none, 44 * 4, r, 96, Look { step: 1, opacity: 0.0, hot: true, down: false });
        assert!(none.chunks(4).all(|p| p == base));
    }
}
