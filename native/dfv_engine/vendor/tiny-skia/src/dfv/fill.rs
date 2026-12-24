// Copyright 2006 The Android Open Source Project
// Copyright 2020 Yevhenii Reizner
//
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

// DFV CHANGE (new file): the filling of paths, in place of scan/path.rs, scan/path_aa.rs and the
// edge builder. The edges, their order and the coverage are upstream's to the last bit; what is
// new is that
//   - only rows `Rows` are walked and only the edges that meet them are made;
//   - the edges crossed by a row lie side by side in memory, not in a linked list, and those still
//     to come are sorted by a key;
//   - a row's coverage is kept as its changes, not as runs that are searched and split;
//   - the buffers stay with the thread.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::cell::Cell;
use core::convert::TryFrom;

#[cfg(all(not(feature = "std"), feature = "no-std-float"))]
use tiny_skia_path::NoStdFloat;
use tiny_skia_path::SaturateCast;

use super::{Rows, Stop};
use crate::edge::{CubicEdge, Edge, LineEdge, QuadraticEdge};
use crate::edge_builder::{edge_iter, Combine, PathEdge, ShiftedIntRect};
use crate::edge_clipper::EdgeClipperIter;
use crate::fixed_point::{fdot16, fdot6, FDot16};
use crate::geom::{IntRectExt, ScreenIntRect};
use crate::math::left_shift;
use crate::path_geometry;
use crate::{FillRule, IntRect, Path, Point, Rect};

/// Takes the pixels of a shape.
pub(crate) trait Spans {
    /// `len` pixels from `x` of row `y` on, covered by `alpha` (1 to 255).
    fn span(&mut self, x: u32, y: u32, len: u32, alpha: u8);
}

/// controls how much we super-sample
const SHIFT: u32 = 2;
const SCALE: u32 = 1 << SHIFT;
const MASK: u32 = SCALE - 1;

/// Fills a path that lies on the canvas, with soft edges.
pub(crate) fn fill_path_aa(
    path: &Path,
    fill_rule: FillRule,
    clip: &ScreenIntRect,
    rows: Rows,
    out: &mut impl Spans,
) {
    let bounds = path.bounds();
    // (Most of a band's paths end here.)
    if rows.misses(bounds.top(), bounds.bottom()) {
        return;
    }

    // Unlike `path.bounds.to_rect()?.round_out()`,
    // this method rounds out first and then converts into a Rect.
    let ir = Rect::from_ltrb(
        bounds.left().floor(),
        bounds.top().floor(),
        bounds.right().ceil(),
        bounds.bottom().ceil(),
    )
    .and_then(|r| r.round_out());
    let Some(ir) = ir else { return };
    let Some(clipped_ir) = ir.intersect(&clip.to_int_rect()) else {
        return;
    };
    if clipped_ir.bottom() <= rows.top as i32 || clipped_ir.top() >= rows.bottom as i32 {
        return;
    }

    // If the intersection of the path bounds and the clip bounds
    // will overflow 32767 when << by SHIFT, we can't supersample,
    // so draw without antialiasing.
    if rect_overflows_short_shift(&clipped_ir, SHIFT as i32) != 0 {
        fill_path(path, fill_rule, clip, rows, out);
        return;
    }

    // Our antialiasing can't handle a clip larger than 32767.
    const MAX_CLIP_COORD: u32 = 32767;
    if clip.right() > MAX_CLIP_COORD || clip.bottom() > MAX_CLIP_COORD {
        return;
    }

    let contained = ir
        .to_screen_int_rect()
        .is_some_and(|bounds| clip.contains(&bounds));
    let Some(area) = clipped_ir.to_screen_int_rect() else {
        return;
    };

    with_buffers(|buffers| {
        buffers.cover.start(area.width() as usize);
        let mut lines = SoftRows {
            out,
            cover: &mut buffers.cover,
            left: area.left(),
            width: area.width() << SHIFT,
            row: u32::MAX,
        };
        fill_lines(
            path,
            fill_rule,
            clip,
            (ir.top(), ir.bottom()),
            SHIFT as i32,
            contained,
            rows,
            &mut buffers.edges,
            &mut lines,
        );
        lines.flush();
    });
}

/// Fills a path that lies on the canvas, with hard edges.
pub(crate) fn fill_path(
    path: &Path,
    fill_rule: FillRule,
    clip: &ScreenIntRect,
    rows: Rows,
    out: &mut impl Spans,
) {
    let Some(ir) = conservative_round_to_int(&path.bounds()) else {
        return;
    };
    let contained = ir
        .to_screen_int_rect()
        .is_some_and(|bounds| clip.contains(&bounds));
    with_buffers(|buffers| {
        let mut lines = HardRows {
            out,
            right: clip.right(),
        };
        fill_lines(
            path,
            fill_rule,
            clip,
            (ir.y(), ir.bottom()),
            0,
            contained,
            rows,
            &mut buffers.edges,
            &mut lines,
        );
    });
}

// Would any of the coordinates of this rectangle not fit in a short,
// when left-shifted by shift?
fn rect_overflows_short_shift(rect: &IntRect, shift: i32) -> i32 {
    overflows_short_shift(rect.left(), shift)
        | overflows_short_shift(rect.top(), shift)
        | overflows_short_shift(rect.right(), shift)
        | overflows_short_shift(rect.bottom(), shift)
}

fn overflows_short_shift(value: i32, shift: i32) -> i32 {
    let s = 16 + shift;
    (left_shift(value, s) >> s) - value
}

// Conservative rounding function, which effectively nudges the int-rect to be slightly larger
// than Rect::round() might have produced. This is a safety-net for the scan-converter, which
// inspects the returned int-rect, and may disable clipping (for speed) if it thinks all of the
// edges will fit inside the clip's bounds. The scan-converter introduces slight numeric errors
// due to accumulated += of the slope, so this function is used to return a conservatively large
// int-bounds, and thus we will only disable clipping if we're sure the edges will stay in-bounds.
fn conservative_round_to_int(src: &Rect) -> Option<IntRect> {
    const BIAS: f64 = 0.5 + 1.5 / fdot6::ONE as f64;
    let down = |x: f32| i32::saturate_from((x as f64 - BIAS).ceil());
    let up = |x: f32| i32::saturate_from((x as f64 + BIAS).floor());
    // We must use `from_ltrb`, otherwise rounding will be incorrect.
    IntRect::from_ltrb(
        down(src.left()),
        down(src.top()),
        up(src.right()),
        up(src.bottom()),
    )
}

// What the walk gives, row by row.

trait Lines {
    /// Row `y` is inside from `left` to `right`.
    fn line(&mut self, left: i32, right: i32, y: u32);
}

struct HardRows<'a, S> {
    out: &'a mut S,
    right: u32,
}

impl<S: Spans> Lines for HardRows<'_, S> {
    #[inline(always)]
    fn line(&mut self, left: i32, right: i32, y: u32) {
        let left = left.max(0) as u32;
        let right = (right.max(0) as u32).min(self.right);
        if left < right {
            self.out.span(left, y, right - left, 255);
        }
    }
}

/// Rows four times as fine, each pixel's coverage added up.
struct SoftRows<'a, S> {
    out: &'a mut S,
    cover: &'a mut Cover,
    /// The first pixel of the shape, and its width in fine columns.
    left: u32,
    width: u32,
    /// The row being added up.
    row: u32,
}

impl<S: Spans> SoftRows<'_, S> {
    fn flush(&mut self) {
        if self.row != u32::MAX {
            let (left, row) = (self.left, self.row);
            let out = &mut *self.out;
            self.cover.take(|x, len, alpha| out.span(left + x, row, len, alpha));
        }
    }
}

impl<S: Spans> Lines for SoftRows<'_, S> {
    #[inline(always)]
    fn line(&mut self, left: i32, right: i32, y: u32) {
        let row = y >> SHIFT;
        if row != self.row {
            self.flush();
            self.row = row;
        }

        // (An edge can come out a trace beyond the bounds of its path.)
        let origin = (self.left << SHIFT) as i32;
        let a = left.saturating_sub(origin).max(0) as u32;
        let b = (right.saturating_sub(origin).max(0) as u32).min(self.width);
        if a >= b {
            return;
        }

        // A pixel covered in all of its 16 places comes to 256, which is 255: the last fine row
        // of a pixel adds one less where it goes right through.
        let through = 64 - (((y & MASK) + 1) >> SHIFT) as i16;
        let (first, last) = ((a >> SHIFT) as usize, (b >> SHIFT) as usize);
        let (fa, fb) = ((a & MASK) as i16, (b & MASK) as i16);
        if first == last {
            self.cover.change(first, (fb - fa) * 16);
            self.cover.change(first + 1, (fa - fb) * 16);
        } else {
            let start = if fa == 0 { through } else { (4 - fa) * 16 };
            self.cover.change(first, start);
            self.cover.change(first + 1, through - start);
            self.cover.change(last, fb * 16 - through);
            self.cover.change(last + 1, -fb * 16);
        }
    }
}

/// The coverage of a row of pixels as its changes from one to the next.
#[derive(Default)]
struct Cover {
    changes: Vec<i16>,
    /// Which of them there are, a bit each.
    marks: Vec<u64>,
    from: usize,
    to: usize,
}

impl Cover {
    fn start(&mut self, width: usize) {
        // (All zero between rows, so what is there can stay.)
        if self.changes.len() < width + 2 {
            self.changes.resize(width + 2, 0);
            self.marks.resize((width + 2).div_ceil(64), 0);
        }
        self.from = usize::MAX;
        self.to = 0;
    }

    #[inline(always)]
    fn change(&mut self, at: usize, by: i16) {
        self.changes[at] += by;
        let word = at / 64;
        self.marks[word] |= 1 << (at % 64);
        self.from = self.from.min(word);
        self.to = self.to.max(word + 1);
    }

    /// Hands out the row (first pixel, number, coverage) and empties it.
    #[inline(always)]
    fn take(&mut self, mut each: impl FnMut(u32, u32, u8)) {
        let mut sum = 0i16;
        let mut start = 0usize;
        for word in self.from..self.to {
            let mut marks = core::mem::take(&mut self.marks[word]);
            while marks != 0 {
                let at = word * 64 + marks.trailing_zeros() as usize;
                marks &= marks - 1;
                let by = core::mem::take(&mut self.changes[at]);
                if by == 0 {
                    continue;
                }
                if sum > 0 {
                    each(start as u32, (at - start) as u32, sum.min(255) as u8);
                }
                sum += by;
                start = at;
            }
        }
        self.from = usize::MAX;
        self.to = 0;
    }
}

// The edges.

/// An edge, or the present piece of a curve, as it is walked.
#[derive(Copy, Clone)]
struct Side {
    x: FDot16,
    dx: FDot16,
    first_y: i32,
    last_y: i32,
    winding: i32,
    /// The curve it is a piece of, `NONE` for a line.
    curve: u32,
}

const NONE: u32 = u32::MAX;

impl Side {
    fn of(line: &LineEdge, curve: u32) -> Side {
        Side {
            x: line.x,
            dx: line.dx,
            first_y: line.first_y,
            last_y: line.last_y,
            winding: i32::from(line.winding),
            curve,
        }
    }
}

/// Moves a curve on to its next piece.
fn next_piece(curve: &mut Edge) -> bool {
    match curve {
        Edge::Quadratic(quad) => quad.curve_count > 0 && quad.update(),
        Edge::Cubic(cubic) => cubic.curve_count < 0 && cubic.update(),
    }
}

/// What stays with a thread from path to path.
#[derive(Default)]
struct Buffers {
    edges: Edges,
    cover: Cover,
}

#[derive(Default)]
struct Edges {
    sides: Vec<Side>,
    curves: Vec<Edge>,
    /// The order the edges come in: first row and x, then the place in `sides`.
    order: Vec<(u64, u32)>,
    /// The edges the present row crosses, from left to right.
    crossed: Vec<Side>,
    /// The curves of `crossed`.
    moving: Vec<Edge>,
    /// An edge was left out since the last one: the next is then not joined to that one, as it
    /// would not have been.
    skipped: bool,
}

fn with_buffers(work: impl FnOnce(&mut Buffers)) {
    std::thread_local! {
        static BUFFERS: Cell<Option<Box<Buffers>>> = const { Cell::new(None) };
    }
    /// Beyond this many edges the memory is given back.
    const MANY: usize = 1 << 16;

    BUFFERS.with(|kept| {
        let mut buffers = kept.take().unwrap_or_default();
        work(&mut buffers);
        if buffers.edges.sides.capacity() <= MANY && buffers.edges.curves.capacity() <= MANY / 4 {
            kept.set(Some(buffers));
        }
    });
}

/// The rows (supersampled) edges are wanted for.
#[derive(Copy, Clone, Debug)]
pub(crate) struct Part {
    first: f32,
    end: f32,
    scale: f32,
}

#[derive(Copy, Clone, PartialEq, Debug)]
pub(crate) enum Skip {
    /// It may meet the rows.
    No,
    /// It lies outside them.
    Edge,
    /// It lies outside them and is too flat to make an edge at all.
    Flat,
}

impl Part {
    #[inline]
    pub fn skips(self, points: &[Point]) -> Skip {
        let mut min = points[0].y;
        let mut max = min;
        for p in &points[1..] {
            min = min.min(p.y);
            max = max.max(p.y);
        }
        if max * self.scale + 2.0 >= self.first && min * self.scale - 2.0 <= self.end {
            return Skip::No;
        }
        let row = |y: f32| fdot6::round((y * self.scale * 64.0) as i32);
        if row(min) == row(max) {
            Skip::Flat
        } else {
            Skip::Edge
        }
    }
}

impl Edges {
    /// The edges of a path, or those of rows `part` alone. `false`: not all of it is finite.
    fn build(
        &mut self,
        path: &Path,
        clip: Option<&ShiftedIntRect>,
        shift: i32,
        part: Option<Part>,
    ) -> bool {
        self.sides.clear();
        self.curves.clear();
        self.skipped = false;
        if let Some(clip) = clip {
            let clip = clip.recover().to_rect();
            for edges in EdgeClipperIter::new(path, clip, false, part) {
                self.skipped |= edges.is_empty();
                for edge in edges {
                    match edge {
                        PathEdge::LineTo(p0, p1) => {
                            if !p0.is_finite() || !p1.is_finite() {
                                return false;
                            }
                            self.push_line(p0, p1, shift)
                        }
                        PathEdge::QuadTo(p0, p1, p2) => {
                            if !p0.is_finite() || !p1.is_finite() || !p2.is_finite() {
                                return false;
                            }
                            self.push_quad(&[p0, p1, p2], shift)
                        }
                        PathEdge::CubicTo(p0, p1, p2, p3) => {
                            if !p0.is_finite()
                                || !p1.is_finite()
                                || !p2.is_finite()
                                || !p3.is_finite()
                            {
                                return false;
                            }
                            self.push_cubic(&[p0, p1, p2, p3], shift)
                        }
                    }
                }
            }
            return true;
        }

        for edge in edge_iter(path) {
            match edge {
                PathEdge::LineTo(p0, p1) => {
                    if !self.skips(part, &[p0, p1]) {
                        self.push_line(p0, p1, shift);
                    }
                }
                PathEdge::QuadTo(p0, p1, p2) => {
                    let points = [p0, p1, p2];
                    if self.skips(part, &points) {
                        continue;
                    }
                    let mut mono_x = [Point::zero(); 5];
                    let n = path_geometry::chop_quad_at_y_extrema(&points, &mut mono_x);
                    for i in 0..=n {
                        self.push_quad(&mono_x[i * 2..], shift);
                    }
                }
                PathEdge::CubicTo(p0, p1, p2, p3) => {
                    let points = [p0, p1, p2, p3];
                    if self.skips(part, &points) {
                        continue;
                    }
                    let mut mono_y = [Point::zero(); 10];
                    let n = path_geometry::chop_cubic_at_y_extrema(&points, &mut mono_y);
                    for i in 0..=n {
                        self.push_cubic(&mono_y[i * 3..], shift);
                    }
                }
            }
        }
        true
    }

    #[inline]
    fn skips(&mut self, part: Option<Part>, points: &[Point]) -> bool {
        let skip = part.map_or(Skip::No, |part| part.skips(points));
        self.skipped |= skip == Skip::Edge;
        skip != Skip::No
    }

    fn push_line(&mut self, p0: Point, p1: Point, shift: i32) {
        let Some(edge) = LineEdge::new(p0, p1, shift) else {
            return;
        };
        let combine = match self.sides.last_mut() {
            Some(last) if edge.is_vertical() && !self.skipped && last.curve == NONE => {
                combine_vertical(&edge, last)
            }
            _ => Combine::No,
        };
        match combine {
            Combine::Total => {
                self.sides.pop();
            }
            Combine::Partial => {}
            Combine::No => self.sides.push(Side::of(&edge, NONE)),
        }
        self.skipped = false;
    }

    fn push_quad(&mut self, points: &[Point], shift: i32) {
        if let Some(edge) = QuadraticEdge::new(points, shift) {
            self.push_curve(Edge::Quadratic(edge));
        }
    }

    fn push_cubic(&mut self, points: &[Point], shift: i32) {
        if let Some(edge) = CubicEdge::new(points, shift) {
            self.push_curve(Edge::Cubic(edge));
        }
    }

    fn push_curve(&mut self, edge: Edge) {
        self.sides.push(Side::of(&edge, self.curves.len() as u32));
        self.curves.push(edge);
        self.skipped = false;
    }

    /// Puts the edges that start below row `after` in order.
    fn sort(&mut self, after: i64, end: i32) {
        let key = |side: &Side| {
            let part = |v: i32| (v as u32 ^ 0x8000_0000) as u64;
            part(side.first_y) << 32 | part(side.x)
        };
        self.order.clear();
        self.order.extend(
            self.sides
                .iter()
                .enumerate()
                .filter(|(_, side)| i64::from(side.first_y) > after && side.first_y < end)
                .map(|(i, side)| (key(side), i as u32)),
        );
        self.order.sort_unstable();
    }

    /// Makes `crossed` what the walk would have when it comes to `row`: the edges that row
    /// crosses, moved on to it and ordered by x. `false` where that order can't be known without
    /// walking the rows above.
    fn start_at(&mut self, row: i32) -> bool {
        self.crossed.clear();
        self.moving.clear();
        for side in &self.sides {
            if side.first_y > row {
                continue;
            }
            let mut side = *side;
            if side.curve == NONE {
                if side.last_y < row {
                    continue;
                }
                side.x = side.x.wrapping_add(side.dx.wrapping_mul(row - side.first_y));
                self.crossed.push(side);
                continue;
            }
            // A curve is a chain of lines; the next one starts a row below the last.
            let mut curve = self.curves[side.curve as usize].clone();
            let mut first = side.first_y;
            let alive = loop {
                if curve.last_y < first {
                    return false; // only the walk itself can follow this
                }
                if curve.last_y >= row {
                    break true;
                }
                first = curve.last_y + 1;
                if !next_piece(&mut curve) {
                    break false;
                }
            };
            if alive {
                side.x = curve.x.wrapping_add(curve.dx.wrapping_mul(row - first));
                side.dx = curve.dx;
                side.last_y = curve.last_y;
                side.curve = self.moving.len() as u32;
                self.moving.push(curve);
                self.crossed.push(side);
            }
        }

        self.crossed.sort_by_key(|side| side.x);
        // Two at one x, one of which opens and the other closes: their order comes from the rows
        // above, and it can show in the last level of a pixel.
        for (i, side) in self.crossed.iter().enumerate() {
            let same = self.crossed[..i].iter().rev().take_while(|s| s.x == side.x);
            if same.clone().any(|s| s.winding != side.winding) {
                return false;
            }
        }
        true
    }

    /// The edge at place `i` of the order, now crossed.
    fn enter(&mut self, i: usize) -> Side {
        let mut side = self.sides[self.order[i].1 as usize];
        if side.curve != NONE {
            let curve = self.curves[side.curve as usize].clone();
            side.curve = self.moving.len() as u32;
            self.moving.push(curve);
        }
        side
    }

    /// Walks rows `start..end` and hands out what is inside, from row `first` on.
    fn walk(
        &mut self,
        fill_rule: FillRule,
        start: u32,
        first: u32,
        end: u32,
        right_clip: u32,
        lines: &mut impl Lines,
    ) {
        let stop = Stop::here();
        let winding_mask = if fill_rule == FillRule::EvenOdd { 1 } else { -1 };
        let mut coming = 0;
        let mut y = start;
        loop {
            if stop.called() {
                return;
            }
            let shown = y >= first;
            let mut w = 0i32;
            let mut left = 0i32;
            let mut kept = 0;
            for i in 0..self.crossed.len() {
                let mut side = self.crossed[i];
                let x = fdot16::round_to_i32(side.x);
                if (w & winding_mask) == 0 {
                    left = x; // we're starting interval
                }
                w += side.winding;
                if (w & winding_mask) == 0 && shown {
                    lines.line(left, x, y); // we finished an interval
                }

                if side.last_y != y as i32 {
                    side.x = side.x.wrapping_add(side.dx);
                } else if side.curve == NONE {
                    continue;
                } else {
                    let curve = &mut self.moving[side.curve as usize];
                    if !next_piece(curve) {
                        continue;
                    }
                    side.x = curve.x;
                    side.dx = curve.dx;
                    side.last_y = curve.last_y;
                }

                // Back past those further right; behind those at the same x.
                let mut at = kept;
                while at > 0 && self.crossed[at - 1].x > side.x {
                    self.crossed[at] = self.crossed[at - 1];
                    at -= 1;
                }
                self.crossed[at] = side;
                kept += 1;
            }
            self.crossed.truncate(kept);
            if (w & winding_mask) != 0 && shown {
                // was our right-edge culled away?
                lines.line(left, right_clip as i32, y);
            }

            y += 1;
            if y >= end {
                break;
            }
            if self.crossed.is_empty() {
                // Nothing until the next edge starts.
                self.moving.clear();
                match self.order.get(coming) {
                    Some(&(_, i)) => y = y.max(self.sides[i as usize].first_y.max(0) as u32),
                    None => break,
                }
                if y >= end {
                    break;
                }
            }

            // The edges that start in this row, from left to right. As upstream: if the first lies
            // left of the last one crossed it goes behind all at its x or left of it, and each
            // that follows before the first one not left of it.
            let mut place = usize::MAX;
            while let Some(&(_, i)) = self.order.get(coming) {
                if self.sides[i as usize].first_y != y as i32 {
                    break;
                }
                let side = self.enter(coming);
                coming += 1;
                if place == usize::MAX {
                    match self.crossed.last() {
                        Some(last) if last.x > side.x => {
                            place = self.crossed.len();
                            while place > 0 && self.crossed[place - 1].x > side.x {
                                place -= 1;
                            }
                        }
                        _ => place = self.crossed.len(),
                    }
                } else {
                    place += 1;
                    while place < self.crossed.len() && self.crossed[place].x < side.x {
                        place += 1;
                    }
                }
                self.crossed.insert(place, side);
            }
        }
    }
}

/// Upstream's `fill_path_impl`: the edges and the walk.
#[allow(clippy::too_many_arguments)]
fn fill_lines(
    path: &Path,
    fill_rule: FillRule,
    clip_rect: &ScreenIntRect,
    (mut start_y, mut stop_y): (i32, i32),
    shift: i32,
    path_contained_in_clip: bool,
    rows: Rows,
    edges: &mut Edges,
    lines: &mut impl Lines,
) {
    /// How many (supersampled) rows above the first one wanted a walk may start.
    const BACK: [u32; 4] = [0, 1, 5, 17];

    let Some(shifted_clip) = ShiftedIntRect::new(clip_rect, shift) else {
        return;
    };
    let clip = (!path_contained_in_clip).then_some(&shifted_clip);
    let right = shifted_clip.shifted().right();

    start_y <<= shift;
    stop_y <<= shift;
    if !path_contained_in_clip {
        start_y = start_y.max(shifted_clip.shifted().y() as i32);
        stop_y = stop_y.min(shifted_clip.shifted().bottom() as i32);
    }
    let (Ok(start_y), Ok(stop_y)) = (u32::try_from(start_y), u32::try_from(stop_y)) else {
        return;
    };
    let first = start_y.max(rows.top << shift);
    let end = stop_y.min(rows.bottom << shift);
    if first >= end {
        return;
    }

    let early = first.saturating_sub(BACK[BACK.len() - 1]).max(start_y);
    let part = (first > start_y || end < stop_y).then_some(Part {
        first: early as f32,
        end: end as f32,
        scale: (1 << shift) as f32,
    });
    if !edges.build(path, clip, shift, part) {
        return;
    }

    if part.is_some() {
        match edges.sides.len() {
            0 => return,
            1 => {} // upstream draws nothing if this is all there is: see below
            _ if first == start_y => {
                // From the top, whose order is that of the edges.
                edges.start(start_y as i32, end as i32);
                edges.walk(fill_rule, start_y, first, end, right, lines);
                return;
            }
            _ => {
                for back in BACK {
                    let start = first.saturating_sub(back).max(start_y);
                    if edges.start_at(start as i32) {
                        edges.sort(i64::from(start), end as i32);
                        edges.walk(fill_rule, start, first, end, right, lines);
                        return;
                    }
                }
            }
        }
        // Every row from the top on, with every edge.
        if !edges.build(path, clip, shift, None) {
            return;
        }
    }
    if edges.sides.len() < 2 {
        return;
    }
    edges.start(start_y as i32, end as i32);
    edges.walk(fill_rule, start_y, first, end, right, lines);
}

impl Edges {
    /// Makes `crossed` what the first row of the path crosses.
    fn start(&mut self, row: i32, end: i32) {
        self.crossed.clear();
        self.moving.clear();
        self.sort(i64::MIN, end);
        let n = self
            .order
            .iter()
            .take_while(|(_, i)| self.sides[*i as usize].first_y <= row)
            .count();
        for i in 0..n {
            let side = self.enter(i);
            self.crossed.push(side);
        }
        self.order.drain(..n);
    }
}

fn combine_vertical(edge: &LineEdge, last: &mut Side) -> Combine {
    if last.dx != 0 || edge.x != last.x {
        return Combine::No;
    }

    let winding = i32::from(edge.winding);
    if winding == last.winding {
        return if edge.last_y + 1 == last.first_y {
            last.first_y = edge.first_y;
            Combine::Partial
        } else if edge.first_y == last.last_y + 1 {
            last.last_y = edge.last_y;
            Combine::Partial
        } else {
            Combine::No
        };
    }

    if edge.first_y == last.first_y {
        return if edge.last_y == last.last_y {
            Combine::Total
        } else if edge.last_y < last.last_y {
            last.first_y = edge.last_y + 1;
            Combine::Partial
        } else {
            last.first_y = last.last_y + 1;
            last.last_y = edge.last_y;
            last.winding = winding;
            Combine::Partial
        };
    }

    if edge.last_y == last.last_y {
        if edge.first_y > last.first_y {
            last.last_y = edge.first_y - 1;
        } else {
            last.last_y = last.first_y - 1;
            last.first_y = edge.first_y;
            last.winding = winding;
        }

        return Combine::Partial;
    }

    Combine::No
}
