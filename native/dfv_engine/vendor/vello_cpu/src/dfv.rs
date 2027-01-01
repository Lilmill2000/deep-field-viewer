// Deep Field Viewer's own part of this copy.

//! DFV CHANGE (new file): the room that a shape takes in the lists of a scene, asked for before
//! it is put there. (`more` ends the work on the page when there is none: `hayro_syntax::dfv`.)
//! And a scene of which only some rows are drawn, for want of memory (P6-L11).

use core::ops::Range;
use hayro_syntax::dfv::more;
use vello_common::clip::ClipShape;
use vello_common::kurbo::{Affine, BezPath, PathEl, Point, Rect, Stroke};
use vello_common::strip::Strip;
use vello_common::strip_generator::StripStorage;
use vello_common::viewport::ViewportState;

/// The side of a tile, in pixels.
const TILE: f64 = 4.0;

/// The rows of pixels that are drawn, whole tiles; none: all of them.
pub(crate) type Rows = Option<Range<u16>>;

/// Whether anything within `bbox` may be seen in those.
fn is_in(rows: &Rows, bbox: Rect) -> bool {
    let none = |rows: &Range<u16>| bbox.y1 + 2.0 * TILE < f64::from(rows.start) || bbox.y0 - 2.0 * TILE > f64::from(rows.end);
    !rows.as_ref().is_some_and(none)
}

/// Of the shape that has just been put down, whose strips and alphas begin at `strips` and
/// `alphas`, only what lies in `rows` is kept: that as it is, for the same pixels as with all
/// of it. (A clip would do as much, but where its sides are what is covered whole has a mask,
/// and is rounded once more.)
pub(crate) fn cut(rows: &Rows, storage: &mut StripStorage, strips: usize, alphas: usize) {
    let (Some(rows), Some((_, shape))) = (rows, storage.strips[strips..].split_last()) else { return };
    let [from, to] = [rows.start, rows.end].map(|y| strips + shape.partition_point(|strip| strip.y < y));
    if from == to {
        storage.strips.truncate(strips);
        storage.alphas.truncate(alphas);
        return;
    }
    // (Behind the last strip of a shape there is one that only says where that ends.)
    let [first, end] = [from, to].map(|i| storage.strips[i].alpha_idx() as usize);
    storage.alphas.copy_within(first..end, alphas);
    storage.alphas.truncate(alphas + end - first);
    let place = |strip: Strip| strip.alpha_idx() - (first - alphas) as u32;
    for i in from..to {
        let strip = storage.strips[i];
        storage.strips[strips + i - from] = Strip::new(strip.x, strip.y, place(strip), strip.fill_gap());
    }
    storage.strips.truncate(strips + to - from);
    let last = storage.strips[strips + to - from - 1].y;
    storage.strips.push(Strip::sentinel(last, storage.alphas.len() as u32));
}

/// Before a shape within `bbox` is put into the scene, whose edges go through `edges` tiles at
/// most. Only those have numbers of their own; and where another path cuts it all may.
fn room(bbox: Rect, edges: impl FnOnce(f64, f64) -> f64, view: &ViewportState, storage: &mut StripStorage) {
    let page = Rect::new(0.0, 0.0, f64::from(view.width()), f64::from(view.height()));
    let on = bbox.intersect(page);
    // (Some more: it needn't begin where a tile does.)
    let across = |from: f64, to: f64| if to >= from { (to - from) / TILE + 3.0 } else { 0.0 };
    let (columns, rows) = (across(on.x0, on.x1), across(on.y0, on.y1));
    let all = columns * rows;
    let cut = view.clip().is_some_and(|clip| matches!(clip.shape, ClipShape::Path));
    let tiles = if cut { all } else { all.min(edges(columns, rows)) };
    more(&mut storage.alphas, (tiles * TILE * TILE) as usize);
    more(&mut storage.strips, (tiles + 2.0 * rows) as usize + 2);
}

/// Before `rect` is put into the scene. False: nothing of it is in the rows that are drawn.
pub(crate) fn a_rect(rect: Rect, rows: &Rows, view: &ViewportState, storage: &mut StripStorage) -> bool {
    let is = is_in(rows, rect.abs());
    if is {
        room(rect.abs(), |columns, rows| 2.0 * (columns + rows), view, storage);
    }
    is
}

/// Before a path is, filled or as a line.
pub(crate) fn a_path(path: &BezPath, transform: Affine, stroke: Option<&Stroke>, rows: &Rows, view: &ViewportState, storage: &mut StripStorage) -> bool {
    let mut last = Point::ZERO;
    let (mut long, mut lines) = (0.0, 0_u32);
    let mut bbox: Option<Rect> = None;
    let mut to = |p: Point, drawn: bool| {
        let p = transform * p;
        if drawn {
            long += (p.x - last.x).abs() + (p.y - last.y).abs();
        }
        lines += 1;
        bbox = Some(bbox.map_or(Rect::from_points(p, p), |b| b.union_pt(p)));
        last = p;
    };
    for el in path.elements() {
        match *el {
            PathEl::MoveTo(p) => to(p, false),
            PathEl::LineTo(p) => to(p, true),
            PathEl::QuadTo(a, p) => [a, p].into_iter().for_each(|p| to(p, true)),
            PathEl::CurveTo(a, b, p) => [a, b, p].into_iter().for_each(|p| to(p, true)),
            PathEl::ClosePath => {}
        }
    }
    let Some(mut bbox) = bbox else { return true };
    // (With the lines that close its parts, which are at most as long again.)
    let mut edges = 2.0 * long / TILE + 3.0 * f64::from(lines);
    if let Some(stroke) = stroke {
        let [a, b, c, d, _, _] = transform.as_coeffs();
        let wide = stroke.width * a.hypot(b).max(c.hypot(d));
        let out = wide / 2.0 * stroke.miter_limit.max(core::f64::consts::SQRT_2);
        bbox = bbox.inflate(out, out);
        // (Drawn aslant a line may be somewhat wider than that.)
        if !is_in(rows, bbox.inflate(out, out)) {
            return false;
        }
        // Its two sides, its ends and its corners. (Dashes have ends without number.)
        let ends = f64::from(lines) * (2.0 * out + 4.0);
        edges = if stroke.dash_pattern.is_empty() { 2.0 * edges + ends } else { f64::MAX };
    }
    if !is_in(rows, bbox) {
        return false;
    }
    room(bbox, |_, rows| edges + rows, view, storage);
    true
}
