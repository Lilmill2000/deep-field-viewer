//! SVG and SVGZ (PHASE6_DESIGN 5.3, F7): `read.rs` makes a tree of the file
//! (usvg), `draw.rs` draws any rows of it at any size, `fonts.rs` finds the
//! fonts for its text and `images.rs` reads the pictures inside it.
//!
//! A drawing has no pixels of its own. It is drawn at the size asked for
//! (`how::asked().size`), else at the size the file names, a CSS px (1/96 inch)
//! a pixel. For the viewer it is drawn as large as its window, and what is looked
//! at from nearer again (`sizeless.rs`, F19).

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};

use crate::budget::Budget;
use crate::error::Error;
use crate::how::{self, How};
use crate::messages;
use crate::planner::Planned;
use crate::rich::{More, Picture, Samples};
use crate::sizeless::{self, size_at, Draws, Sizeless, MAX_SIDE};
use crate::sniff::Kind;
use crate::store::{Fill, Header, Opaque, Plan};
use crate::PAGE;

mod draw;
pub mod fonts;
mod images;
mod read;

pub(crate) use draw::{Drawing, View};
#[doc(hidden)] // (For the tests.)
pub use read::options;

/// The kind is opened, listed and offered.
pub const READY: bool = true;

/// The long side of a drawing whose own size is more than that: such a file
/// has its size in the wrong unit, or is a sign to be printed.
const TOO_LARGE_SIDE: u32 = 8192;

/// The picture at the size asked for. `Ok(None)`: not an SVG.
pub(crate) fn plan(path: &Path, kind: Kind, budget: Budget) -> Result<Option<Planned>, Error> {
    if kind != Kind::Svg {
        return Ok(None);
    }
    let mut header = Header::new(path, kind);
    // (Asked here: the drawing may be read on another thread.)
    let (asked, room) = (how::asked(), sizeless::room());
    let text = std::fs::metadata(&header.file).map_or(0, |m| m.len());
    let drawing = read::tree(&header.file, budget, |tree| {
        let own = (tree.size().width(), tree.size().height());
        let view = view_of(own, asked)?;
        (header.width, header.height) = (view.width, view.height);
        if let Some(scale) = sizeless::asked((view.width, view.height), room.as_ref(), budget) {
            let (drawing, held) = shown(Arc::new(tree), view, scale, text, budget)?;
            header.sizeless = Some(held);
            return Ok(drawing);
        }
        // (The frame, and what a band takes beside it.)
        let memory = budget.ram.saturating_sub(view.width as u64 * view.height as u64 * 3);
        Drawing::new(Arc::new(tree), view, memory)
    })?;
    header.how = "SVG via resvg".to_string();
    header.drawn = true;
    let scratch = drawing.scratch(header.band_h);
    // (What a drawing leaves clear can be seen through, and nearly all do. One that
    // doesn't says so once it is drawn: `Bands::opaque`.)
    header.alpha = true;
    header.more = Some(More { alpha: true, bits: 8, brightened: false, measured: None });
    let left = Mutex::new(vec![true; drawing.view().height as usize]);
    let bands = Bands { drawing, seen_through: AtomicBool::new(false), left, opaque: header.opaque.clone() };
    Ok(Some((header, Plan::Bands { fill: Box::new(bands), scratch })))
}

/// The drawing in the file at `path`, opened as `how` says, with what is clear
/// in it left clear, for the formats that keep that (`rich/`, items E5 and E6):
/// RGBA, the colours not multiplied.
pub fn picture(path: &Path, how: How, budget: Budget, stop: &AtomicI32) -> Result<Picture, Error> {
    let drawing = read::tree(path, budget, |tree| {
        let own = (tree.size().width(), tree.size().height());
        let view = view_of(own, how)?;
        let memory = budget.ram.saturating_sub(view.width as u64 * view.height as u64 * 4);
        Drawing::new(Arc::new(tree), view, memory)
    })?;
    let view = drawing.view();
    let mut picture = Picture::blank(view.width, view.height, true, 8)?;
    let Samples::U8(samples) = &mut picture.samples else { return Err(Error::internal("8 bits were asked for")) };
    let row = view.width as usize * 4;
    let band = crate::BAND as usize * row;
    let bands = samples.len().div_ceil(band);
    // (Every band's rows go to its own part.)
    let parts: Vec<_> = samples.chunks_mut(band).map(|part| Mutex::new(Some(part))).collect();
    crate::work::run_tasks(bands, drawing.workers(budget.workers), stop, |b| {
        let part = parts[b].lock().unwrap_or_else(|p| p.into_inner()).take();
        let part = part.ok_or_else(|| Error::internal("a band was drawn twice"))?;
        let y0 = b as u32 * crate::BAND;
        drawing.rows(y0, y0 + (part.len() / row) as u32, stop, |rows| {
            for (to, from) in part.chunks_exact_mut(4).zip(rows.chunks_exact(4)) {
                to.copy_from_slice(&divided([from[0], from[1], from[2], from[3]]));
            }
        })
    })?;
    drop(parts);
    Ok(picture)
}

/// A size asked for, if it is one that is drawn.
pub(crate) fn sized(w: u32, h: u32) -> Result<(u32, u32), Error> {
    if w == 0 || h == 0 {
        return Err(Error::value(messages::NOTHING_TO_SAVE));
    }
    if w > MAX_SIDE || h > MAX_SIDE {
        return Err(Error::too_big(messages::svg_too_large(w.into(), h.into(), MAX_SIDE.into())).final_());
    }
    Ok((w, h))
}

/// What of a drawing `own` pixels big `how` asks for.
fn view_of(own: (f32, f32), how: How) -> Result<View, Error> {
    Ok(match (how.size, how.part) {
        (Some((w, h)), Some(part)) => part_at(own, part, sized(w, h)?),
        (Some((w, h)), None) => whole_at(own, sized(w, h)?),
        (None, _) => own_view(own),
    })
}

/// All of a drawing `own` pixels big, at `size`.
fn whole_at(own: (f32, f32), (width, height): (u32, u32)) -> View {
    View { sx: width as f32 / own.0, sy: height as f32 / own.1, x: 0.0, y: 0.0, width, height }
}

/// A part of a drawing `own` pixels big, at `size`.
fn part_at(own: (f32, f32), [left, top, wide, high]: [f64; 4], (width, height): (u32, u32)) -> View {
    let whole = own_view(own);
    let (x, y) = (width as f64 / wide, height as f64 / high);
    let of = |scale: f32, times: f64| (scale as f64 * times) as f32;
    View { sx: of(whole.sx, x), sy: of(whole.sy, y), x: (left * x) as f32, y: (top * y) as f32, width, height }
}

/// All of a drawing at its own size.
fn own_view(own: (f32, f32)) -> View {
    // (resvg's rounding: a part of a pixel is one more.)
    let size = [own.0, own.1].map(|side| (side.ceil().max(1.0) as u32).max(1));
    if size[0].max(size[1]) > MAX_SIDE {
        let less = |side: f32| ((side as f64 * TOO_LARGE_SIDE as f64 / own.0.max(own.1) as f64).round() as u32).clamp(1, TOO_LARGE_SIDE);
        return whole_at(own, (less(own.0), less(own.1)));
    }
    View { sx: 1.0, sy: 1.0, x: 0.0, y: 0.0, width: size[0], height: size[1] }
}

/// The part of a drawing whose own size is `whole`, with it all `scale` times as big.
/// (Whole pixels then: what covers all of it covers the last ones too.)
fn scaled(whole: &View, scale: f64, [x0, y0, x1, y1]: [u32; 4]) -> View {
    let (w, h) = size_at((whole.width, whole.height), scale);
    let of = |times: f32, side: u32, own: u32| (times as f64 * side as f64 / own as f64) as f32;
    View { sx: of(whole.sx, w, whole.width), sy: of(whole.sy, h, whole.height), x: x0 as f32, y: y0 as f32, width: x1 - x0, height: y1 - y0 }
}

/// A drawing as large as the room it is shown in, and what draws the parts of it
/// that are looked at from nearer.
fn shown(tree: Arc<usvg::Tree>, whole: View, scale: f64, text: u64, budget: Budget) -> Result<(Drawing, Sizeless), Error> {
    /// It has too much to be drawn as large as that (a filter's layers): so much
    /// smaller, then.
    const LESS: [f64; 4] = [1.0, 0.5, 0.25, 0.125];
    /// Not as small as that for want of memory.
    const SMALL: u32 = 64;
    let own = (whole.width, whole.height);
    let mut refused = None;
    for scale in LESS.map(|less| scale * less) {
        let (w, h) = size_at(own, scale);
        if refused.is_some() && w.max(h) < SMALL {
            break;
        }
        let memory = budget.ram.saturating_sub(w as u64 * h as u64 * 3);
        match Drawing::new(tree.clone(), scaled(&whole, scale, [0, 0, w, h]), memory) {
            Ok(drawing) => {
                let by = Parts { tree, whole, deep: drawing.deep(), holds: text + drawing.tree_bytes() };
                return Ok((drawing, Sizeless { scale, by: Arc::new(by) }));
            }
            Err(e) => refused = refused.or(Some(e)),
        }
    }
    Err(refused.unwrap_or_else(|| Error::internal("no size to draw at")))
}

/// Draws the parts of a drawing that is on the screen.
struct Parts {
    tree: Arc<usvg::Tree>,
    /// All of it at its own size.
    whole: View,
    /// `Drawing::deep`.
    deep: usize,
    holds: u64,
}

impl Draws for Parts {
    fn draw(&self, scale: f64, part: [u32; 4], budget: Budget, stop: &AtomicI32) -> Result<Vec<u8>, Error> {
        let [x0, y0, x1, y1] = part;
        if x1 <= x0 || y1 <= y0 || (x1 - x0).max(y1 - y0) > MAX_SIDE {
            return Err(Error::internal("a part of no size"));
        }
        let row = (x1 - x0) as usize * 3;
        let bytes = row * (y1 - y0) as usize;
        let mut rgb = Vec::new();
        draw::room_in(&mut rgb, bytes)?;
        rgb.resize(bytes, 0);
        let memory = budget.ram.saturating_sub(bytes as u64);
        let drawing = draw::with_a_stack(self.deep, || Drawing::new(self.tree.clone(), scaled(&self.whole, scale, part), memory))??;
        let bands: Vec<_> = rgb.chunks_mut(crate::BAND as usize * row).map(|band| Mutex::new(Some(band))).collect();
        crate::work::run_tasks(bands.len(), drawing.workers(budget.workers), stop, |b| {
            let band = bands[b].lock().unwrap_or_else(|p| p.into_inner()).take();
            let band = band.ok_or_else(|| Error::internal("a band was drawn twice"))?;
            let y0 = b as u32 * crate::BAND;
            drawing.rows(y0, y0 + (band.len() / row) as u32, stop, |drawn| on_page(drawn, band))
        })?;
        drop(bands);
        match stop.load(Ordering::Relaxed) {
            0 => Ok(rgb),
            _ => Err(Error::cancelled()),
        }
    }

    fn holds(&self) -> u64 {
        self.holds
    }
}

/// The colour of a pixel, not multiplied by its opacity any more.
fn divided([r, g, b, a]: [u8; 4]) -> [u8; 4] {
    if a == 0 || a == 255 {
        return [r, g, b, a];
    }
    let a32 = a as u32;
    let up = |c: u8| ((c as u32 * 510 + a32) / (2 * a32)).min(255) as u8;
    [up(r), up(g), up(b), a]
}

struct Bands {
    drawing: Drawing,
    /// Some of it can be.
    seen_through: AtomicBool,
    /// The rows that haven't been drawn yet; and what hears when all have, and
    /// nothing can be seen through in any.
    left: Mutex<Vec<bool>>,
    opaque: Opaque,
}

impl Bands {
    /// Rows `y0..y1` were drawn, and nothing shows through them.
    fn covered(&self, y0: u32, y1: u32) {
        let mut left = self.left.lock().unwrap_or_else(|p| p.into_inner());
        left[y0 as usize..y1 as usize].fill(false);
        if !left.contains(&true) {
            self.opaque.tell();
        }
    }
}

impl Fill for Bands {
    fn fill(&self, rows: &mut [u8], stride: usize, y0: u32, y1: u32) -> Result<(), Error> {
        self.fill_or_stop(rows, stride, y0, y1, &AtomicI32::new(0))
    }

    fn fill_or_stop(&self, rows: &mut [u8], stride: usize, y0: u32, y1: u32, stop: &AtomicI32) -> Result<(), Error> {
        let row = self.drawing.view().width as usize;
        let mut covered = !self.seen_through.load(Ordering::Relaxed);
        self.drawing.rows(y0, y1, stop, |drawn| {
            for (to, from) in rows.chunks_mut(stride).zip(drawn.chunks_exact(row * 4)) {
                on_page(from, &mut to[..row * 3]);
                covered = covered && from.chunks_exact(4).fold(255, |all, p| all & p[3]) == 255;
            }
        })?;
        if stop.load(Ordering::Relaxed) != 0 {
            return Err(Error::cancelled());
        }
        match covered {
            true => self.covered(y0, y1),
            false => self.seen_through.store(true, Ordering::Relaxed),
        }
        Ok(())
    }

    fn workers(&self, cap: usize) -> usize {
        self.drawing.workers(cap)
    }

    fn holds(&self) -> u64 {
        self.drawing.holds()
    }
}

impl Drawing {
    /// Threads for all of it: none is started for an icon.
    fn workers(&self, cap: usize) -> usize {
        /// Microseconds of drawing that are worth a thread.
        const WORTH: u64 = 1500;
        usize::try_from(self.work() / WORTH).unwrap_or(cap).clamp(1, cap.max(1))
    }
}

/// Premultiplied pixels laid on PAGE, which is white: what isn't covered lets
/// `255 - a` of it through.
pub(crate) fn on_page(rgba: &[u8], rgb: &mut [u8]) {
    const { assert!(PAGE[0] == 255 && PAGE[1] == 255 && PAGE[2] == 255) };
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("ssse3") {
        // SAFETY: the processor has it.
        return unsafe { on_page_ssse3(rgba, rgb) };
    }
    on_page_plain(rgba, rgb);
}

fn on_page_plain(rgba: &[u8], rgb: &mut [u8]) {
    for (from, to) in rgba.chunks_exact(4).zip(rgb.chunks_exact_mut(3)) {
        let page = 255 - from[3];
        for (to, from) in to.iter_mut().zip(from) {
            *to = from.saturating_add(page);
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "ssse3")]
unsafe fn on_page_ssse3(rgba: &[u8], rgb: &mut [u8]) {
    use std::arch::x86_64::*;
    let alpha = _mm_setr_epi8(3, 3, 3, 3, 7, 7, 7, 7, 11, 11, 11, 11, 15, 15, 15, 15);
    let packed = _mm_setr_epi8(0, 1, 2, 4, 5, 6, 8, 9, 10, 12, 13, 14, -1, -1, -1, -1);
    let whole = _mm_set1_epi8(-1);
    // (16 bytes are written for every 12: not for the last pixels.)
    let blocks = (rgba.len() / 16).min(rgb.len().saturating_sub(4) / 12);
    for i in 0..blocks {
        // SAFETY: block `i` lies inside both (counted above).
        unsafe {
            let p = _mm_loadu_si128(rgba.as_ptr().add(i * 16).cast());
            let page = _mm_xor_si128(_mm_shuffle_epi8(p, alpha), whole);
            let on = _mm_shuffle_epi8(_mm_adds_epu8(p, page), packed);
            _mm_storeu_si128(rgb.as_mut_ptr().add(i * 12).cast(), on);
        }
    }
    on_page_plain(&rgba[blocks * 16..], &mut rgb[blocks * 12..]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_page_shows_through() {
        let rgba: Vec<u8> = (0..4 * 1003u32).map(|i| (i.wrapping_mul(2654435761) >> 24) as u8).collect();
        let rgba: Vec<u8> = rgba.chunks(4).flat_map(|p| [p[0].min(p[3]), p[1].min(p[3]), p[2].min(p[3]), p[3]]).collect();
        for pixels in [0, 1, 4, 5, 6, 1003] {
            let mut fast = vec![7u8; pixels * 3];
            let mut plain = vec![9u8; pixels * 3];
            on_page(&rgba[..pixels * 4], &mut fast);
            on_page_plain(&rgba[..pixels * 4], &mut plain);
            assert_eq!(fast, plain);
        }
        let mut half = [0u8; 3];
        on_page(&[128, 0, 64, 128], &mut half);
        assert_eq!(half, [255, 127, 191]);
    }

    #[test]
    fn its_own_size() {
        let size = |own| {
            let view = own_view(own);
            (view.width, view.height)
        };
        assert_eq!(size((24.0, 24.0)), (24, 24));
        assert_eq!(size((793.7, 1122.5)), (794, 1123));
        assert_eq!(size((9000.0, 4500.0)), (9000, 4500));
        assert_eq!(size((1.0e9, 1.0)), (8192, 1));
        assert_eq!(size((0.001, 0.002)), (1, 1));
        assert_eq!(size((32_767.0, 1.0)), (32_767, 1));
        assert!(sized(32_768, 5).is_err() && sized(0, 5).is_err() && sized(32_767, 1).is_ok());
    }

    #[test]
    fn colours_are_divided_again() {
        for a in 1..=255u32 {
            for c in 0..=255u32 {
                let there = ((c * a * 2 + 255) / 510) as u8;
                let [back, ..] = divided([there, 0, 0, a as u8]);
                assert!((back as i32 - c as i32).abs() as u32 <= 128 / a + 1, "{c} at {a}: {back}");
            }
        }
    }
}
