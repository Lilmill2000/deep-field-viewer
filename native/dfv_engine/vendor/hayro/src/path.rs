use crate::{Renderer, convert_fill_rule};
use hayro_interpret::{DrawMode, DrawProps, FillRule, StrokeProps};
use kurbo::{Affine, BezPath, Point, Rect, Shape};
use std::f64::consts::SQRT_2;

const MIN_DASH_PERIOD: f32 = 0.1;

/// DFV CHANGE: a path of as few pieces as this never has too many edges (`path_in_bounds`).
pub(crate) const FEW: usize = 2000;

impl Renderer<'_> {
    pub(super) fn set_stroke_properties(&mut self, stroke_props: &StrokeProps, is_text: bool) {
        let threshold = if is_text { 0.25 } else { 1.0 };

        // Text gets a lower minimum width, since 1.0 makes it look bold at low resolutions.
        let min_factor = max_factor(self.ctx.transform());
        let mut line_width = stroke_props.line_width.max(0.01 / min_factor);
        let transformed_width = line_width * min_factor;

        if transformed_width < threshold && !self.inside_pattern {
            line_width /= transformed_width;
            line_width *= threshold;
        }

        // At most one pixel wide, round caps/joins look like square/bevel and are cheaper.
        let is_thin = transformed_width <= 1.0;
        let cap = match stroke_props.line_cap {
            kurbo::Cap::Round if is_thin => kurbo::Cap::Square,
            cap => cap,
        };
        let join = match stroke_props.line_join {
            kurbo::Join::Round if is_thin => kurbo::Join::Bevel,
            join => join,
        };

        let dash_period: f32 = stroke_props.dash_array.iter().map(|n| n.abs()).sum();
        let dash_pattern = if dash_period * min_factor >= MIN_DASH_PERIOD {
            stroke_props.dash_array.iter().map(|n| *n as f64).collect()
        } else {
            kurbo::Dashes::new()
        };

        let stroke = kurbo::Stroke {
            width: line_width as f64,
            join,
            miter_limit: stroke_props.miter_limit as f64,
            start_cap: cap,
            end_cap: cap,
            dash_pattern,
            dash_offset: stroke_props.dash_offset as f64,
        };

        self.ctx.set_stroke(stroke);
    }

    /// DFV CHANGE: a line that would fall into more dashes than anyone could tell apart is
    /// drawn whole: each dash is made, those outside of the page too.
    pub(super) fn dashes_in_bounds(&mut self, path: &BezPath) {
        const MOST: f64 = 200_000.0;
        let period: f64 = self.ctx.stroke().dash_pattern.iter().sum();
        if period <= 0.0 {
            return;
        }
        let mut last = Point::ZERO;
        let mut length = 0.0;
        let mut to = |points: &[Point], drawn: bool| {
            for p in points {
                if drawn {
                    length += last.distance(*p);
                }
                last = *p;
            }
        };
        for el in path.elements() {
            match *el {
                kurbo::PathEl::MoveTo(p) => to(&[p], false),
                kurbo::PathEl::LineTo(p) => to(&[p], true),
                kurbo::PathEl::QuadTo(a, p) => to(&[a, p], true),
                kurbo::PathEl::CurveTo(a, b, p) => to(&[a, b, p], true),
                // (At most as long as what it closes.)
                kurbo::PathEl::ClosePath => {}
            }
        }
        if !(length / period <= MOST) {
            let whole = kurbo::Stroke {
                dash_pattern: kurbo::Dashes::new(),
                ..self.ctx.stroke().clone()
            };
            self.ctx.set_stroke(whole);
        }
    }

    /// DFV CHANGE: before a path is given to vello, which draws it in one go that nothing
    /// stops and asks for the memory for all its edges at once: how many tiles of four by
    /// four pixels they go through, guessed. Too many end the work: they would take more
    /// than some seconds.
    pub(super) fn path_in_bounds(&self, path: &BezPath, stroked: bool) {
        use hayro_interpret::hayro_syntax::dfv;
        /// About 3 s. (A page of 100 megapixels has 6 million. With more, DFV draws the
        /// page in halves, each of which has fewer of them, before it gives up.)
        const MOST: f64 = 40e6;
        /// Tiles, and lines, on their way through vello.
        const EACH: f64 = 32.0;

        let dashed = stroked && self.ctx.stroke().dash_pattern.iter().sum::<f64>() > 0.0;
        if path.elements().len() < FEW && !dashed {
            return;
        }
        let tiles = self.tiles(path, *self.ctx.transform(), stroked);
        if tiles > MOST {
            // (A tile is as large on half of a page. And it isn't looked at for the rows that
            // have none of it.)
            if self.inside_pattern {
                dfv::full();
            }
            dfv::too_much();
        }
        dfv::room((tiles * EACH) as u64);
    }

    /// DFV CHANGE: the tiles that the edges of a path go through, guessed (`path_in_bounds`).
    pub(super) fn tiles(&self, path: &BezPath, transform: Affine, stroked: bool) -> f64 {
        let period: f64 = self.ctx.stroke().dash_pattern.iter().sum();
        let dashed = stroked && period > 0.0;
        let (width, height) = (self.ctx.width() as f64, self.ctx.height() as f64);
        let wide = if stroked { (self.ctx.stroke().width * max_factor(&transform) as f64).min(width + height) } else { 0.0 };
        let (mut start, mut last) = (Point::ZERO, Point::ZERO);
        let mut tiles = 0.0;
        let mut line = |p: Point, last: &mut Point| {
            let (a, b) = (transform * *last, transform * p);
            // (What is left of the page counts for the rows it goes through.)
            let high = a.y.max(b.y).min(height) - a.y.min(b.y).max(0.0);
            let across = a.x.max(b.x).min(width) - a.x.min(b.x).max(0.0);
            if high >= 0.0 {
                tiles += 1.0 + (high + across.max(0.0)) / 4.0;
            }
            if stroked {
                // Its two sides are the line's; and the corner or the end, twice.
                let dashes = if dashed { last.distance(p) / period } else { 0.0 };
                tiles += (1.0 + dashes) * wide;
                if high >= 0.0 {
                    tiles += (high + across.max(0.0)) / 4.0;
                }
            }
            *last = p;
        };
        for el in path.elements() {
            match *el {
                kurbo::PathEl::MoveTo(p) => (start, last) = (p, p),
                kurbo::PathEl::LineTo(p) => line(p, &mut last),
                kurbo::PathEl::QuadTo(a, p) => [a, p].into_iter().for_each(|p| line(p, &mut last)),
                kurbo::PathEl::CurveTo(a, b, p) => [a, b, p].into_iter().for_each(|p| line(p, &mut last)),
                kurbo::PathEl::ClosePath => line(start, &mut last),
            }
        }
        tiles
    }

    pub(super) fn stroke_path(
        &mut self,
        path: &BezPath,
        props: DrawProps<'_>,
        stroke_props: &StrokeProps,
        is_text: bool,
    ) {
        self.apply_draw_props(&props);
        self.set_stroke_properties(stroke_props, is_text);

        let stroke = self.ctx.stroke();
        let extent = stroke.width / 2.0 * stroke.miter_limit.max(SQRT_2);
        let bbox = path.control_box().inflate(extent, extent);
        if self.misses_target(props.transform.transform_rect_bbox(bbox)) {
            return;
        }

        let clip_path = self.set_paint(&props.paint, &|| path.bounding_box(), true);
        if let Some(clip_path) = clip_path.as_ref() {
            self.push_clip_path_inner(clip_path, FillRule::NonZero);
        }
        if let Some(outline) = single_segment_outline(path, self.ctx.stroke()) {
            self.ctx.set_fill_rule(convert_fill_rule(FillRule::NonZero));
            self.ctx.fill_path(&outline);
        } else {
            self.dashes_in_bounds(path); // DFV CHANGE
            self.path_in_bounds(path, true); // DFV CHANGE
            self.ctx.stroke_path(path);
        }
        if clip_path.is_some() {
            self.ctx.pop_clip();
        }
    }

    pub(super) fn fill_path(&mut self, path: &BezPath, props: DrawProps<'_>, fill_rule: FillRule) {
        self.ctx.set_fill_rule(convert_fill_rule(fill_rule));
        self.apply_draw_props(&props);

        let clip_path = self.set_paint(&props.paint, &|| path.bounding_box(), false);
        if let Some(clip_path) = clip_path.as_ref() {
            self.push_clip_path_inner(clip_path, fill_rule);
        }

        self.path_in_bounds(path, false); // DFV CHANGE
        self.ctx.fill_path(path);

        if clip_path.is_some() {
            self.ctx.pop_clip();
        }
    }

    pub(super) fn draw_path<'a>(
        &mut self,
        path: &BezPath,
        props: DrawProps<'a>,
        draw_mode: &DrawMode,
    ) {
        match draw_mode {
            DrawMode::Fill(f) => {
                Self::fill_path(self, path, props, *f);
            }
            DrawMode::Stroke(s) => {
                Self::stroke_path(self, path, props, s, false);
            }
            DrawMode::FillAndStroke(f, s) => {
                Self::fill_path(self, path, props.clone(), *f);
                Self::stroke_path(self, path, props, s, false);
            }
            DrawMode::Invisible => {}
        }
    }

    pub(super) fn draw_rect<'a>(
        &mut self,
        rect: &Rect,
        props: DrawProps<'a>,
        draw_mode: &DrawMode,
    ) {
        match draw_mode {
            DrawMode::Fill(fill_rule) => {
                self.ctx.set_fill_rule(convert_fill_rule(*fill_rule));
                self.apply_draw_props(&props);

                let clip_path = self.set_paint(&props.paint, &|| *rect, false);
                if let Some(clip_path) = clip_path.as_ref() {
                    self.push_clip_path_inner(clip_path, *fill_rule);
                }

                self.ctx.fill_rect(rect);

                if clip_path.is_some() {
                    self.ctx.pop_clip();
                }
            }
            DrawMode::Stroke(s) => {
                let path = rect.to_path(0.1);
                Self::stroke_path(self, &path, props, s, false);
            }
            DrawMode::FillAndStroke(fill_rule, stroke_props) => {
                self.draw_rect(rect, props.clone(), &DrawMode::Fill(*fill_rule));
                let path = rect.to_path(0.1);
                Self::stroke_path(self, &path, props, stroke_props, false);
            }
            DrawMode::Invisible => {}
        }
    }
}

pub(crate) fn max_factor(transform: &Affine) -> f32 {
    let scale_skew_transform = {
        let c = transform.as_coeffs();
        Affine::new([c[0], c[1], c[2], c[3], 0.0, 0.0])
    };

    let x_advance = scale_skew_transform * Point::new(1.0, 0.0);
    let y_advance = scale_skew_transform * Point::new(0.0, 1.0);

    x_advance
        .to_vec2()
        .length()
        .max(y_advance.to_vec2().length()) as f32
}

pub(crate) fn single_segment_outline(path: &BezPath, stroke: &kurbo::Stroke) -> Option<BezPath> {
    use kurbo::{Cap, PathEl};

    if !stroke.dash_pattern.is_empty() || stroke.start_cap != stroke.end_cap {
        return None;
    }

    let (p0, p1) = match path.elements() {
        [PathEl::MoveTo(p0), PathEl::LineTo(p1)] => (*p0, *p1),
        _ => return None,
    };

    let d = p1 - p0;
    let len = d.hypot();
    if len <= 0.0 || !len.is_finite() {
        return None;
    }

    let half = 0.5 * stroke.width;
    let dir = d / len;
    let n = kurbo::Vec2::new(-dir.y, dir.x) * half;
    let (a, b) = match stroke.start_cap {
        Cap::Butt => (p0, p1),
        Cap::Square => (p0 - dir * half, p1 + dir * half),
        Cap::Round => return None,
    };

    Some(BezPath::from_vec(vec![
        PathEl::MoveTo(a + n),
        PathEl::LineTo(b + n),
        PathEl::LineTo(b - n),
        PathEl::LineTo(a - n),
        PathEl::ClosePath,
    ]))
}
