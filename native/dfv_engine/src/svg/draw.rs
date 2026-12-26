//! Draws a parsed SVG, any rows of it at a time (PHASE6_DESIGN 5.3, F7).
//!
//! The walk over usvg's tree is resvg 0.51.0's (its render.rs, path.rs,
//! clip.rs, mask.rs, image.rs and filter.rs; Copyright the Resvg Authors,
//! Apache-2.0 or MIT, native/third_party/notices), changed in one thing: a canvas
//! and every layer over it may hold only some of their rows (`Rows` below, the
//! vendored tiny-skia's `from_rows`), so that bands are drawn side by side and
//! are still the whole drawing's to the last bit. What a band can't be drawn
//! from alone is made once and kept until the last band that needs it is in:
//! the layer of a group with filters (a blur looks further than its band), a
//! pattern's tile, a picture inside, and the outline of a long stroke.
//!
//! tests/svg.rs compares every drawing with resvg itself, drawn whole.

use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use filtra::cpu;
use filtra_types::Primitive;
use tiny_skia::{
    BlendMode, Color, FillRule, FilterQuality, GradientStop, IntRect, IntSize, Mask, MaskType, Paint, PathBuilder, Pattern, PixmapMut,
    PixmapRef, Rect, Shader, Shape, SpreadMode, Transform,
};
use usvg::{Group, ImageKind, Node};

use super::images::{self, Raster};
use crate::budget::available_ram;
use crate::error::Error;
use crate::messages;
use crate::room::Room;

/// What is kept between bands is let go by stretches of this many rows.
const UNIT: u32 = crate::BAND as u32;

/// The part of a drawing that is wanted and how big: `width` x `height`
/// pixels, whose first lies at (`x`, `y`) of the drawing made `sx` and `sy`
/// times as big. The whole of it, or what of it is on the screen (F19).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct View {
    pub sx: f32,
    pub sy: f32,
    pub x: f32,
    pub y: f32,
    pub width: u32,
    pub height: u32,
}

/// A tree and the view of it to be drawn, with what the bands share.
pub(crate) struct Drawing {
    tree: Arc<usvg::Tree>,
    view: View,
    kept: Kept,
    needs: Needs,
    /// The whole view, drawn once: where the layers of its filters, its tiles
    /// and the pictures inside can't all be kept, they are made and let go one
    /// after the other (`at_once`).
    whole: Option<Mutex<Option<Arc<Layer>>>>,
    /// The first filters not made yet (`warm`).
    next: AtomicUsize,
    /// The canvases and the layers of bands that are done with them, for those to come.
    spare: Mutex<Vec<Vec<u8>>>,
}

/// What a walk hands on.
struct Walk<'a> {
    kept: &'a Kept,
    /// `Drawing::spare`.
    spare: &'a Mutex<Vec<Vec<u8>>>,
    stop: &'a AtomicI32,
}

/// resvg's `Context`.
#[derive(Clone, Copy)]
struct Context {
    max_bbox: IntRect,
    /// The part of the canvas that contributes to the picture.
    needed_bbox: IntRect,
}

/// Pixels, RGBA and premultiplied, `width` x `height` of which rows `top..top
/// + rows` are held.
struct Layer {
    data: Vec<u8>,
    width: u32,
    height: u32,
    top: u32,
    rows: u32,
    /// The row of the picture that row 0 lies on; None where it lies askew or
    /// is drawn once and kept.
    at: Option<i32>,
}

impl Layer {
    fn new(width: u32, height: u32, top: u32, rows: u32, at: Option<i32>) -> Result<Layer, Error> {
        let bytes = width as usize * rows as usize * 4;
        Ok(Layer { data: zeros(bytes)?, width, height, top, rows, at })
    }

    /// An empty one with the same rows of the same canvas.
    fn alike(&self) -> Result<Layer, Error> {
        Layer::new(self.width, self.height, self.top, self.rows, self.at)
    }

    fn canvas(&mut self) -> PixmapMut<'_> {
        PixmapMut::from_rows(&mut self.data, self.width, self.height, self.top, self.rows).expect("a layer's own size")
    }

    fn pixels(&self) -> PixmapRef<'_> {
        PixmapRef::from_rows(&self.data, self.width, self.height, self.top, self.rows).expect("a layer's own size")
    }

    fn whole(&self) -> IntRect {
        IntRect::from_xywh(0, 0, self.width, self.height).expect("a layer's own size")
    }

    /// Whether a thing between these two heights lies wholly outside the rows
    /// held (NaN: no).
    fn misses(&self, min: f32, max: f32) -> bool {
        max + 2.0 < self.top as f32 || min - 2.0 > (self.top + self.rows) as f32
    }

    /// Whether it lies wholly inside them.
    fn holds(&self, min: f32, max: f32) -> bool {
        min - 2.0 > self.top as f32 && max + 2.0 < (self.top + self.rows) as f32
    }
}

fn zeros(bytes: usize) -> Result<Vec<u8>, Error> {
    let mut v = Vec::new();
    cleared(&mut v, bytes)?;
    Ok(v)
}

/// `bytes` zeros in `v`.
fn cleared(v: &mut Vec<u8>, bytes: usize) -> Result<(), Error> {
    v.clear();
    room_in(v, bytes)?;
    v.resize(bytes, 0);
    Ok(())
}

/// Room for `bytes` in `v`, which is empty, beside what was promised to others.
pub(super) fn room_in(v: &mut Vec<u8>, bytes: usize) -> Result<(), Error> {
    // (Small ones are among a band's small things.)
    let _told = if bytes > v.capacity().max(SMALL as usize / 4) { Some(there_is(bytes as u64)?) } else { None };
    v.try_reserve_exact(bytes).map_err(|_| Error::memory(messages::NO_MEMORY_TO_READ))
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Walk<'_> {
    /// An empty layer with some rows of a canvas. (That of a band in memory that another
    /// one had: Windows takes its time to give new, and longer with many threads.)
    fn layer(&self, width: u32, height: u32, top: u32, rows: u32, at: Option<i32>) -> Result<Layer, Error> {
        if at.is_none() {
            return Layer::new(width, height, top, rows, at);
        }
        let mut data = lock(self.spare).pop().unwrap_or_default();
        cleared(&mut data, width as usize * rows as usize * 4)?;
        Ok(Layer { data, width, height, top, rows, at })
    }

    /// The layer isn't needed any more.
    fn done(&self, layer: Layer) {
        if layer.at.is_some() {
            lock(self.spare).push(layer.data);
        }
    }

    fn going_on(&self) -> Result<(), Error> {
        if self.stop.load(Ordering::Relaxed) != 0 {
            return Err(Error::cancelled());
        }
        Ok(())
    }
}

impl View {
    fn transform(&self) -> Transform {
        Transform::from_row(self.sx, 0.0, 0.0, self.sy, -self.x, -self.y)
    }

    fn context(&self) -> Context {
        let needed_bbox = IntRect::from_xywh(0, 0, self.width, self.height).expect("a view's own size");
        Context { max_bbox: max_filter_bbox(self.width, self.height), needed_bbox }
    }

    fn pixels(&self) -> u64 {
        self.width as u64 * self.height as u64
    }
}

impl Drawing {
    /// Looks through the whole tree, once. `memory`: the bytes there are for
    /// it, the picture's own not counted. An error in words when the drawing
    /// asks for more, or for more work than any drawing.
    pub fn new(tree: Arc<usvg::Tree>, view: View, memory: u64) -> Result<Drawing, Error> {
        let mut needs = Needs::default();
        let mut survey = Survey { needs: &mut needs, seen: HashSet::new() };
        survey.nodes(tree.root(), &view.context(), view.transform(), On::default())?;
        if needs.filtered > MOST_FILTERED.max(view.pixels().saturating_mul(1000)) {
            return Err(Error::too_big(messages::SVG_TOO_MUCH).final_());
        }
        let mut whole = None;
        let mut kept = Kept::new(view.height);
        if needs.kept > (memory / KEPT_SHARE).min(MOST_KEPT) {
            let most = (memory / KEPT_SHARE).min(MOST_KEPT_AT_ONCE);
            needs.kept = needs.kept.min(most);
            let once = view.pixels() * 4 * (needs.layers as u64 + 1) + needs.once + needs.kept;
            if once > memory {
                return Err(Error::memory(messages::NO_MEMORY_TO_READ));
            }
            kept.most = Some(most / 2);
            whole = Some(Mutex::default());
        }
        Ok(Drawing { tree, view, kept, needs, whole, next: AtomicUsize::new(0), spare: Mutex::default() })
    }

    pub fn view(&self) -> View {
        self.view
    }

    /// The most groups inside each other: what looks through the tree again needs
    /// the stack for them (`with_a_stack`).
    pub fn deep(&self) -> usize {
        self.needs.deep
    }

    /// About the bytes that the tree takes, its pictures not counted.
    pub fn tree_bytes(&self) -> u64 {
        self.needs.things.saturating_mul(800).saturating_add(self.needs.points.saturating_mul(16))
    }

    /// The most bytes `rows` takes for `rows` rows, what is kept for the other
    /// bands counted in.
    pub fn scratch(&self, rows: u32) -> u128 {
        let band = self.view.width as u128 * rows as u128 * 4;
        // (Coverage, edges and outlines beside the pixels.)
        band * (self.needs.layers as u128 + 1) + (1 << 20)
    }

    /// The most bytes that what is kept for all rows takes, and the making of it.
    pub fn holds(&self) -> u64 {
        let canvas = if self.whole.is_some() { self.view.pixels() * 4 } else { 0 };
        canvas.saturating_add(self.needs.kept).saturating_add(self.needs.once)
    }

    /// Roughly how long it takes, in microseconds, on one core.
    pub fn work(&self) -> u64 {
        let layers = self.view.pixels() / 1000 * (1 + self.needs.layers as u64) + self.needs.filtered / 20;
        layers + self.needs.things * 2 + self.needs.points / 20
    }

    /// Gives `then` the rows `y0..y1` of the view, RGBA and premultiplied, on
    /// nothing.
    pub fn rows<T: Send>(&self, y0: u32, y1: u32, stop: &AtomicI32, then: impl FnOnce(&[u8]) -> T + Send) -> Result<T, Error> {
        let draw = || match &self.whole {
            None => self.band(y0, y1, stop, then),
            Some(whole) => self.at_once(whole, y0, y1, stop, then),
        };
        if self.needs.deep <= SHALLOW {
            draw()
        } else {
            let deep = self.needs.deep;
            on_a_deep_stack(deep, move || {
                // (Windows ends the program if the stack can't grow when the
                // layers have taken the rest: it has all of it first.)
                grown(None, deep * EACH);
                draw()
            })?
        }
    }

    fn band<T>(&self, y0: u32, y1: u32, stop: &AtomicI32, then: impl FnOnce(&[u8]) -> T) -> Result<T, Error> {
        let walk = Walk { kept: &self.kept, spare: &self.spare, stop };
        self.warm(&walk)?;
        let View { width, height, .. } = self.view;
        // (Outlines, edges and coverage are made without asking.)
        let _told = there_is(SMALL + self.outlines() / height.div_ceil(UNIT).max(1) as u64)?;
        let mut layer = walk.layer(width, height, y0, y1 - y0, Some(0))?;
        self.draw(&walk, &mut layer)?;
        let done = then(&layer.data);
        walk.done(layer);
        if self.kept.filled(y0, y1) {
            *lock(&self.spare) = Vec::new();
        }
        Ok(done)
    }

    /// The bytes of all outlines, should all be kept for other bands.
    fn outlines(&self) -> u64 {
        self.needs.points.saturating_mul(64).saturating_add(self.needs.things.saturating_mul(200))
    }

    fn draw(&self, walk: &Walk, layer: &mut Layer) -> Result<(), Error> {
        tiny_skia::stoppable(walk.stop, || walk.nodes(self.tree.root(), &self.view.context(), self.view.transform(), layer))?;
        // (What was left half drawn isn't shown.)
        walk.going_on()
    }

    /// The layers of the filters are made side by side, each by one of the
    /// threads that come for their first band, before any band waits for one.
    fn warm(&self, walk: &Walk) -> Result<(), Error> {
        if self.needs.filters < 2 || self.next.load(Ordering::Acquire) >= self.needs.filters {
            return Ok(());
        }
        let mut seen = 0;
        tiny_skia::stoppable(walk.stop, || {
            walk.warm(self.tree.root(), &self.view.context(), self.view.transform(), 0, &mut seen, &self.next)
        })
    }

    /// `band` from the whole view, which the first caller draws.
    fn at_once<T>(&self, whole: &Mutex<Option<Arc<Layer>>>, y0: u32, y1: u32, stop: &AtomicI32, then: impl FnOnce(&[u8]) -> T) -> Result<T, Error> {
        let row = self.view.width as usize * 4;
        let drawn = {
            let mut whole = lock(whole);
            match &*whole {
                Some(drawn) => drawn.clone(),
                None => {
                    let View { width, height, .. } = self.view;
                    let _told = there_is(SMALL)?;
                    let mut layer = Layer::new(width, height, 0, height, None)?;
                    self.draw(&Walk { kept: &self.kept, spare: &self.spare, stop }, &mut layer)?;
                    let drawn = Arc::new(layer);
                    *whole = Some(drawn.clone());
                    drawn
                }
            }
        };
        let done = then(&drawn.data[y0 as usize * row..y1 as usize * row]);
        if self.kept.filled(y0, y1) {
            *lock(whole) = None;
        }
        Ok(done)
    }
}

/// Groups inside groups that any thread has the stack for.
const SHALLOW: usize = 64;

/// `work`, which goes through a tree with `deep` groups inside groups.
pub(super) fn with_a_stack<T: Send>(deep: usize, work: impl FnOnce() -> T + Send) -> Result<T, Error> {
    if deep <= SHALLOW { Ok(work()) } else { on_a_deep_stack(deep, work) }
}

/// `work` on a thread of its own with room for `deep` groups inside groups.
pub(super) fn on_a_deep_stack<T: Send>(deep: usize, work: impl FnOnce() -> T + Send) -> Result<T, Error> {
    let stack = (deep + 32) * EACH;
    let _told = there_is(stack as u64)?;
    std::thread::scope(|s| {
        let thread = dfv_core::api::room_for_a_thread().and_then(|()| std::thread::Builder::new().stack_size(stack).spawn_scoped(s, work));
        let thread = thread.map_err(|_| Error::memory(messages::NO_MEMORY_TO_READ))?;
        thread.join().map_err(|panic| std::panic::resume_unwind(panic))
    })
}

/// The stack that one group inside another takes, opened, looked through or
/// drawn: rather more than less.
const EACH: usize = 32 << 10;

/// Have the stack grow by `bytes` now. `from`: where it began to.
#[inline(never)]
fn grown(from: Option<usize>, bytes: usize) {
    let mut page = [0u8; 4096];
    let here = std::hint::black_box(&mut page).as_ptr() as usize;
    let from = from.unwrap_or(here);
    if from - here < bytes {
        grown(Some(from), bytes);
        std::hint::black_box(&mut page);
    }
}

/// What the small things of a band take together, outlines not counted.
const SMALL: u64 = 1 << 20;

/// `bytes` promised for a step that takes its memory without asking and would
/// end the program if it isn't there; an error in words when it isn't.
pub(super) fn there_is(bytes: u64) -> Result<Room, Error> {
    Room::now(bytes).ok_or_else(|| Error::memory(messages::NO_MEMORY_TO_READ))
}

/// The same for so many pixels that they must fit into the memory not in use.
pub(super) fn there_is_ram(bytes: u64) -> Result<Room, Error> {
    if bytes as f64 > available_ram() as f64 * 0.95 {
        return Err(Error::memory(messages::NO_MEMORY_TO_READ));
    }
    there_is(bytes)
}

fn max_filter_bbox(width: u32, height: u32) -> IntRect {
    IntRect::from_xywh(
        i32::try_from(width).unwrap_or(i32::MAX).saturating_mul(-2),
        i32::try_from(height).unwrap_or(i32::MAX).saturating_mul(-2),
        width.saturating_mul(5),
        height.saturating_mul(5),
    )
    .unwrap_or_else(|| IntRect::from_ltrb(i32::MIN / 2, i32::MIN / 2, i32::MAX / 2, i32::MAX / 2).expect("a rectangle"))
}

/// The box around a box of the drawing, on the canvas.
fn on_canvas(r: Rect, ts: Transform) -> (f32, f32, f32, f32) {
    let (xa, xb) = (ts.sx * r.left(), ts.sx * r.right());
    let (xc, xd) = (ts.kx * r.top(), ts.kx * r.bottom());
    let (ya, yb) = (ts.ky * r.left(), ts.ky * r.right());
    let (yc, yd) = (ts.sy * r.top(), ts.sy * r.bottom());
    (xa.min(xb) + xc.min(xd) + ts.tx, ya.min(yb) + yc.min(yd) + ts.ty, xa.max(xb) + xc.max(xd) + ts.tx, ya.max(yb) + yc.max(yd) + ts.ty)
}

impl Walk<'_> {
    fn nodes(&self, parent: &Group, ctx: &Context, transform: Transform, canvas: &mut Layer) -> Result<(), Error> {
        for node in parent.children() {
            match node {
                Node::Group(group) => self.group(group, ctx, transform, canvas)?,
                Node::Path(path) => self.path(path, BlendMode::SourceOver, ctx, transform, canvas)?,
                Node::Image(image) => self.image(image, transform, canvas)?,
                Node::Text(text) => self.group(text.flattened(), ctx, transform, canvas)?,
            }
        }
        Ok(())
    }

    fn group(&self, group: &Group, ctx: &Context, transform: Transform, canvas: &mut Layer) -> Result<(), Error> {
        self.going_on()?;
        let transform = transform.pre_concat(group.transform());
        if !group.should_isolate() {
            return self.nodes(group, ctx, transform, canvas);
        }
        let Some(place) = Place::of(group, ctx, transform) else { return Ok(()) };
        let rest = place.rest;
        if group.filters().is_empty() {
            // Only the rows the canvas holds.
            let y = place.ibbox.y();
            let top = (canvas.top as i64 - y as i64).max(0);
            let bottom = ((canvas.top + canvas.rows) as i64 - y as i64).min(place.ibbox.height() as i64);
            if top >= bottom {
                return Ok(());
            }
            let at = canvas.at.map(|at| at.saturating_add(y));
            let mut layer = self.layer(place.ibbox.width(), place.ibbox.height(), top as u32, (bottom - top) as u32, at)?;
            self.fill_layer(group, &place, &mut layer)?;
            put(&layer, group, place.ibbox, rest, canvas);
            self.done(layer);
        } else {
            let (_, y0, _, y1) = on_canvas(place.ibbox.to_rect(), rest);
            if canvas.misses(y0, y1) {
                return Ok(());
            }
            let layer = if canvas.at.is_some() {
                self.filtered(group, &place, canvas.at)?
            } else {
                Some(Arc::new(self.filtered_layer(group, &place)?))
            };
            if let Some(layer) = layer {
                put(&layer, group, place.ibbox, rest, canvas);
            }
        }
        Ok(())
    }

    /// The layer of a group with filters, kept until the bands that need it
    /// are in. `at`: the row of the picture that row 0 of its canvas lies on.
    fn filtered(&self, group: &Group, place: &Place, at: Option<i32>) -> Result<Option<Arc<Layer>>, Error> {
        let (_, y0, _, y1) = on_canvas(place.ibbox.to_rect(), place.rest);
        let key = Key::of(What::Layer, group, place.on_layer);
        self.kept.layers.get(self.kept, key, at, y0, y1, || self.filtered_layer(group, place).map(Some))
    }

    fn filtered_layer(&self, group: &Group, place: &Place) -> Result<Layer, Error> {
        let (width, height) = (place.ibbox.width(), place.ibbox.height());
        let mut layer = Layer::new(width, height, 0, height, None)?;
        self.fill_layer(group, place, &mut layer)?;
        Ok(layer)
    }

    /// Go through the drawing as `nodes` does and make the layers of groups
    /// with filters that no other thread has begun: `next` of them have been
    /// taken, `seen` passed here.
    fn warm(&self, parent: &Group, ctx: &Context, transform: Transform, at: i32, seen: &mut usize, next: &AtomicUsize) -> Result<(), Error> {
        for node in parent.children() {
            let group = match node {
                Node::Group(group) => group,
                Node::Text(text) => text.flattened(),
                _ => continue,
            };
            let transform = transform.pre_concat(group.transform());
            if !group.should_isolate() {
                self.warm(group, ctx, transform, at, seen, next)?;
                continue;
            }
            let Some(place) = Place::of(group, ctx, transform) else { continue };
            if group.filters().is_empty() {
                self.warm(group, &place.ctx, place.transform, at.saturating_add(place.ibbox.y()), seen, next)?;
                continue;
            }
            let this = *seen;
            *seen += 1;
            if next.compare_exchange(this, this + 1, Ordering::AcqRel, Ordering::Relaxed).is_ok() {
                self.going_on()?;
                self.filtered(group, &place, Some(at))?;
            }
        }
        Ok(())
    }

    /// Everything of an isolated group, on its layer.
    fn fill_layer(&self, group: &Group, place: &Place, layer: &mut Layer) -> Result<(), Error> {
        self.nodes(group, &place.ctx, place.transform, layer)?;
        for filter in group.filters() {
            self.going_on()?;
            self.filter(filter, place.transform, layer)?;
        }
        if let Some(clip) = group.clip_path() {
            self.clip(clip, place.transform, layer)?;
        }
        if let Some(mask) = group.mask() {
            self.mask(mask, &place.ctx, place.transform, layer)?;
        }
        Ok(())
    }
}

/// Where the layer of an isolated group lies (resvg's `render_group` and
/// `render_layer`).
struct Place {
    ibbox: IntRect,
    /// For what is drawn on the layer.
    transform: Transform,
    ctx: Context,
    /// How the layer lies on the canvas: turned or slanted, if its filters
    /// have to work on it before that.
    rest: Transform,
    on_layer: Transform,
}

impl Place {
    fn of(group: &Group, ctx: &Context, transform: Transform) -> Option<Place> {
        let rest = if group.filters().is_empty() {
            Transform::identity()
        } else {
            let sx = transform.sx.hypot(transform.ky);
            let sy = transform.kx.hypot(transform.sy);
            Transform::from_row(transform.sx / sx, transform.ky / sx, transform.kx / sy, transform.sy / sy, 0.0, 0.0)
        };
        let inverse = rest.invert()?;
        let turned = |r: IntRect| r.to_rect().transform(inverse)?.round_out();
        let ctx = Context { max_bbox: turned(ctx.max_bbox)?, needed_bbox: turned(ctx.needed_bbox)? };
        let on_layer = inverse.pre_concat(transform);
        let bbox = group.layer_bounding_box()?.transform(on_layer)?;
        let filters = !group.filters().is_empty();
        let ibbox = if filters {
            // The box of a group with filters clips; it isn't made bigger. It
            // is held to 2 canvases on every side.
            let bbox = IntRect::from_xywh(
                bbox.x().floor() as i32,
                bbox.y().floor() as i32,
                bbox.width().ceil().max(1.0) as u32,
                bbox.height().ceil().max(1.0) as u32,
            )?;
            fit_to_rect(bbox, ctx.max_bbox)?
        } else {
            // 2 px more on every side, so that no soft edge is cut.
            let bbox = IntRect::from_xywh(
                (bbox.x().floor() as i32).checked_sub(2)?,
                (bbox.y().floor() as i32).checked_sub(2)?,
                (bbox.width().ceil() as u32).checked_add(4)?,
                (bbox.height().ceil() as u32).checked_add(4)?,
            )?;
            fit_to_rect(bbox, ctx.needed_bbox)?
        };

        // (As resvg computes it, rounding and all.)
        let mut dx = bbox.x();
        let mut dy = bbox.y();
        dx -= bbox.x() - ibbox.x() as f32;
        dy -= bbox.y() - ibbox.y() as f32;
        let transform = Transform::from_translate(-dx, -dy).pre_concat(on_layer);
        let ctx = Context {
            max_bbox: ctx.max_bbox.translate(-ibbox.x(), -ibbox.y())?,
            needed_bbox: IntRect::from_xywh(0, 0, ibbox.width(), ibbox.height())?,
        };
        // (tiny-skia's own limit for a canvas.)
        if ibbox.width() > i32::MAX as u32 / 4 {
            return None;
        }
        Some(Place { ibbox, transform, ctx, rest, on_layer })
    }
}

fn fit_to_rect(r: IntRect, bounds: IntRect) -> Option<IntRect> {
    IntRect::from_ltrb(
        r.left().max(bounds.left()),
        r.top().max(bounds.top()),
        r.right().min(bounds.right()),
        r.bottom().min(bounds.bottom()),
    )
}

/// The layer of a group on the canvas.
fn put(layer: &Layer, group: &Group, ibbox: IntRect, rest: Transform, canvas: &mut Layer) {
    if rest.is_identity() && group.blend_mode() == usvg::BlendMode::Normal {
        canvas.canvas().draw_layer(layer.pixels(), ibbox.x(), ibbox.y(), group.opacity().get());
        return;
    }
    let paint = Paint {
        shader: Pattern::new(
            layer.pixels(),
            SpreadMode::Pad,
            FilterQuality::Bilinear,
            group.opacity().get(),
            Transform::from_translate(ibbox.x() as f32, ibbox.y() as f32),
        ),
        blend_mode: blend_mode(group.blend_mode()),
        anti_alias: true,
        ..Paint::default()
    };
    let path = PathBuilder::from_rect(ibbox.to_rect());
    canvas.canvas().fill_path(&path, &paint, FillRule::Winding, rest, None);
}

fn blend_mode(mode: usvg::BlendMode) -> BlendMode {
    match mode {
        usvg::BlendMode::Normal => BlendMode::SourceOver,
        usvg::BlendMode::Multiply => BlendMode::Multiply,
        usvg::BlendMode::Screen => BlendMode::Screen,
        usvg::BlendMode::Overlay => BlendMode::Overlay,
        usvg::BlendMode::Darken => BlendMode::Darken,
        usvg::BlendMode::Lighten => BlendMode::Lighten,
        usvg::BlendMode::ColorDodge => BlendMode::ColorDodge,
        usvg::BlendMode::ColorBurn => BlendMode::ColorBurn,
        usvg::BlendMode::HardLight => BlendMode::HardLight,
        usvg::BlendMode::SoftLight => BlendMode::SoftLight,
        usvg::BlendMode::Difference => BlendMode::Difference,
        usvg::BlendMode::Exclusion => BlendMode::Exclusion,
        usvg::BlendMode::Hue => BlendMode::Hue,
        usvg::BlendMode::Saturation => BlendMode::Saturation,
        usvg::BlendMode::Color => BlendMode::Color,
        usvg::BlendMode::Luminosity => BlendMode::Luminosity,
        usvg::BlendMode::PlusLighter => BlendMode::Plus,
    }
}

// Paths.

impl Walk<'_> {
    fn path(&self, path: &usvg::Path, mode: BlendMode, ctx: &Context, transform: Transform, canvas: &mut Layer) -> Result<(), Error> {
        if !path.is_visible() {
            return Ok(());
        }
        if path.paint_order() == usvg::PaintOrder::FillAndStroke {
            self.fill(path, mode, ctx, transform, canvas)?;
            self.stroke(path, mode, ctx, transform, canvas)
        } else {
            self.stroke(path, mode, ctx, transform, canvas)?;
            self.fill(path, mode, ctx, transform, canvas)
        }
    }

    fn fill(&self, path: &usvg::Path, mode: BlendMode, ctx: &Context, transform: Transform, canvas: &mut Layer) -> Result<(), Error> {
        let Some(fill) = path.fill() else { return Ok(()) };
        let bounds = path.data().bounds();
        // Horizontal and vertical lines have no inside.
        if bounds.width() == 0.0 || bounds.height() == 0.0 {
            return Ok(());
        }
        let Some(rows) = meets(canvas, bounds, 0.0, transform) else { return Ok(()) };
        self.going_on()?;
        let rule = match fill.rule() {
            usvg::FillRule::NonZero => FillRule::Winding,
            usvg::FillRule::EvenOdd => FillRule::EvenOdd,
        };
        /// The bytes that a point's edges take at the most.
        const POINT: u64 = 400;
        let points = path.data().len() as u64;
        let anti_alias = path.rendering_mode().use_shape_antialiasing();
        self.paint(fill.paint(), fill.opacity(), anti_alias, mode, ctx, transform, canvas, |canvas, paint| {
            let key = Key::of(What::Fill, path, transform);
            let make = || {
                let _told = if points > 2000 { Some(there_is(points * POINT)?) } else { None };
                Ok(Shape::fill(path.data(), rule, transform))
            };
            self.draw(canvas, key, rows, path.data().len(), make, paint, transform)
        })
    }

    fn stroke(&self, path: &usvg::Path, mode: BlendMode, ctx: &Context, transform: Transform, canvas: &mut Layer) -> Result<(), Error> {
        let Some(stroke) = path.stroke() else { return Ok(()) };
        // How far the outline can reach from the line: to the tip of a mitre
        // or the corner of a square end.
        let mitre = match stroke.linejoin() {
            usvg::LineJoin::Miter | usvg::LineJoin::MiterClip => stroke.miterlimit().get(),
            _ => 1.0,
        };
        let reach = stroke.width().get() * 0.5 * mitre.max(1.5);
        let Some(rows) = meets(canvas, path.data().bounds(), reach, transform) else { return Ok(()) };
        self.going_on()?;
        /// The bytes that a corner or a dash takes at the most.
        const CORNER: u64 = 900;
        let corners = path.data().len() as u64 + dashes(path.data(), stroke);
        let anti_alias = path.rendering_mode().use_shape_antialiasing();
        self.paint(stroke.paint(), stroke.opacity(), anti_alias, mode, ctx, transform, canvas, |canvas, paint| {
            let key = Key::of(What::Stroke, path, transform);
            let make = || {
                let _told = if corners > 2000 { Some(there_is(corners * CORNER)?) } else { None };
                Ok(Shape::stroke(path.data(), &stroke.to_tiny_skia(), anti_alias, transform))
            };
            // (An outline costs far more to make than a path to move.)
            self.draw(canvas, key, rows, path.data().len() * 16, make, paint, transform)
        })
    }

    /// Draw a shape that lies between the heights `rows`, kept for the other
    /// bands if it is worth it.
    #[allow(clippy::too_many_arguments)]
    fn draw(
        &self,
        canvas: &mut Layer,
        key: Key,
        rows: (f32, f32),
        work: usize,
        make: impl Fn() -> Result<Option<Shape>, Error>,
        paint: &Paint,
        transform: Transform,
    ) -> Result<(), Error> {
        /// Points above which a shape is looked up, not made again.
        const LONG: usize = 256;
        let here = canvas.holds(rows.0, rows.1) || canvas.at.is_none();
        if here || work < LONG {
            if let Some(shape) = make()? {
                canvas.canvas().draw_shape(&shape, paint, transform);
            }
            return Ok(());
        }
        if let Some(shape) = self.kept.shapes.get(self.kept, key, canvas.at, rows.0, rows.1, make)? {
            canvas.canvas().draw_shape(&shape, paint, transform);
        }
        Ok(())
    }

    /// Run `draw` with the paint a fill or a stroke asks for.
    #[allow(clippy::too_many_arguments)]
    fn paint(
        &self,
        paint: &usvg::Paint,
        opacity: usvg::Opacity,
        anti_alias: bool,
        blend_mode: BlendMode,
        ctx: &Context,
        transform: Transform,
        canvas: &mut Layer,
        draw: impl FnOnce(&mut Layer, &Paint) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let with = |shader| Paint { shader, blend_mode, anti_alias, ..Paint::default() };
        // The bytes the colours of a gradient take while they are put together.
        let stops = |g: &usvg::BaseGradient| {
            let each = if g.color_interpolation() == usvg::ColorInterpolation::LinearRGB { 256 } else { 1 };
            let bytes = g.stops().len() as u64 * each * 100;
            if bytes > SMALL / 4 { there_is(bytes).map(Some) } else { Ok(None) }
        };
        let _told = match paint {
            usvg::Paint::LinearGradient(g) => stops(g)?,
            usvg::Paint::RadialGradient(g) => stops(g)?,
            _ => None,
        };
        match paint {
            usvg::Paint::Color(c) => {
                let color = Color::from_rgba8(c.red, c.green, c.blue, opacity.to_u8());
                draw(canvas, &with(Shader::SolidColor(color)))
            }
            usvg::Paint::LinearGradient(g) => match linear_gradient(g, opacity) {
                Some(shader) => draw(canvas, &with(shader)),
                None => Ok(()),
            },
            usvg::Paint::RadialGradient(g) => match radial_gradient(g, opacity) {
                Some(shader) => draw(canvas, &with(shader)),
                None => Ok(()),
            },
            usvg::Paint::Pattern(pattern) => {
                let Some((tile, ts)) = self.tile(pattern, ctx, transform, canvas)? else { return Ok(()) };
                let shader = Pattern::new(tile.pixels(), SpreadMode::Repeat, FilterQuality::Bicubic, opacity.get(), ts);
                draw(canvas, &with(shader))
            }
        }
    }

    /// The tile of a pattern and how it lies.
    fn tile(&self, pattern: &usvg::Pattern, ctx: &Context, transform: Transform, canvas: &Layer) -> Result<Option<(Arc<Layer>, Transform)>, Error> {
        let Some((size, sx, sy)) = tile_size(pattern, ctx, transform) else { return Ok(None) };
        let rect = pattern.rect();
        let ts = Transform::default().pre_concat(pattern.transform()).pre_translate(rect.x(), rect.y()).pre_scale(1.0 / sx, 1.0 / sy);

        let make = || {
            let mut tile = Layer::new(size.width(), size.height(), 0, size.height(), None)?;
            let ctx = Context { max_bbox: ctx.max_bbox, needed_bbox: tile.whole() };
            self.nodes(pattern.root(), &ctx, Transform::from_scale(sx, sy), &mut tile)?;
            Ok(Some(tile))
        };
        let key = Key::of_tile(pattern, ctx, sx, sy);
        let tile = self.kept.layers.get(self.kept, key, canvas.at.and(Some(0)), 0.0, f32::INFINITY, make)?;
        Ok(tile.map(|tile| (tile, ts)))
    }
}

/// The pixels of a pattern's tile, and how much bigger that makes it.
fn tile_size(pattern: &usvg::Pattern, ctx: &Context, transform: Transform) -> Option<(IntSize, f32, f32)> {
    /// A tile bigger than this, and than the canvas twice over, is drawn
    /// smaller and made larger.
    const MOST: f64 = (4096 * 4096) as f64;
    let (sx, sy) = transform.pre_concat(pattern.transform()).get_scale();
    let rect = pattern.rect();
    let (mut width, mut height) = (rect.width() * sx, rect.height() * sy);
    let canvas = ctx.max_bbox.width() as f64 * ctx.max_bbox.height() as f64 / 25.0;
    let over = width as f64 * height as f64 / MOST.max(canvas * 2.0);
    if over > 1.0 {
        let less = over.sqrt() as f32;
        (width, height) = (width / less, height / less);
    }
    let size = IntSize::from_wh(width.round() as u32, height.round() as u32)?;
    Some((size, size.width() as f32 / rect.width(), size.height() as f32 / rect.height()))
}

/// The heights between which a thing lies that reaches `reach` beyond
/// `bounds`; None if it leaves the rows held as they are.
fn meets(canvas: &Layer, bounds: Rect, reach: f32, ts: Transform) -> Option<(f32, f32)> {
    let (x0, y0, x1, y1) = on_canvas(bounds, ts);
    let rx = reach * (ts.sx.abs() + ts.kx.abs());
    let ry = reach * (ts.sy.abs() + ts.ky.abs());
    let (y0, y1) = (y0 - ry, y1 + ry);
    let outside = canvas.misses(y0, y1) || x1 + rx + 2.0 < 0.0 || x0 - rx - 2.0 > canvas.width as f32;
    (!outside).then_some((y0, y1))
}

fn linear_gradient(gradient: &usvg::LinearGradient, opacity: usvg::Opacity) -> Option<Shader<'static>> {
    let (mode, stops) = gradient_stops(gradient, opacity);
    let (from, to) = ((gradient.x1(), gradient.y1()).into(), (gradient.x2(), gradient.y2()).into());
    tiny_skia::LinearGradient::new(from, to, stops, mode, gradient.transform())
}

fn radial_gradient(gradient: &usvg::RadialGradient, opacity: usvg::Opacity) -> Option<Shader<'static>> {
    let (mode, stops) = gradient_stops(gradient, opacity);
    tiny_skia::RadialGradient::new(
        (gradient.fx(), gradient.fy()).into(),
        gradient.fr().get(),
        (gradient.cx(), gradient.cy()).into(),
        gradient.r().get(),
        stops,
        mode,
        gradient.transform(),
    )
}

fn gradient_stops(gradient: &usvg::BaseGradient, opacity: usvg::Opacity) -> (SpreadMode, Vec<GradientStop>) {
    let mode = match gradient.spread_method() {
        usvg::SpreadMethod::Pad => SpreadMode::Pad,
        usvg::SpreadMethod::Reflect => SpreadMode::Reflect,
        usvg::SpreadMethod::Repeat => SpreadMode::Repeat,
    };
    let mut stops: Vec<(f32, Color)> = gradient
        .stops()
        .iter()
        .map(|stop| {
            let alpha = stop.opacity() * opacity;
            (stop.offset().get(), Color::from_rgba8(stop.color().red, stop.color().green, stop.color().blue, alpha.to_u8()))
        })
        .collect();
    if gradient.color_interpolation() == usvg::ColorInterpolation::LinearRGB {
        stops = linear_rgb_stops(&stops);
    }
    (mode, stops.into_iter().map(|(offset, color)| GradientStop::new(offset, color)).collect())
}

/// A gradient that is even in linear light, as one with stops close enough to
/// be even in sRGB.
fn linear_rgb_stops(stops: &[(f32, Color)]) -> Vec<(f32, Color)> {
    const MAX_DEPTH: u8 = 8;
    const TOLERANCE: f32 = 0.5 / 255.0;
    type Rgba = [f32; 4];

    fn mix(a: Rgba, b: Rgba, t: f32) -> Rgba {
        std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
    }
    fn to_linear(c: Rgba) -> Rgba {
        let f = |v: f32| if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
        [f(c[0]), f(c[1]), f(c[2]), c[3]]
    }
    fn to_srgb(c: Rgba) -> Rgba {
        let f = |v: f32| if v <= 0.0031308 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
        [f(c[0]), f(c[1]), f(c[2]), c[3]]
    }
    #[rustfmt::skip]
    fn split((a, b): (Rgba, Rgba), (pos_a, pos_b): (f32, f32), (t0, c0): (f32, Rgba), (t1, c1): (f32, Rgba), depth: u8, out: &mut Vec<(f32, Color)>) {
        let t = (t0 + t1) / 2.0;
        let exact = to_srgb(mix(a, b, t));
        let approx = mix(c0, c1, 0.5);
        let close = (0..3).all(|i| (exact[i] - approx[i]).abs() <= TOLERANCE);
        if close || depth == MAX_DEPTH {
            return;
        }
        split((a, b), (pos_a, pos_b), (t0, c0), (t, exact), depth + 1, out);
        if let Some(color) = Color::from_rgba(exact[0], exact[1], exact[2], exact[3]) {
            out.push((pos_a + (pos_b - pos_a) * t, color));
        }
        split((a, b), (pos_a, pos_b), (t, exact), (t1, c1), depth + 1, out);
    }

    let rgba = |c: Color| [c.red(), c.green(), c.blue(), c.alpha()];
    let mut out = Vec::with_capacity(stops.len());
    for pair in stops.windows(2) {
        let (c0, c1) = (rgba(pair[0].1), rgba(pair[1].1));
        let positions = (pair[0].0, pair[1].0);
        out.push(pair[0]);
        if positions.0 < positions.1 {
            split((to_linear(c0), to_linear(c1)), positions, (0.0, c0), (1.0, c1), 0, &mut out);
        }
    }
    out.extend(stops.last());
    out
}

// Clip paths, masks, filters.

impl Walk<'_> {
    fn clip(&self, clip: &usvg::ClipPath, transform: Transform, layer: &mut Layer) -> Result<(), Error> {
        self.going_on()?;
        if let Some(clip) = clip.clip_path() {
            self.clip(clip, transform, layer)?;
        }
        let ts = transform.pre_concat(clip.transform());
        // What is still black hides the layer.
        let hole = |top: u32, rows: u32| -> Result<Layer, Error> {
            let mut hole = self.layer(layer.width, layer.height, top, rows, layer.at)?;
            hole.canvas().fill(Color::BLACK);
            self.clip_shapes(clip.root(), BlendMode::Clear, ts, &mut hole)?;
            Ok(hole)
        };
        let Some((y0, y1)) = upright(clip.root(), ts) else {
            let hole = hole(layer.top, layer.rows)?;
            hide(&mut layer.data, &hole.data);
            self.done(hole);
            return Ok(());
        };
        // An upright rectangle, as most are, has the same row all the way down, but for
        // its ends: one is drawn, not all.
        let part = |y: u32| match y as f32 {
            y if y + 3.0 < y0 || y - 3.0 > y1 => Some(false),
            y if y - 3.0 > y0 && y + 3.0 < y1 => Some(true),
            _ => None,
        };
        let mut last: Option<(Option<bool>, Layer)> = None;
        for (y, drawn) in (layer.top..).zip(layer.data.chunks_exact_mut(layer.width as usize * 4)) {
            let part = part(y);
            let black = match last.take() {
                Some((of, black)) if of.is_some() && of == part => black,
                old => {
                    if let Some((_, old)) = old {
                        self.done(old);
                    }
                    hole(y, 1)?
                }
            };
            hide(drawn, &black.data);
            last = Some((part, black));
        }
        if let Some((_, black)) = last {
            self.done(black);
        }
        Ok(())
    }

    fn clip_shapes(&self, parent: &Group, mode: BlendMode, transform: Transform, canvas: &mut Layer) -> Result<(), Error> {
        for child in parent.children() {
            match child {
                Node::Path(path) => {
                    if path.is_visible() {
                        // (Not used: a clip path's own colours don't count.)
                        let one = IntRect::from_xywh(0, 0, 1, 1).expect("a rectangle");
                        let ctx = Context { max_bbox: one, needed_bbox: one };
                        self.fill(path, mode, &ctx, transform, canvas)?;
                    }
                }
                Node::Text(text) => self.clip_shapes(text.flattened(), mode, transform, canvas)?,
                Node::Group(group) => {
                    let transform = transform.pre_concat(group.transform());
                    match group.clip_path() {
                        // A child with a clip path of its own is drawn apart
                        // and clipped before it takes part.
                        Some(clip) => {
                            let mut apart = canvas.alike()?;
                            self.clip_shapes(group, BlendMode::SourceOver, transform, &mut apart)?;
                            self.clip(clip, transform, &mut apart)?;
                            let paint = tiny_skia::PixmapPaint { blend_mode: BlendMode::Xor, ..Default::default() };
                            canvas.canvas().draw_pixmap(0, 0, apart.pixels(), &paint, Transform::identity(), None);
                        }
                        None => self.clip_shapes(group, mode, transform, canvas)?,
                    }
                }
                Node::Image(_) => {}
            }
        }
        Ok(())
    }

    fn mask(&self, mask: &usvg::Mask, ctx: &Context, transform: Transform, layer: &mut Layer) -> Result<(), Error> {
        self.going_on()?;
        if mask.root().children().is_empty() {
            layer.data.fill(0);
            return Ok(());
        }

        let mut content = layer.alike()?;
        self.nodes(mask.root(), ctx, transform, &mut content)?;
        // The mask counts inside its own rectangle only.
        let region = zeros(layer.width as usize * layer.rows as usize)?;
        let mut region = Mask::from_rows(region, layer.width, layer.height, layer.top, layer.rows).expect("the layer's size");
        region.fill_path(&PathBuilder::from_rect(mask.rect().to_rect()), FillRule::Winding, true, transform);
        content.canvas().apply_mask(&region);

        if let Some(mask) = mask.mask() {
            self.mask(mask, ctx, transform, layer)?;
        }

        let luminance = mask.kind() == usvg::MaskType::Luminance;
        if luminance && mask.color_interpolation() == usvg::ColorInterpolation::LinearRGB {
            into_linear_rgb(&mut content.data);
        }
        let kind = if luminance { MaskType::Luminance } else { MaskType::Alpha };
        let held = PixmapRef::from_bytes(&content.data, content.width, content.rows).expect("the layer's size");
        let shown = Mask::from_pixmap(held, kind);
        for (pixel, &a) in layer.data.chunks_exact_mut(4).zip(shown.data()) {
            for d in pixel {
                *d = times(*d, a);
            }
        }
        Ok(())
    }

    /// One filter over a whole layer. A cancel is heard before each step of
    /// it: a blur of 5 megapixels is some 20 ms.
    fn filter(&self, filter: &usvg::filter::Filter, ts: Transform, layer: &mut Layer) -> Result<(), Error> {
        let (sx, sy) = ts.get_scale();
        let transform = filtra::Transform::new(sx, sy, ts.tx, ts.ty);
        let (width, height) = (layer.width, layer.height);
        if endless(filter, width, height) {
            return Ok(());
        }
        let plan = filtra::Plan::new(filter, transform, width, height);
        // (It takes its buffers without asking.)
        let _told = there_is_ram(buffers(&plan, width, height))?;
        let failed = OnceCell::new();
        let go_on = || failed.get().is_none() && self.going_on().is_ok();
        let target = cpu::PixmapMut::from_data(&mut layer.data, width, height);
        let done = plan.apply_while(target, &mut cpu::BufferPool::new(0), &go_on, |root, subregion, rect, data| {
            // usvg places the content relative to the corner of the subregion.
            let ts = Transform::from_row(
                transform.sx,
                0.0,
                0.0,
                transform.sy,
                subregion.x * transform.sx + transform.tx - rect.x0 as f32,
                subregion.y * transform.sy + transform.ty - rect.y0 as f32,
            );
            if let Err(e) = self.picture_for_filter(root, ts, rect.width(), rect.height(), data) {
                let _ = failed.set(e);
            }
        });
        match failed.into_inner() {
            Some(e) => Err(e),
            None if done => Ok(()),
            None => Err(Error::cancelled()),
        }
    }

    fn picture_for_filter(&self, root: &Group, ts: Transform, width: u32, height: u32, data: &mut [u8]) -> Result<(), Error> {
        if IntSize::from_wh(width, height).is_none() {
            return Ok(());
        }
        let mut layer = Layer::new(width, height, 0, height, None)?;
        let ctx = Context { max_bbox: layer.whole(), needed_bbox: layer.whole() };
        self.nodes(root, &ctx, ts, &mut layer)?;
        if let Some(data) = data.get_mut(..layer.data.len()) {
            data.copy_from_slice(&layer.data);
        }
        Ok(())
    }
}

/// About how many dashes `stroke` has along `path`: rather more than less, and
/// no more than tiny-skia makes.
fn dashes(path: &tiny_skia::Path, stroke: &usvg::Stroke) -> u64 {
    const MOST: f64 = 1_000_000.0;
    let Some(lengths) = stroke.dasharray() else { return 0 };
    let around: f64 = lengths.iter().map(|&l| l as f64).sum();
    let long: f64 = path.points().windows(2).map(|p| p[0].distance(p[1]) as f64).sum();
    (long / around * lengths.len() as f64).clamp(0.0, MOST) as u64
}

/// The bytes a filter takes beside its layer of `width` x `height` pixels.
fn buffers(plan: &filtra::Plan<Group>, width: u32, height: u32) -> u64 {
    /// A blur works in up to two pictures of its own, and has a third while
    /// one of them grows; dilate and erode in one.
    const WORK: u64 = 3;
    let one = plan.buffer_size().max(width as u64 * height as u64);
    (plan.buffer_count() as u64 + WORK).saturating_mul(one).saturating_mul(4)
}

/// Whether one step of a filter, which a cancel waits for, would take many
/// seconds: a matrix of thousands of numbers for every pixel. The picture is
/// drawn without the filter.
fn endless(filter: &usvg::filter::Filter, width: u32, height: u32) -> bool {
    /// Numbers times pixels: about a second.
    const MOST: u64 = 5_000_000_000;
    /// A matrix as big as this (12 x 12) is taken for a picture of any size.
    const SMALL: u64 = 144;
    let pixels = width as u64 * height as u64;
    filter.nodes().iter().any(|node| match &node.primitive {
        Primitive::ConvolveMatrix(c) => {
            let numbers = c.order_x as u64 * c.order_y as u64;
            numbers > SMALL && numbers.saturating_mul(pixels) > MOST
        }
        _ => false,
    })
}

/// Where a rectangle's top and bottom edges lie on the canvas, if there is only that
/// under `root` and its sides are upright there.
fn upright(root: &Group, ts: Transform) -> Option<(f32, f32)> {
    let [Node::Path(path)] = root.children() else { return None };
    let points = path.data().points();
    let r = path.data().bounds();
    let level = ts.kx == 0.0 && ts.ky == 0.0;
    let corner = |p: &tiny_skia::Point| (p.x == r.left() || p.x == r.right()) && (p.y == r.top() || p.y == r.bottom());
    // (Four corners, each beside the one before: a path that goes askew has two apart both ways.)
    let beside = |a: &tiny_skia::Point, b: &tiny_skia::Point| (a.x == b.x) != (a.y == b.y);
    use usvg::tiny_skia_path::PathVerb::{Line, Move};
    let lines = path.data().verbs().starts_with(&[Move, Line, Line, Line]) && points.len() == 4;
    let fine = level && lines && points.iter().all(corner) && (0..4).all(|i| beside(&points[i], &points[(i + 1) % 4]));
    let (_, y0, _, y1) = on_canvas(r, ts);
    (fine && y0.is_finite() && y1.is_finite()).then_some((y0, y1))
}

/// Let `drawn` through where `black` isn't. (A stretch at a time: mostly nothing is
/// black there, or nothing drawn.)
fn hide(drawn: &mut [u8], black: &[u8]) {
    for (drawn, black) in drawn.chunks_mut(64).zip(black.chunks(64)) {
        if black.iter().fold(0, |any, b| any | b) == 0 || drawn.iter().fold(0, |any, d| any | d) == 0 {
            continue;
        }
        for (pixel, black) in drawn.chunks_exact_mut(4).zip(black.chunks_exact(4)) {
            let a = 255 - black[3];
            for d in pixel {
                *d = times(*d, a);
            }
        }
    }
}

/// `d * a / 255` as tiny-skia's low-precision pipeline has it.
#[inline(always)]
fn times(d: u8, a: u8) -> u8 {
    ((d as u16 * a as u16 + 255) >> 8) as u8
}

fn into_linear_rgb(data: &mut [u8]) {
    for p in data.chunks_exact_mut(4) {
        let a = p[3] as f32 / 255.0;
        for c in &mut p[..3] {
            let linear = SRGB_TO_LINEAR[(*c as f32 / a + 0.5) as u8 as usize];
            *c = (linear as f32 * a + 0.5) as u8;
        }
    }
}

#[rustfmt::skip]
const SRGB_TO_LINEAR: &[u8; 256] = &[
    0,   0,   0,   0,   0,   0,  0,    1,   1,   1,   1,   1,   1,   1,   1,   1,
    1,   1,   2,   2,   2,   2,  2,    2,   2,   2,   3,   3,   3,   3,   3,   3,
    4,   4,   4,   4,   4,   5,  5,    5,   5,   6,   6,   6,   6,   7,   7,   7,
    8,   8,   8,   8,   9,   9,  9,   10,  10,  10,  11,  11,  12,  12,  12,  13,
    13,  13,  14,  14,  15,  15,  16,  16,  17,  17,  17,  18,  18,  19,  19,  20,
    20,  21,  22,  22,  23,  23,  24,  24,  25,  25,  26,  27,  27,  28,  29,  29,
    30,  30,  31,  32,  32,  33,  34,  35,  35,  36,  37,  37,  38,  39,  40,  41,
    41,  42,  43,  44,  45,  45,  46,  47,  48,  49,  50,  51,  51,  52,  53,  54,
    55,  56,  57,  58,  59,  60,  61,  62,  63,  64,  65,  66,  67,  68,  69,  70,
    71,  72,  73,  74,  76,  77,  78,  79,  80,  81,  82,  84,  85,  86,  87,  88,
    90,  91,  92,  93,  95,  96,  97,  99, 100, 101, 103, 104, 105, 107, 108, 109,
    111, 112, 114, 115, 116, 118, 119, 121, 122, 124, 125, 127, 128, 130, 131, 133,
    134, 136, 138, 139, 141, 142, 144, 146, 147, 149, 151, 152, 154, 156, 157, 159,
    161, 163, 164, 166, 168, 170, 171, 173, 175, 177, 179, 181, 183, 184, 186, 188,
    190, 192, 194, 196, 198, 200, 202, 204, 206, 208, 210, 212, 214, 216, 218, 220,
    222, 224, 226, 229, 231, 233, 235, 237, 239, 242, 244, 246, 248, 250, 253, 255,
];

// Pictures inside.

impl Walk<'_> {
    fn image(&self, image: &usvg::Image, transform: Transform, canvas: &mut Layer) -> Result<(), Error> {
        if !image.is_visible() {
            return Ok(());
        }
        let Some((y0, y1)) = meets(canvas, image.bounding_box(), 0.0, transform) else { return Ok(()) };
        self.going_on()?;
        if let ImageKind::SVG(tree) = image.kind() {
            let mut layer = canvas.alike()?;
            let ctx = Context { max_bbox: max_filter_bbox(layer.width, layer.height), needed_bbox: layer.whole() };
            self.nodes(tree.root(), &ctx, transform, &mut layer)?;
            canvas.canvas().draw_layer(layer.pixels(), 0, 0, 1.0);
            return Ok(());
        }
        let key = Key::of(What::Raster, images::bytes(image.kind()), Transform::default());
        let Some(raster) = self.kept.rasters.get(self.kept, key, canvas.at, y0, y1, || images::decode(image.kind(), self.stop))? else {
            return Ok(());
        };
        let Some(rect) = Rect::from_xywh(0.0, 0.0, raster.width as f32, raster.height as f32) else { return Ok(()) };
        let quality = match image.rendering_mode() {
            usvg::ImageRendering::OptimizeQuality | usvg::ImageRendering::HighQuality => FilterQuality::Bicubic,
            usvg::ImageRendering::Smooth => FilterQuality::Bilinear,
            _ => FilterQuality::Nearest,
        };
        let Some(pixels) = PixmapRef::from_bytes(&raster.data, raster.width, raster.height) else { return Ok(()) };
        let paint = Paint { shader: Pattern::new(pixels, SpreadMode::Pad, quality, 1.0, Transform::default()), ..Paint::default() };
        canvas.canvas().fill_rect(rect, &paint, transform, None);
        Ok(())
    }
}

// What it will take.

/// What drawing a view takes, found by a walk that draws nothing.
#[derive(Debug, Default)]
struct Needs {
    /// Things drawn, those of a clip path, a mask or a tile each time.
    things: u64,
    points: u64,
    /// The most layers over each other in a band.
    layers: usize,
    /// The most groups inside each other.
    deep: usize,
    /// Groups with filters, not counting those inside such groups.
    filters: usize,
    /// Pixels filtered.
    filtered: u64,
    /// The bytes of what is kept for all bands, if all were kept at once.
    kept: u64,
    /// The most bytes one such thing takes to be made.
    once: u64,
}

/// More of the memory than one part in this isn't kept.
const KEPT_SHARE: u64 = 8;
/// And never more than that.
const MOST_KEPT: u64 = 2 << 30;
/// The same for a drawing whose view is drawn at once: only what is used again
/// and again is worth keeping there.
const MOST_KEPT_AT_ONCE: u64 = 512 << 20;
/// Pixels filtered, each step of a filter counted: some ten minutes on one
/// core. More is refused, unless the drawing itself is that big.
const MOST_FILTERED: u64 = 100_000_000_000;

/// Where the survey is.
#[derive(Clone, Copy, Default)]
struct On {
    layers: usize,
    deep: usize,
    /// The bytes held by the layers drawn once that this one is on; 0: it is
    /// drawn by bands.
    once: u64,
}

struct Survey<'a> {
    needs: &'a mut Needs,
    /// The tiles and the pictures inside that are counted.
    seen: HashSet<Key>,
}

/// Whether a box on a canvas meets it (NaN: yes).
fn shows((x0, y0, x1, y1): (f32, f32, f32, f32), ctx: &Context) -> bool {
    let (width, height) = (ctx.needed_bbox.width() as f32, ctx.needed_bbox.height() as f32);
    !(x1 + 2.0 < 0.0 || y1 + 2.0 < 0.0 || x0 - 2.0 > width || y0 - 2.0 > height)
}

impl Survey<'_> {
    fn thing(&mut self) -> Result<(), Error> {
        self.things(1)
    }

    /// `n` more things, or as much work as `n` things.
    fn things(&mut self, n: usize) -> Result<(), Error> {
        /// More than the biggest map has: a few seconds of drawing.
        const MOST: u64 = 5_000_000;
        self.needs.things += n as u64;
        if self.needs.things > MOST {
            return Err(Error::too_big(messages::SVG_TOO_MUCH).final_());
        }
        Ok(())
    }

    fn nodes(&mut self, parent: &Group, ctx: &Context, transform: Transform, on: On) -> Result<(), Error> {
        for node in parent.children() {
            match node {
                Node::Group(group) => self.group(group, ctx, transform, on)?,
                Node::Text(text) => self.group(text.flattened(), ctx, transform, on)?,
                Node::Path(path) => {
                    self.thing()?;
                    self.needs.points += path.data().len() as u64;
                    let paints = [path.fill().map(|f| f.paint()), path.stroke().map(|s| s.paint())];
                    for paint in paints.into_iter().flatten() {
                        // (A gradient is made ready for each use of it.)
                        match paint {
                            usvg::Paint::Color(_) => {}
                            usvg::Paint::LinearGradient(g) => self.things(g.stops().len() / 8)?,
                            usvg::Paint::RadialGradient(g) => self.things(g.stops().len() / 8)?,
                            usvg::Paint::Pattern(pattern) => self.tile(pattern, ctx, transform, on)?,
                        }
                    }
                }
                Node::Image(image) => {
                    self.thing()?;
                    if let ImageKind::SVG(tree) = image.kind() {
                        // (On a canvas like this one: `Walk::image`.)
                        let on = self.on_top(on, ctx);
                        self.nodes(tree.root(), ctx, transform, on)?;
                    } else if image.is_visible() && shows(on_canvas(image.bounding_box(), transform), ctx) {
                        self.raster(image.kind(), on);
                    }
                }
            }
        }
        Ok(())
    }

    /// A picture inside, each once.
    fn raster(&mut self, kind: &ImageKind, on: On) {
        if !self.seen.insert(Key::of(What::Raster, images::bytes(kind), Transform::default())) {
            return;
        }
        let (kept, once) = images::takes(kind);
        self.needs.kept = self.needs.kept.saturating_add(kept);
        self.needs.once = self.needs.once.max(on.once.saturating_add(once));
    }

    /// One more layer of the canvas' size over `on`.
    fn on_top(&mut self, on: On, ctx: &Context) -> On {
        let on = if on.once == 0 {
            On { layers: on.layers + 1, deep: on.deep + 1, ..on }
        } else {
            let more = ctx.needed_bbox.width() as u64 * ctx.needed_bbox.height() as u64 * 4;
            On { once: on.once.saturating_add(more), deep: on.deep + 1, ..on }
        };
        self.needs.layers = self.needs.layers.max(on.layers);
        self.needs.deep = self.needs.deep.max(on.deep);
        self.needs.once = self.needs.once.max(on.once);
        on
    }

    fn group(&mut self, group: &Group, ctx: &Context, transform: Transform, on: On) -> Result<(), Error> {
        self.thing()?;
        let on = On { deep: on.deep + 1, ..on };
        self.needs.deep = self.needs.deep.max(on.deep);
        let transform = transform.pre_concat(group.transform());
        if !group.should_isolate() {
            return self.nodes(group, ctx, transform, on);
        }
        let Some(place) = Place::of(group, ctx, transform) else { return Ok(()) };
        let (width, height) = (place.ibbox.width(), place.ibbox.height());
        let bytes = width as u64 * height as u64 * 4;
        // (The box of a layer with filters may be bigger than its canvas.)
        let inner = Context { max_bbox: place.ctx.max_bbox, needed_bbox: IntRect::from_xywh(0, 0, width, height).unwrap_or(ctx.needed_bbox) };
        let on = if group.filters().is_empty() {
            self.on_top(on, &inner)
        } else {
            if on.once == 0 {
                self.needs.filters += 1;
                self.needs.kept = self.needs.kept.saturating_add(bytes);
            }
            On { once: on.once.saturating_add(bytes), ..on }
        };
        self.needs.once = self.needs.once.max(on.once);
        self.nodes(group, &place.ctx, place.transform, on)?;
        for filter in group.filters() {
            let (sx, sy) = place.transform.get_scale();
            let ts = filtra::Transform::new(sx, sy, place.transform.tx, place.transform.ty);
            let more = buffers(&filtra::Plan::new(filter, ts, width, height), width, height);
            let on = On { once: on.once.saturating_add(more), ..on };
            self.needs.once = self.needs.once.max(on.once);
            self.needs.filtered = self.needs.filtered.saturating_add(bytes / 4 * filter.nodes().len() as u64);
            for node in filter.nodes() {
                if let Primitive::Image(root) = &node.primitive {
                    let ctx = Context { max_bbox: inner.needed_bbox, needed_bbox: inner.needed_bbox };
                    let on = self.on_top(on, &ctx);
                    self.nodes(root, &ctx, place.transform, on)?;
                }
            }
        }
        if let Some(clip) = group.clip_path() {
            self.clip(clip, &inner, place.transform, on)?;
        }
        let (mut mask, mut on) = (group.mask(), on);
        while let Some(this) = mask {
            on = self.on_top(on, &inner);
            self.nodes(this.root(), &place.ctx, place.transform, on)?;
            mask = this.mask();
        }
        Ok(())
    }

    fn clip(&mut self, clip: &usvg::ClipPath, ctx: &Context, transform: Transform, on: On) -> Result<(), Error> {
        let (mut clip, mut on) = (Some(clip), on);
        while let Some(this) = clip {
            self.thing()?;
            on = self.on_top(on, ctx);
            self.clip_shapes(this.root(), ctx, transform.pre_concat(this.transform()), on)?;
            clip = this.clip_path();
        }
        Ok(())
    }

    fn clip_shapes(&mut self, parent: &Group, ctx: &Context, transform: Transform, on: On) -> Result<(), Error> {
        for child in parent.children() {
            self.thing()?;
            let group = match child {
                Node::Path(path) => {
                    self.needs.points += path.data().len() as u64;
                    continue;
                }
                Node::Text(text) => text.flattened(),
                Node::Group(group) => group,
                Node::Image(_) => continue,
            };
            let transform = transform.pre_concat(group.transform());
            let on = if group.clip_path().is_some() { self.on_top(on, ctx) } else { On { deep: on.deep + 1, ..on } };
            self.needs.deep = self.needs.deep.max(on.deep);
            self.clip_shapes(group, ctx, transform, on)?;
            if let Some(clip) = group.clip_path() {
                self.clip(clip, ctx, transform, on)?;
            }
        }
        Ok(())
    }

    fn tile(&mut self, pattern: &usvg::Pattern, ctx: &Context, transform: Transform, on: On) -> Result<(), Error> {
        let Some((size, sx, sy)) = tile_size(pattern, ctx, transform) else { return Ok(()) };
        if !self.seen.insert(Key::of_tile(pattern, ctx, sx, sy)) {
            return Ok(());
        }
        let bytes = size.width() as u64 * size.height() as u64 * 4;
        self.needs.kept = self.needs.kept.saturating_add(bytes);
        let on = On { once: on.once.saturating_add(bytes), deep: on.deep + 1, ..on };
        self.needs.once = self.needs.once.max(on.once);
        self.needs.deep = self.needs.deep.max(on.deep);
        let ctx = Context { max_bbox: ctx.max_bbox, needed_bbox: IntRect::from_xywh(0, 0, size.width(), size.height()).unwrap_or(ctx.needed_bbox) };
        self.nodes(pattern.root(), &ctx, Transform::from_scale(sx, sy), on)
    }
}

// What the bands share.

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum What {
    Fill,
    Stroke,
    Layer,
    Tile,
    Raster,
}

/// A thing of the tree, by its place in memory (the tree stays where it is),
/// under a transform.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Key {
    what: What,
    of: usize,
    transform: [u32; 6],
    more: [i32; 4],
}

impl Key {
    fn of<T>(what: What, of: &T, ts: Transform) -> Key {
        let transform = [ts.sx, ts.kx, ts.ky, ts.sy, ts.tx, ts.ty].map(f32::to_bits);
        Key { what, of: of as *const T as usize, transform, more: [0; 4] }
    }

    fn of_tile(pattern: &usvg::Pattern, ctx: &Context, sx: f32, sy: f32) -> Key {
        let more = [ctx.max_bbox.x(), ctx.max_bbox.y(), ctx.max_bbox.width() as i32, ctx.max_bbox.height() as i32];
        Key { more, ..Key::of(What::Tile, pattern, Transform::from_scale(sx, sy)) }
    }
}

/// One thing kept: whoever comes first makes it, the others wait for it.
type Slot<T> = Arc<OnceLock<Option<Arc<T>>>>;

struct Entry<T> {
    slot: Slot<T>,
    /// The units of rows it is needed in.
    units: std::ops::Range<usize>,
    /// When it was asked for last, counted in askings.
    asked: usize,
}

struct Shelf<T>(Mutex<HashMap<Key, Entry<T>>>);

/// A thing on a shelf, and the bytes it takes there.
trait Bytes {
    fn bytes(&self) -> u64;
}

impl Bytes for Shape {
    /// (Not looked at: there are few of them where a view is drawn at once.)
    fn bytes(&self) -> u64 {
        0
    }
}

impl Bytes for Layer {
    fn bytes(&self) -> u64 {
        self.data.len() as u64
    }
}

impl Bytes for Raster {
    fn bytes(&self) -> u64 {
        self.data.len() as u64
    }
}

/// What bands have made for each other, and which rows are in.
struct Kept {
    shapes: Shelf<Shape>,
    layers: Shelf<Layer>,
    rasters: Shelf<Raster>,
    filled: Vec<AtomicBool>,
    /// Times that something was asked for.
    asked: AtomicUsize,
    /// The most bytes on each shelf; None: what is needed stays there.
    most: Option<u64>,
}

impl Kept {
    fn new(height: u32) -> Kept {
        Kept {
            shapes: Shelf::new(),
            layers: Shelf::new(),
            rasters: Shelf::new(),
            filled: (0..height.div_ceil(UNIT)).map(|_| AtomicBool::new(false)).collect(),
            asked: AtomicUsize::new(0),
            most: None,
        }
    }

    /// The units of rows a thing between two heights of a canvas is needed in.
    fn units(&self, at: Option<i32>, y0: f32, y1: f32) -> std::ops::Range<usize> {
        let all = 0..self.filled.len();
        let Some(at) = at else { return all };
        let unit = |y: f32| ((y + at as f32) / UNIT as f32).max(0.0) as usize;
        unit(y0 - 3.0).min(all.end)..unit(y1 + 3.0).saturating_add(1).min(all.end)
    }

    /// Rows are in: what no other row needs is let go. True when that was the
    /// last of them; then all may be asked for again.
    fn filled(&self, y0: u32, y1: u32) -> bool {
        for unit in y0 / UNIT..y1.div_ceil(UNIT) {
            self.filled[unit as usize].store(true, Ordering::Release);
        }
        let all = self.filled.iter().all(|f| f.load(Ordering::Acquire));
        if self.asked.load(Ordering::Acquire) != 0 {
            self.shapes.let_go(self);
            self.layers.let_go(self);
            self.rasters.let_go(self);
        }
        if all {
            self.filled.iter().for_each(|f| f.store(false, Ordering::Release));
        }
        all
    }
}

impl<T: Bytes> Shelf<T> {
    fn new() -> Shelf<T> {
        Shelf(Mutex::new(HashMap::new()))
    }

    /// The thing `key` says, made by `make` if it isn't there; needed by the
    /// rows between two heights of the canvas that lies at `at` (`Layer`).
    fn get(
        &self,
        kept: &Kept,
        key: Key,
        at: Option<i32>,
        y0: f32,
        y1: f32,
        make: impl FnOnce() -> Result<Option<T>, Error>,
    ) -> Result<Option<Arc<T>>, Error> {
        let slot = {
            let mut shelf = lock(&self.0);
            let entry = shelf.entry(key).or_insert_with(|| Entry { slot: Slot::default(), units: kept.units(at, y0, y1), asked: 0 });
            entry.asked = kept.asked.fetch_add(1, Ordering::AcqRel);
            entry.slot.clone()
        };
        if let Some(made) = slot.get() {
            return Ok(made.clone());
        }
        let mut failed = None;
        let made = slot.get_or_init(|| match make() {
            Ok(made) => made.map(Arc::new),
            Err(e) => {
                failed = Some(e);
                None
            }
        });
        match failed {
            // (Those that waited get nothing; the load ends with this error.)
            Some(e) => {
                lock(&self.0).remove(&key);
                Err(e)
            }
            None => {
                if let Some(most) = kept.most {
                    self.shorten(most, key);
                }
                Ok(made.clone())
            }
        }
    }

    fn let_go(&self, kept: &Kept) {
        let mut shelf = lock(&self.0);
        if !shelf.is_empty() {
            shelf.retain(|_, entry| !kept.filled[entry.units.clone()].iter().all(|f| f.load(Ordering::Acquire)));
        }
    }

    /// What was last asked for the longest ago is let go until there are
    /// `most` bytes at the most, or only the thing just made.
    fn shorten(&self, most: u64, new: Key) {
        let mut shelf = lock(&self.0);
        let bytes = |entry: &Entry<T>| entry.slot.get().and_then(Option::as_ref).map_or(0, |made| made.bytes());
        let mut all: u64 = shelf.values().map(bytes).sum();
        while all > most {
            let others = shelf.iter().filter(|(key, entry)| **key != new && bytes(entry) > 0);
            let Some((&oldest, _)) = others.min_by_key(|(_, entry)| entry.asked) else { return };
            all -= shelf.remove(&oldest).map_or(0, |entry| bytes(&entry));
        }
    }
}
