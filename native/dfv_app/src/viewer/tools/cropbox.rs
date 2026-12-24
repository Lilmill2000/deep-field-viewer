//! The crop box's geometry, `imaging.CropBox` number for number (imaging.py
//! 2020-2210), with Python's order of operations. The tests hold it against
//! `tables/cropbox.txt`, which `tables/make.py` writes with `imaging.py`.
//!
//! Beyond Python (2026-12-21): a free box can't be dragged outside the picture
//! when the keys have moved or turned it while a corner was held, and it can't
//! stick (`drag_free`); a shape that is no number, or beyond a thousand million
//! to one, leaves no box without a size (Python divided by zero).

use dfv_engine::export::geometry::{axis_crop_pixels, box_extent, cos_sin, is_level};
use dfv_engine::text::round_half_even;

/// No side is dragged smaller than this, in the picture's pixels (a picture
/// that is smaller itself has a smaller box).
pub const MIN_WIDTH: f64 = 64.0;

/// A place on the box in units of its own: (-1, -1) is the top left corner,
/// (1, 0) the middle of the right edge.
pub type Grip = (f64, f64);

/// Top left, top right, bottom right, bottom left.
pub const CORNERS: [Grip; 4] = [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)];
/// Top, right, bottom, left: only a free box is dragged by them.
pub const EDGES: [Grip; 4] = [(0.0, -1.0), (1.0, 0.0), (0.0, 1.0), (-1.0, 0.0)];

/// Python's `max(1, round(x))`, for sizes in pixels.
pub fn whole(x: f64) -> u32 {
    round_half_even(x).max(1.0) as u32
}

/// `imaging.output_size`: the pixels of a print of `print` inches. `ppi` None:
/// the crop's own.
pub fn output_size(crop: (f64, f64), print: (f64, f64), ppi: Option<f64>) -> (u32, u32) {
    let crop = (whole(crop.0), whole(crop.1));
    let Some(ppi) = ppi else { return crop };
    let out = (whole(print.0 * ppi), whole(print.1 * ppi));
    // Within a pixel of the crop it is the crop: nothing is resampled for nothing.
    if out.0.abs_diff(crop.0) <= 1 && out.1.abs_diff(crop.1) <= 1 {
        return crop;
    }
    out
}

/// A shape that can be worked with (see the top of this file).
fn sound(aspect: f64) -> Option<f64> {
    (!aspect.is_nan()).then(|| aspect.max(1e-9).min(1e9))
}

/// `imaging.max_box_width`: the widest box of this shape and angle in the picture.
fn max_box_width(sw: f64, sh: f64, aspect: f64, angle: f64) -> f64 {
    let (c, s) = cos_sin(angle);
    let (c, s) = (c.abs(), s.abs());
    (sw / (c + s / aspect)).min(sh / (s + c / aspect))
}

/// A rectangle turned to any angle, kept inside the picture: of a fixed shape,
/// or free, and then `aspect` follows the shape it has.
#[derive(Clone, Debug, PartialEq)]
pub struct CropBox {
    /// The picture's size.
    pub sw: f64,
    pub sh: f64,
    /// The box's middle and size, in the picture's pixels.
    pub cx: f64,
    pub cy: f64,
    pub w: f64,
    pub h: f64,
    /// Width over height.
    pub aspect: f64,
    pub free: bool,
    /// Degrees, clockwise, from -180 up to 180.
    pub angle: f64,
}

impl CropBox {
    /// The largest box of this shape in the middle of the picture; None: free,
    /// the whole picture.
    pub fn new(sw: u32, sh: u32, aspect: Option<f64>) -> CropBox {
        let (sw, sh) = (sw.max(1) as f64, sh.max(1) as f64);
        let (cx, cy) = (sw / 2.0, sh / 2.0);
        let free = aspect.is_none();
        let aspect = aspect.and_then(sound).unwrap_or(sw / sh);
        let mut b = CropBox { sw, sh, cx, cy, w: sw, h: sh, aspect, free, angle: 0.0 };
        b.largest();
        b
    }

    /// A box `w` wide with its middle at (cx, cy), made smaller and moved as
    /// far as it must to be inside the picture.
    pub fn place(&mut self, cx: f64, cy: f64, w: f64) {
        let most = max_box_width(self.sw, self.sh, self.aspect, self.angle);
        let w = w.min(most).max(MIN_WIDTH.min(most));
        let h = w / self.aspect;
        let (ex, ey) = box_extent(w, h, self.angle);
        self.cx = cx.max(ex).min(self.sw - ex);
        self.cy = cy.max(ey).min(self.sh - ey);
        (self.w, self.h) = (w, h);
    }

    /// As large as it can be where it is. (A free box takes the picture's shape.)
    pub fn largest(&mut self) {
        if self.free {
            self.aspect = self.sw / self.sh;
        }
        self.place(self.cx, self.cy, f64::INFINITY);
    }

    pub fn centre(&mut self) {
        self.place(self.sw / 2.0, self.sh / 2.0, self.w);
    }

    /// Another shape, about as large as before; None: free, in the shape it has.
    pub fn set_aspect(&mut self, aspect: Option<f64>) {
        self.free = aspect.is_none();
        let Some(aspect) = aspect.and_then(sound) else { return };
        let area = self.w * self.h;
        self.aspect = aspect;
        self.place(self.cx, self.cy, (area * aspect).sqrt());
    }

    /// Turn it to `angle` degrees. `keep`: the middle and width it had when the
    /// turning began, so that a box that had to shrink grows again on the way back.
    pub fn set_angle(&mut self, angle: f64, keep: Option<(f64, f64, f64)>) {
        if !angle.is_finite() {
            return;
        }
        self.angle = (angle + 180.0).rem_euclid(360.0) - 180.0;
        let (cx, cy, w) = keep.unwrap_or((self.cx, self.cy, self.w));
        self.place(cx, cy, w);
    }

    /// The box's own right and down directions.
    pub fn axes(&self) -> ((f64, f64), (f64, f64)) {
        let (c, s) = cos_sin(self.angle);
        ((c, s), (-s, c))
    }

    /// Where a place on the box is in the picture.
    pub fn point(&self, (fu, fv): Grip) -> (f64, f64) {
        let ((ux, uy), (vx, vy)) = self.axes();
        let (a, b) = (fu * self.w / 2.0, fv * self.h / 2.0);
        (self.cx + a * ux + b * vx, self.cy + a * uy + b * vy)
    }

    #[cfg(test)]
    pub fn contains(&self, x: f64, y: f64) -> bool {
        let ((ux, uy), (vx, vy)) = self.axes();
        let (dx, dy) = (x - self.cx, y - self.cy);
        (dx * ux + dy * uy).abs() <= self.w / 2.0 && (dx * vx + dy * vy).abs() <= self.h / 2.0
    }

    /// The corner `grip` follows (x, y), and the one across from it stays at
    /// `anchor` (`point` of it when the drag began). The shape stays.
    pub fn drag_corner(&mut self, anchor: (f64, f64), (fu, fv): Grip, x: f64, y: f64) {
        let (ax, ay) = anchor;
        let a = self.aspect;
        let ((ux, uy), (vx, vy)) = self.axes();
        let (dx, dy) = (x - ax, y - ay);
        let w = (fu * (dx * ux + dy * uy)).max(fv * (dx * vx + dy * vy) * a);
        // From the anchor to the dragged corner, for a width of 1.
        let (gx, gy) = (fu * ux + fv * vx / a, fu * uy + fv * vy / a);
        // The widest with the anchor where it is and every corner in the picture.
        let mut most = f64::INFINITY;
        for (gx, gy) in [(fu * ux, fu * uy), (fv * vx / a, fv * vy / a), (gx, gy)] {
            for (g, start, size) in [(gx, ax, self.sw), (gy, ay, self.sh)] {
                if g > 1e-12 {
                    most = most.min((size - start) / g);
                } else if g < -1e-12 {
                    most = most.min(start / -g);
                }
            }
        }
        let w = w.max(MIN_WIDTH.min(most)).min(most);
        self.place(ax + gx * w / 2.0, ay + gy * w / 2.0, w);
    }

    /// A free box: the corner or edge `grip` follows (x, y), and the corner
    /// across from it, or the middle of the edge across, stays at `anchor`.
    /// Width and height each go as far as the picture lets them.
    pub fn drag_free(&mut self, mut anchor: (f64, f64), (fu, fv): Grip, x: f64, y: f64) {
        let ((ux, uy), (vx, vy)) = self.axes();
        let centre = |(ax, ay): (f64, f64), w: f64, h: f64| {
            (ax + (fu * ux * w + fv * vx * h) / 2.0, ay + (fu * uy * w + fv * vy * h) / 2.0)
        };
        let mut lies = self.outside(centre(anchor, self.w, self.h), self.w, self.h);
        if lies > 2e-6 {
            // The keys moved or turned the box while it was held.
            self.place(self.cx, self.cy, self.w);
            anchor = self.point((-fu, -fv));
            lies = 0.0;
        }
        // Python lets a box lie outside by 1e-6. One that does already is given
        // a hair more, and so is the second side after the first: else the last
        // digit decides whether it moves at all (Python's sticks at times).
        let hair = (self.sw + self.sh) * 1e-15;
        let slack = (lies + hair).max(1e-6);
        let fits = |w: f64, h: f64, slack: f64| self.outside(centre(anchor, w, h), w, h) <= slack;
        let (dx, dy) = (x - anchor.0, y - anchor.1);
        let want_w = if fu != 0.0 { (fu * (dx * ux + dy * uy)).max(MIN_WIDTH) } else { self.w };
        let want_h = if fv != 0.0 { (fv * (dx * vx + dy * vy)).max(MIN_WIDTH) } else { self.h };
        // One side, then the other, so that one stopped at the picture's edge
        // doesn't hold the other back.
        let w = furthest(self.w, want_w, |w| fits(w, self.h, slack));
        let h = furthest(self.h, want_h, |h| fits(w, h, slack + hair));
        (self.cx, self.cy) = centre(anchor, w, h);
        (self.w, self.h) = (w, h);
        self.aspect = w / h;
    }

    /// How far a box of this size with its middle at (cx, cy) reaches over the
    /// picture's edge; below 0: it doesn't.
    fn outside(&self, (cx, cy): (f64, f64), w: f64, h: f64) -> f64 {
        let (ex, ey) = box_extent(w, h, self.angle);
        (ex - cx).max(cx + ex - self.sw).max(ey - cy).max(cy + ey - self.sh)
    }

    /// The box as an export takes it (`export::Request::box_`).
    pub fn as_tuple(&self) -> [f64; 4] {
        [self.cx, self.cy, self.w, self.h]
    }

    /// A level box as whole pixels of the picture: x, y, width, height.
    pub fn pixels(&self) -> (u32, u32, u32, u32) {
        axis_crop_pixels(self.as_tuple(), self.sw as u32, self.sh as u32)
    }

    /// Width and height in the picture's pixels, whole ones if the box is level.
    pub fn dims(&self) -> (f64, f64) {
        if !is_level(self.angle) {
            return (self.w, self.h);
        }
        let (_, _, w, h) = self.pixels();
        (w as f64, h as f64)
    }
}

/// The size nearest `want` on the way from `have`, which is `ok`, that still is.
fn furthest(mut have: f64, mut want: f64, ok: impl Fn(f64) -> bool) -> f64 {
    if ok(want) {
        return want;
    }
    for _ in 0..40 {
        let mid = (have + want) / 2.0;
        if ok(mid) {
            have = mid;
        } else {
            want = mid;
        }
    }
    have
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(b: &CropBox) -> [f64; 5] {
        [b.cx, b.cy, b.w, b.h, b.angle]
    }

    fn inside(b: &CropBox, slack: f64) -> bool {
        CORNERS.iter().all(|&c| {
            let (x, y) = b.point(c);
            x >= -slack && x <= b.sw + slack && y >= -slack && y <= b.sh + slack
        })
    }

    /// Every line of the table (its words are explained in `tables/make.py`).
    #[test]
    fn python_has_the_same_numbers() {
        let mut b = CropBox::new(1, 1, None);
        let (mut anchor, mut grip, mut keep) = ((0.0, 0.0), (0.0, 0.0), (0.0, 0.0, 0.0));
        let (mut steps, mut worst) = (0, 0f64);
        for (n, line) in include_str!("tables/cropbox.txt").lines().enumerate() {
            let (did, want) = line.split_once("= ").unwrap_or((line, ""));
            let mut words = did.split_whitespace();
            let what = words.next().unwrap();
            // ("free" is no number.)
            let arg: Vec<Option<f64>> = words.map(|w| w.parse().ok()).collect();
            let a = |i: usize| arg[i].unwrap();
            let want: Vec<f64> = want.split_whitespace().map(|w| w.parse().unwrap()).collect();
            let mut other = Vec::new();
            match what {
                "new" => b = CropBox::new(a(0) as u32, a(1) as u32, arg[2]),
                "grab" => {
                    grip = (a(0), a(1));
                    anchor = b.point((-grip.0, -grip.1));
                    keep = (b.cx, b.cy, b.w);
                    continue;
                }
                "to" if b.free => b.drag_free(anchor, grip, a(0), a(1)),
                "to" => b.drag_corner(anchor, grip, a(0), a(1)),
                "hold" => b.set_angle(a(0), Some(keep)),
                "turn" => b.set_angle(a(0), None),
                "move" => b.place(a(0), a(1), b.w),
                "size" => b.place(b.cx, b.cy, b.w * a(0)),
                "shape" => b.set_aspect(arg[0]),
                "largest" => b.largest(),
                "centre" => b.centre(),
                "point" => {
                    let (x, y) = b.point((a(0), a(1)));
                    other = vec![x, y];
                }
                "in" => other = vec![b.contains(a(0), a(1)) as u8 as f64],
                "pixels" => {
                    let (x, y, w, h) = b.pixels();
                    assert_eq!(b.dims(), (w as f64, h as f64));
                    other = [x, y, w, h].map(f64::from).to_vec();
                }
                "output" => {
                    let (w, h) = output_size((a(0), a(1)), (a(2), a(3)), Some(a(4)).filter(|&p| p != 0.0));
                    other = vec![w as f64, h as f64];
                }
                _ => panic!("line {}: {line}", n + 1),
            }
            let is_box = other.is_empty();
            let got = if is_box { state(&b).to_vec() } else { other };
            assert_eq!(got.len(), want.len(), "line {}: {line}", n + 1);
            for (g, w) in got.iter().zip(&want) {
                worst = worst.max((g - w).abs());
                assert!((g - w).abs() <= 1e-9, "line {}: {line}: got {got:?}", n + 1);
            }
            if is_box {
                steps += ["to", "hold", "turn", "move"].contains(&what) as u32;
                // The next line starts from this one's numbers.
                (b.cx, b.cy, b.w, b.h, b.angle) = (want[0], want[1], want[2], want[3], want[4]);
                if b.free {
                    b.aspect = b.w / b.h;
                }
            }
        }
        println!("{steps} drags and turns, at most {worst:.1e} from Python's");
        assert!(steps >= 5000);
    }

    /// Numbers that look random, the same each time.
    struct Dice(u64);

    impl Dice {
        fn below(&mut self, n: usize) -> usize {
            (self.share() * n as f64) as usize
        }

        /// 0 to 1.
        fn share(&mut self) -> f64 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (self.0 >> 11) as f64 / (1u64 << 53) as f64
        }
    }

    /// Whatever is done to it, and in whatever order, with an old anchor too,
    /// the box is one of numbers and stays in the picture.
    #[test]
    fn it_never_leaves_the_picture() {
        const STEPS: usize = 200_000;
        const PICTURES: [(u32, u32); 10] = [
            (1, 1),
            (64, 64),
            (1, 100_000),
            (40_000, 40_000),
            (100_000, 1),
            (63, 65),
            (300, 200),
            (6000, 4000),
            (29_566, 14_321),
            (0, 7),
        ];
        const ODD: [f64; 9] = [0.0, -1.0, f64::NAN, f64::INFINITY, 1e-300, 1e300, 1e-5, 1e5, 1.5];
        let mut dice = Dice(4);
        for (sw, sh) in PICTURES {
            let mut b = CropBox::new(sw, sh, None);
            let mut held = (b.point(CORNERS[0]), CORNERS[2], (b.cx, b.cy, b.w));
            for step in 0..STEPS / PICTURES.len() {
                let before = b.clone();
                let wide = if dice.below(9) == 0 { 1e7 } else { 1.6 };
                let x = (dice.share() - 0.5) * wide * b.sw + b.sw / 2.0;
                let y = (dice.share() - 0.5) * wide * b.sh + b.sh / 2.0;
                let turn = (dice.share() - 0.5) * 800.0;
                let what = dice.below(16);
                match what {
                    0 | 1 => {
                        let grips = [CORNERS, EDGES][dice.below(2)];
                        let grip = grips[dice.below(4)];
                        held = (b.point((-grip.0, -grip.1)), grip, (b.cx, b.cy, b.w));
                    }
                    2..=6 if b.free => b.drag_free(held.0, held.1, x, y),
                    2..=6 => b.drag_corner(held.0, held.1, x, y),
                    7 | 8 => b.set_angle(turn, Some(held.2)),
                    9 => b.set_angle((turn / 15.0).round() * 15.0, None),
                    10 => b.set_angle([0.0, 90.0, -180.0, f64::NAN][dice.below(4)], None),
                    11 => b.place(x, y, b.w),
                    12 => b.place(b.cx, b.cy, b.w * [0.95, 1.0 / 0.95, 0.0, f64::NAN][dice.below(4)]),
                    13 => b.set_aspect((dice.below(3) != 0).then(|| ODD[dice.below(9)])),
                    14 => b.set_aspect(None),
                    _ => [CropBox::largest, CropBox::centre][dice.below(2)](&mut b),
                }
                let sane = state(&b).iter().chain([&b.aspect]).all(|v| v.is_finite()) && b.w > 0.0 && b.h > 0.0;
                assert!(sane && inside(&b, 2.1e-6), "{sw} x {sh}, step {step}, {what}: {before:?} became {b:?}");
                assert!((b.w / b.h / b.aspect - 1.0).abs() < 1e-9 && (-180.0..180.0).contains(&b.angle), "{b:?}");
                let (px, py, w, h) = b.pixels();
                assert!(w > 0 && h > 0 && px + w <= sw.max(1) && py + h <= sh, "{b:?}");
            }
        }
    }

    #[test]
    fn a_box_moved_while_it_is_dragged_stays_in_the_picture() {
        // The right edge is held; "[" turns the box under it.
        let mut b = CropBox::new(900, 600, None);
        b.drag_free(b.point((-1.0, 0.0)), (1.0, 0.0), 500.0, 0.0);
        let anchor = b.point((-1.0, 0.0));
        b.set_angle(20.0, None);
        b.drag_free(anchor, (1.0, 0.0), 700.0, 300.0);
        assert!(inside(&b, 1.1e-6), "{b:?}");
        assert!(b.free && (b.w / b.h - b.aspect).abs() < 1e-12);
    }

    /// Dragged to the picture's right edge, a box may lie outside by as much as
    /// is let pass, and by its last digit more. Its other edges still move.
    #[test]
    fn a_box_at_the_edge_of_the_picture_does_not_stick() {
        let mut b = CropBox::new(6000, 4000, None);
        (b.cx, b.w) = (3000.0000005001, 6000.000001);
        b.drag_free(b.point((0.0, -1.0)), (0.0, 1.0), 77.0, 2400.0);
        assert!((b.w - 6000.0).abs() < 2e-6 && (b.h - 2400.0).abs() < 1e-5, "{b:?}");

        // The one side ends at the picture's edge, and the other still moves.
        let mut tall = CropBox::new(6000, 4000, None);
        tall.set_angle(-1.0, None);
        (tall.cx, tall.w, tall.h) = (5933.108551656748, 63.991877276846154, 3999.4923298028843);
        let anchor = tall.point((-1.0, 1.0));
        for i in 0..500 {
            let mut b = tall.clone();
            b.drag_free(anchor, (1.0, -1.0), 3000.0 + i as f64, 2500.0 + i as f64);
            assert!(b.h < 1600.0, "{i}: {b:?}");
            b.drag_free(anchor, (1.0, -1.0), 3000.0 + i as f64, -500.0 - i as f64);
            assert!((b.h - tall.h).abs() < 1e-3, "{i}: {b:?}");
        }

        let mut dice = Dice(1);
        for _ in 0..20_000 {
            let mut b = CropBox::new(200 + dice.below(12_000) as u32, 200 + dice.below(9000) as u32, None);
            b.set_angle((dice.share() - 0.5) * 40.0, None);
            let anchor = b.point((-1.0, 0.0));
            for _ in 0..4 {
                let (x, y) = b.point((3.0 + dice.share(), 0.0));
                b.drag_free(anchor, (1.0, 0.0), x, y);
            }
            let (h, (x, y)) = (b.h, b.point((0.0, 0.2)));
            b.drag_free(b.point((0.0, -1.0)), (0.0, 1.0), x, y);
            // (A lower one ends at 64, or can't be 64.)
            assert!((b.h - h * 0.6).abs() < 1e-3 || h * 0.6 < MIN_WIDTH, "{h}: {b:?}");
        }
    }

    #[test]
    fn a_shape_that_is_no_number_leaves_the_box_as_it_was() {
        let mut b = CropBox::new(900, 600, Some(1.5));
        let before = b.clone();
        b.set_aspect(Some(f64::NAN));
        assert_eq!(b, before);
        b.set_aspect(Some(f64::INFINITY));
        assert_eq!(b.pixels().2, 900);
    }
}
