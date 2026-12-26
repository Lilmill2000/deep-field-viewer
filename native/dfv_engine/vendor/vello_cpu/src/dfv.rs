// Deep Field Viewer's own part of this copy.

//! DFV CHANGE (new file): the room that a shape takes in the lists of a scene, asked for before
//! it is put there. (`more` ends the work on the page when there is none: `hayro_syntax::dfv`.)

use hayro_syntax::dfv::more;
use vello_common::clip::ClipShape;
use vello_common::kurbo::{Affine, BezPath, PathEl, Point, Rect, Stroke};
use vello_common::strip_generator::StripStorage;
use vello_common::viewport::ViewportState;

/// The side of a tile, in pixels.
const TILE: f64 = 4.0;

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

/// Before `rect` is put into the scene.
pub(crate) fn a_rect(rect: Rect, view: &ViewportState, storage: &mut StripStorage) {
    room(rect.abs(), |columns, rows| 2.0 * (columns + rows), view, storage);
}

/// Before a path is, filled or as a line.
pub(crate) fn a_path(path: &BezPath, transform: Affine, stroke: Option<&Stroke>, view: &ViewportState, storage: &mut StripStorage) {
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
    let Some(mut bbox) = bbox else { return };
    // (With the lines that close its parts, which are at most as long again.)
    let mut edges = 2.0 * long / TILE + 3.0 * f64::from(lines);
    if let Some(stroke) = stroke {
        let [a, b, c, d, _, _] = transform.as_coeffs();
        let wide = stroke.width * a.hypot(b).max(c.hypot(d));
        let out = wide / 2.0 * stroke.miter_limit.max(core::f64::consts::SQRT_2);
        bbox = bbox.inflate(out, out);
        // Its two sides, its ends and its corners. (Dashes have ends without number.)
        let ends = f64::from(lines) * (2.0 * out + 4.0);
        edges = if stroke.dash_pattern.is_empty() { 2.0 * edges + ends } else { f64::MAX };
    }
    room(bbox, |_, rows| edges + rows, view, storage);
}
