// DFV CHANGE (new file): a canvas that holds only some of its rows, for dfv_engine's bands.

pub(crate) mod fill;
mod over;
pub(crate) mod solid;

use core::cell::Cell;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicI32, Ordering};

use crate::alpha_runs::AlphaRun;
use crate::blitter::Blitter;
use crate::color::AlphaU8;
use crate::geom::ScreenIntRect;
use crate::{FillRule, LengthU32, LineCap, Paint, Path, PathStroker, PixmapMut, Stroke, Transform};

std::thread_local! {
    static STOP: Cell<Option<NonNull<AtomicI32>>> = const { Cell::new(None) };
}

/// Runs `draw`; once `stop` isn't 0 any more, the paths it fills or strokes on this thread are left
/// as far as they are drawn (one path can take seconds). The caller is to throw the canvas away.
pub fn stoppable<T>(stop: &AtomicI32, draw: impl FnOnce() -> T) -> T {
    struct Was(Option<NonNull<AtomicI32>>);
    impl Drop for Was {
        fn drop(&mut self) {
            STOP.set(self.0);
        }
    }
    let _was = Was(STOP.replace(Some(NonNull::from(stop))));
    draw()
}

/// Whether `stoppable`'s caller wants no more: asked for once for a path, then looked at for every
/// row. (For Windows and gcc each look at a value of the thread itself goes through a counter that
/// all threads share: with 16 of them that took longer than the drawing.)
///
/// Neither handed out of the crate nor kept beyond the path: it's good for as long as `stoppable`
/// runs on this thread.
pub(crate) struct Stop(Option<NonNull<AtomicI32>>);

impl Stop {
    pub fn here() -> Stop {
        Stop(STOP.get())
    }

    #[inline]
    pub fn called(&self) -> bool {
        // SAFETY: `stoppable` borrows it for longer than any path is drawn (see above).
        self.0
            .is_some_and(|stop| unsafe { stop.as_ref() }.load(Ordering::Relaxed) != 0)
    }
}

/// The rows of a canvas (or of one of its tiles) that are held in memory.
#[derive(Copy, Clone, PartialEq, Debug)]
pub(crate) struct Rows {
    pub top: u32,
    pub bottom: u32,
}

impl Rows {
    pub fn new(top: u32, count: u32) -> Self {
        Rows {
            top,
            bottom: top.saturating_add(count),
        }
    }

    /// The rows of a tile that starts at row `y` of the canvas and is `height` rows high.
    pub fn of_tile(self, y: u32, height: u32) -> Option<Rows> {
        let top = self.top.max(y);
        let bottom = self.bottom.min(y + height);
        if top >= bottom {
            return None;
        }
        Some(Rows {
            top: top - y,
            bottom: bottom - y,
        })
    }

    /// Whether everything between two heights lies outside, with room for what an anti-aliased
    /// line paints beyond its points.
    #[inline]
    pub fn misses(self, min: f32, max: f32) -> bool {
        max + 3.0 < self.top as f32 || min - 3.0 > self.bottom as f32
    }
}

/// Passes on what lies in the rows held.
pub(crate) struct RowBlitter<'a> {
    blitter: &'a mut dyn Blitter,
    rows: Rows,
}

impl<'a> RowBlitter<'a> {
    pub fn new(blitter: &'a mut dyn Blitter, rows: Rows) -> Self {
        RowBlitter { blitter, rows }
    }

    fn holds(&self, y: u32) -> bool {
        y >= self.rows.top && y < self.rows.bottom
    }

    fn part(&self, y: u32, height: LengthU32) -> Option<(u32, LengthU32)> {
        let top = y.max(self.rows.top);
        let bottom = (y + height.get()).min(self.rows.bottom);
        Some((top, LengthU32::new(bottom.checked_sub(top)?)?))
    }
}

impl Blitter for RowBlitter<'_> {
    fn blit_h(&mut self, x: u32, y: u32, width: LengthU32) {
        if self.holds(y) {
            self.blitter.blit_h(x, y, width);
        }
    }

    fn blit_anti_h(&mut self, x: u32, y: u32, aa: &mut [AlphaU8], runs: &mut [AlphaRun]) {
        if self.holds(y) {
            self.blitter.blit_anti_h(x, y, aa, runs);
        }
    }

    fn blit_v(&mut self, x: u32, y: u32, height: LengthU32, alpha: AlphaU8) {
        if let Some((y, height)) = self.part(y, height) {
            self.blitter.blit_v(x, y, height, alpha);
        }
    }

    fn blit_anti_h2(&mut self, x: u32, y: u32, alpha0: AlphaU8, alpha1: AlphaU8) {
        if self.holds(y) {
            self.blitter.blit_anti_h2(x, y, alpha0, alpha1);
        }
    }

    fn blit_anti_v2(&mut self, x: u32, y: u32, alpha0: AlphaU8, alpha1: AlphaU8) {
        match (self.holds(y), self.holds(y + 1)) {
            (true, true) => self.blitter.blit_anti_v2(x, y, alpha0, alpha1),
            (true, false) => self.blitter.blit_v(x, y, crate::math::LENGTH_U32_ONE, alpha0),
            (false, true) => self.blitter.blit_v(x, y + 1, crate::math::LENGTH_U32_ONE, alpha1),
            (false, false) => {}
        }
    }

    fn blit_rect(&mut self, rect: &ScreenIntRect) {
        let Some(height) = LengthU32::new(rect.height()) else {
            return;
        };
        if let (Some((y, height)), Some(width)) =
            (self.part(rect.y(), height), LengthU32::new(rect.width()))
        {
            self.blitter
                .blit_rect(&ScreenIntRect::from_xywh_safe(rect.x(), y, width, height));
        }
    }
}

/// DFV CHANGE: a path or the outline of a stroke where it lies on the canvas, so that it is made
/// once and drawn row by row. `fill_path` and `stroke_path` in two steps.
#[derive(Clone, Debug)]
pub struct Shape {
    path: Path,
    fill_rule: FillRule,
    /// A line too thin to have an outline: its caps and how strong it is drawn.
    hairline: Option<(LineCap, f32)>,
}

impl Shape {
    /// The inside of a path.
    pub fn fill(path: &Path, fill_rule: FillRule, transform: Transform) -> Option<Shape> {
        let path = path.clone();
        Some(Shape {
            path: if transform.is_identity() { path } else { path.transform(transform)? },
            fill_rule,
            hairline: None,
        })
    }

    /// A stroke along a path.
    pub fn stroke(path: &Path, stroke: &Stroke, anti_alias: bool, transform: Transform) -> Option<Shape> {
        if stroke.width < 0.0 {
            return None;
        }

        let res_scale = PathStroker::compute_resolution_scale(&transform);
        let dash_path;
        let path = match stroke.dash {
            Some(ref dash) => {
                dash_path = path.dash(dash, res_scale)?;
                &dash_path
            }
            None => path,
        };

        let paint = Paint {
            anti_alias,
            ..Paint::default()
        };
        if let Some(coverage) = crate::painter::treat_as_hairline(&paint, stroke, transform) {
            let mut shape = Shape::fill(path, FillRule::Winding, transform)?;
            shape.hairline = Some((stroke.line_cap, coverage));
            return Some(shape);
        }

        let mut path = path.stroke(stroke, res_scale)?;
        if !transform.is_identity() {
            path = path.transform(transform)?;
        }
        Some(Shape {
            path,
            fill_rule: FillRule::Winding,
            hairline: None,
        })
    }

    /// How many points it has.
    pub fn len(&self) -> usize {
        self.path.len()
    }

    /// Whether it has none.
    pub fn is_empty(&self) -> bool {
        self.path.is_empty()
    }
}

impl PixmapMut<'_> {
    /// DFV CHANGE: draws a shape made for this canvas with the same `transform`, which is now for
    /// the paint.
    pub fn draw_shape(&mut self, shape: &Shape, paint: &Paint, transform: Transform) {
        let mut paint = paint.clone();
        match shape.hairline {
            None => {
                if !transform.is_identity() {
                    paint.shader.transform(transform);
                }
                self.fill_path(&shape.path, &paint, shape.fill_rule, Transform::identity(), None);
            }
            Some((cap, coverage)) => {
                if coverage != 1.0 && paint.blend_mode.should_pre_scale_coverage() {
                    let scale = (coverage * 256.0) as i32;
                    let new_alpha = (255 * scale) >> 8;
                    paint.shader.apply_opacity(new_alpha as f32 / 255.0);
                }
                if !transform.is_identity() {
                    paint.shader.transform(transform);
                }
                self.hairlines(&shape.path, &paint, cap);
            }
        }
    }
}
