//! The size wanted of a picture, before anything of it is known (ENGINE_DESIGN 6.1):
//! "no larger than 256 x 256", say. What that comes to for a picture, and how
//! much less than all of it has to be read for it, is worked out here; nothing
//! is opened.

/// What becomes of a picture that isn't of the shape asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// All of it, no larger than the box on either side.
    Inside,
    /// It fills the box, and what hangs over is cut off, as much on either side.
    Cover,
    /// `Cover` as Imaginary has it, whatever `enlarge` says: a picture that is smaller than
    /// the box on both sides stays as it is, any other is made to fill it. (No option of
    /// 3.3.)
    Fill,
    /// All of it, pulled to the box's shape.
    Stretch,
}

/// A size wanted. Without `width` or `height` only the other side counts, and the
/// picture keeps its shape, whatever `mode` says; without both it keeps its size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Want {
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub mode: Mode,
    /// A picture smaller than that is made larger. Else no side ever is: with `Cover`
    /// and `Stretch` a side that is too short stays as long as it is.
    pub enlarge: bool,
}

/// `n * times / by`, to the nearest (a half upwards).
fn nearest(n: u32, times: u32, by: u32) -> u128 {
    let (n, times, by) = (u128::from(n), u128::from(times), u128::from(by));
    (2 * n * times + by) / (2 * by)
}

/// The same as a side: 1 at the least.
fn share(n: u32, times: u32, by: u32) -> u32 {
    u32::try_from(nearest(n, times, by)).unwrap_or(u32::MAX).max(1)
}

/// Whether `a` is a wider shape than `b`.
fn wider(a: (u32, u32), b: (u32, u32)) -> bool {
    u64::from(a.0) * u64::from(b.1) > u64::from(b.0) * u64::from(a.1)
}

impl Want {
    /// The size of the result, from the picture's true size. At least 1 x 1.
    pub fn size(&self, full: (u32, u32)) -> (u32, u32) {
        let full = (full.0.max(1), full.1.max(1));
        let least = |side: Option<u32>| side.map(|n| n.max(1));
        // (By one side: the other one is what it comes to.)
        let by_width = |w| (w, share(full.1, w, full.0));
        let by_height = |h| (share(full.0, h, full.1), h);
        let (w, h) = match (least(self.width), least(self.height)) {
            (None, None) => return full,
            (Some(w), None) => by_width(w),
            (None, Some(h)) => by_height(h),
            (Some(w), Some(h)) => match self.mode {
                Mode::Inside if wider(full, (w, h)) => by_width(w),
                Mode::Inside => by_height(h),
                Mode::Fill if full.0 < w && full.1 < h => return full,
                Mode::Fill => return (w, h),
                Mode::Cover | Mode::Stretch if self.enlarge => (w, h),
                // (Each side for itself: what there is too little of is not cut off.)
                Mode::Cover | Mode::Stretch => return (w.min(full.0), h.min(full.1)),
            },
        };
        // (Both sides grow or neither does, but for what the rounding adds.)
        if self.enlarge || w < full.0 || h < full.1 { (w, h) } else { full }
    }

    /// How many times smaller the result is than the picture, by the side that shrinks
    /// less. Under 1: it is larger.
    pub fn shrinks(&self, full: (u32, u32)) -> f64 {
        let (w, h) = self.size(full);
        (f64::from(full.0.max(1)) / f64::from(w)).min(f64::from(full.1.max(1)) / f64::from(h))
    }

    /// `Request`'s box (in pixels of the frame that is `held`, which shows all of the
    /// picture) and size: no box for all of it, and no size where the pixels held are
    /// the result's.
    pub fn request(&self, full: (u32, u32), held: (u32, u32)) -> (Option<[f64; 4]>, Option<(u32, u32)>) {
        // (A damaged file may say 0. That it has no pixels is for its reader to say.)
        let full = (full.0.max(1), full.1.max(1));
        let size = self.size(full);
        let part = match (self.mode, self.width, self.height) {
            (Mode::Cover | Mode::Fill, Some(_), Some(_)) => middle(size, full),
            _ => None,
        };
        let Some((w, h)) = part else {
            return (None, Some(size).filter(|size| *size != held));
        };
        let (held_w, held_h) = (f64::from(held.0), f64::from(held.1));
        let (w, h) = (w * held_w / f64::from(full.0), h * held_h / f64::from(full.1));
        if (w, h) == (f64::from(size.0), f64::from(size.1)) {
            // (Its pixels stay as they are, so the box begins with a whole one.)
            let (left, top) = (((held_w - w) / 2.0).floor(), ((held_h - h) / 2.0).floor());
            return (Some([left + w / 2.0, top + h / 2.0, w, h]), None);
        }
        (Some([held_w / 2.0, held_h / 2.0, w, h]), Some(size))
    }
}

/// The largest part of `full` that has the shape of `size`; None: all of it has, as near
/// as whole pixels come to that. (A side that would be none at all isn't near: of a row of
/// 1000 x 3 for 100 x 1 the middle 300 x 3 are taken, not all of it pulled together.)
fn middle(size: (u32, u32), full: (u32, u32)) -> Option<(f64, f64)> {
    let (w, h) = (f64::from(full.0), f64::from(full.1));
    let (out_w, out_h) = (f64::from(size.0), f64::from(size.1));
    if nearest(full.0, size.1, full.1) == size.0.into() || nearest(full.1, size.0, full.0) == size.1.into() {
        None
    } else if wider(full, size) {
        Some((h * out_w / out_h, h))
    } else {
        Some((w, w * out_h / out_w))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn want(width: u32, height: u32, mode: Mode, enlarge: bool) -> Want {
        let side = |n| (n > 0).then_some(n);
        Want { width: side(width), height: side(height), mode, enlarge }
    }

    #[test]
    fn inside_the_box() {
        for (full, (w, h), size) in [
            ((6000, 4000), (256, 256), (256, 171)),
            ((4000, 6000), (256, 256), (171, 256)),
            ((6000, 4000), (300, 200), (300, 200)),
            ((6000, 4000), (300, 199), (299, 199)),
            ((5202, 3464), (2048, 2048), (2048, 1364)),
            ((1000, 1000), (256, 100), (100, 100)),
            // By one side.
            ((6000, 4000), (300, 0), (300, 200)),
            ((6000, 4000), (0, 300), (450, 300)),
            ((6000, 4000), (0, 0), (6000, 4000)),
            // Half a pixel goes up.
            ((1000, 5), (100, 0), (100, 1)),
            ((1000, 15), (100, 0), (100, 2)),
            // No side becomes nothing.
            ((32768, 1), (256, 256), (256, 1)),
            ((1, 32768), (256, 256), (1, 256)),
            ((1, 1), (256, 256), (1, 1)),
            // Never larger.
            ((200, 100), (256, 256), (200, 100)),
            ((256, 256), (256, 256), (256, 256)),
            ((256, 1), (300, 0), (256, 1)),
            ((255, 300), (256, 256), (218, 256)),
        ] {
            assert_eq!(want(w, h, Mode::Inside, false).size(full), size, "{full:?} in {w} x {h}");
        }
        for (full, (w, h), size) in [((200, 100), (256, 256), (256, 128)), ((1, 1), (256, 300), (256, 256)), ((3, 1), (0, 2), (6, 2)), ((6000, 4000), (256, 256), (256, 171))] {
            assert_eq!(want(w, h, Mode::Inside, true).size(full), size, "{full:?} in {w} x {h}, or larger");
        }
    }

    #[test]
    fn over_the_box_and_pulled_to_it() {
        for mode in [Mode::Cover, Mode::Stretch] {
            for (full, (w, h), size, larger) in [
                ((6000, 4000), (256, 256), (256, 256), (256, 256)),
                ((6000, 4000), (1, 4000), (1, 4000), (1, 4000)),
                ((300, 100), (200, 200), (200, 100), (200, 200)),
                ((100, 100), (200, 50), (100, 50), (200, 50)),
                ((100, 100), (200, 300), (100, 100), (200, 300)),
                // By one side it keeps its shape.
                ((6000, 4000), (300, 0), (300, 200), (300, 200)),
                ((60, 40), (0, 80), (60, 40), (120, 80)),
            ] {
                assert_eq!(want(w, h, mode, false).size(full), size, "{mode:?} {full:?} {w} x {h}");
                assert_eq!(want(w, h, mode, true).size(full), larger, "{mode:?} {full:?} {w} x {h}, or larger");
            }
        }
    }

    /// The sizes that Imaginary gave.
    #[test]
    fn filled_as_imaginary_does() {
        let fill = |w, h| want(w, h, Mode::Fill, false);
        for ((w, h), size) in [((100, 100), (100, 100)), ((900, 900), (600, 400)), ((900, 100), (900, 100)), ((100, 900), (100, 900)), ((601, 401), (600, 400)), ((600, 900), (600, 900)), ((900, 400), (900, 400))] {
            assert_eq!(fill(w, h).size((600, 400)), size, "{w} x {h}");
        }
        assert_eq!(fill(900, 100).request((600, 400), (600, 400)), (Some([300.0, 200.0, 600.0, 200.0 / 3.0]), Some((900, 100))));
        assert_eq!(fill(900, 900).request((600, 400), (600, 400)), (None, None));
        assert_eq!(fill(900, 400).shrinks((600, 400)), 2.0 / 3.0);
    }

    #[test]
    fn how_much_smaller() {
        let inside = |w, h| want(w, h, Mode::Inside, false);
        assert_eq!(inside(1000, 0).shrinks((6000, 4000)), 4000.0 / 667.0);
        assert_eq!(inside(1500, 1500).shrinks((6000, 4000)), 4.0);
        assert_eq!(inside(9000, 9000).shrinks((6000, 4000)), 1.0);
        assert_eq!(want(12000, 0, Mode::Inside, true).shrinks((6000, 4000)), 0.5);
        // Of what is cut off nothing is asked: the picture is read at the height's scale.
        assert_eq!(want(100, 100, Mode::Cover, false).shrinks((3000, 1000)), 10.0);
        assert_eq!(want(100, 500, Mode::Stretch, false).shrinks((3000, 1000)), 2.0);
        // A row stays a row, however short it becomes.
        assert_eq!(inside(256, 256).shrinks((32768, 1)), 1.0);
    }

    #[test]
    fn what_the_writer_is_asked() {
        let full = (6000, 4000);
        assert_eq!(want(300, 300, Mode::Inside, false).request(full, full), (None, Some((300, 200))));
        assert_eq!(want(300, 300, Mode::Stretch, false).request(full, full), (None, Some((300, 300))));
        // The pixels as they are.
        for mode in [Mode::Inside, Mode::Cover, Mode::Stretch] {
            assert_eq!(want(9000, 9000, mode, false).request(full, full), (None, None), "{mode:?}");
        }
        // The middle: all of the height, and as much of the width.
        for (mode, full) in [Mode::Inside, Mode::Cover, Mode::Stretch].iter().flat_map(|&m| [(0, 0), (32, 0), (0, 32)].map(|full| (m, full))) {
            let _ = (want(200, 200, mode, true).request(full, full), want(20, 20, mode, false).request(full, full));
        }
        let cover = want(200, 200, Mode::Cover, false);
        assert_eq!(cover.request(full, full), (Some([3000.0, 2000.0, 4000.0, 4000.0]), Some((200, 200))));
        assert_eq!(cover.request((4000, 6000), (4000, 6000)), (Some([2000.0, 3000.0, 4000.0, 4000.0]), Some((200, 200))));
        // The same of a frame that holds it an eighth as large.
        assert_eq!(cover.request(full, (750, 500)), (Some([375.0, 250.0, 500.0, 500.0]), Some((200, 200))));
        assert_eq!(want(300, 300, Mode::Inside, false).request(full, (750, 500)), (None, Some((300, 200))));
        assert_eq!(want(750, 750, Mode::Inside, false).request(full, (750, 500)), (None, None), "it is there already");
        // Of the box's shape, or as near as its whole pixels are: nothing is cut off.
        assert_eq!(want(300, 200, Mode::Cover, false).request(full, full), (None, Some((300, 200))));
        assert_eq!(want(300, 200, Mode::Cover, false).request((6001, 4000), (6001, 4000)), (None, Some((300, 200))));
        // A thin picture is cut, too.
        assert_eq!(want(100, 1, Mode::Cover, false).request((1000, 3), (1000, 3)), (Some([500.0, 1.5, 300.0, 3.0]), Some((100, 1))));
        assert_eq!(want(256, 256, Mode::Cover, false).request((1, 32768), (1, 32768)), (Some([0.5, 16384.0, 1.0, 256.0]), None));
        // Cut and not resized: whole pixels, the odd one on the right.
        assert_eq!(want(200, 200, Mode::Cover, false).request((301, 100), (301, 100)), (Some([150.0, 50.0, 200.0, 100.0]), None));
    }

    /// Over many shapes: what is asked for is kept, and the box is the middle of the frame.
    #[test]
    fn any_shape() {
        let sides = [1, 2, 3, 7, 99, 100, 101, 255, 256, 257, 1000, 4096, 5202, 32767, 65535, u32::MAX];
        for (full_w, full_h) in sides.iter().flat_map(|&w| sides.map(|h| (w, h))) {
            let full = (full_w, full_h);
            for (w, h) in [0, 1, 2, 100, 256, 1365, 32768].iter().flat_map(|&w| [0, 1, 3, 100, 256, 2048, 32768].map(|h| (w, h))) {
                for (mode, enlarge) in [Mode::Inside, Mode::Cover, Mode::Stretch].iter().flat_map(|&m| [(m, false), (m, true)]) {
                    let want = want(w, h, mode, enlarge);
                    let (size, what) = (want.size(full), format!("{want:?} of {full:?}"));
                    assert!(size.0 >= 1 && size.1 >= 1, "{what}");
                    assert!(enlarge || size.0 <= full.0 && size.1 <= full.1, "{what}: {size:?} is larger");
                    if w > 0 && h > 0 {
                        assert!(size.0 <= w && size.1 <= h, "{what}: {size:?}");
                        assert!(mode != Mode::Inside || !enlarge || size.0 == w || size.1 == h, "{what}: {size:?} touches no side");
                        assert!(mode == Mode::Inside || !enlarge || size == (w, h), "{what}: {size:?}");
                    }
                    assert!(enlarge || want.shrinks(full) >= 1.0, "{what}");
                    let (box_, out) = want.request(full, full);
                    assert_eq!(out.or(box_.map(|b| (b[2] as u32, b[3] as u32))).unwrap_or(full), size, "{what}");
                    let Some([cx, cy, bw, bh]) = box_ else {
                        // (Pulled by less than half a pixel of the result.)
                        let (w, h) = (f64::from(full.0) * f64::from(size.1) / f64::from(full.1), f64::from(full.1) * f64::from(size.0) / f64::from(full.0));
                        let near = (w - f64::from(size.0)).abs() <= 0.5 || (h - f64::from(size.1)).abs() <= 0.5;
                        assert!(mode != Mode::Cover || want.width.is_none() || want.height.is_none() || near, "{what}: {size:?} of all of it");
                        continue;
                    };
                    assert_eq!(mode, Mode::Cover, "{what}");
                    let (fw, fh) = (f64::from(full.0), f64::from(full.1));
                    assert!(bw == fw || bh == fh, "{what}: {bw} x {bh}");
                    assert!(cx - bw / 2.0 >= 0.0 && cx + bw / 2.0 <= fw && cy - bh / 2.0 >= 0.0 && cy + bh / 2.0 <= fh, "{what}: {box_:?}");
                    assert!((cx - fw / 2.0).abs() <= 0.5 && (cy - fh / 2.0).abs() <= 0.5, "{what}: {box_:?}");
                    // (Across and down by the same scale.)
                    let (across, down) = (bw / f64::from(size.0), bh / f64::from(size.1));
                    assert!((across / down - 1.0).abs() < 1e-9, "{what}: {across} and {down}");
                }
            }
        }
    }
}
