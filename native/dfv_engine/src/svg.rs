//! SVG and SVGZ (PHASE6_DESIGN 5.3, F7): `read.rs` makes a tree of the file
//! (usvg), `draw.rs` draws any rows of it at any size, `fonts.rs` finds the
//! fonts for its text and `images.rs` reads the pictures inside it.
//!
//! A drawing has no pixels of its own. It is drawn at the size asked for
//! (`how::asked().size`), else at the size the file names, a CSS px (1/96 inch)
//! a pixel. Shown in the viewer (`How::shown`), which never makes a picture
//! larger than its pixels to fit the window, a small one is drawn larger:
//! `size_to_show`.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};

use crate::budget::Budget;
use crate::error::Error;
use crate::export::geometry::is_level;
use crate::how::{self, How};
use crate::messages;
use crate::planner::Planned;
use crate::rich::{More, Picture, Samples};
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

/// The most pixels a side that are drawn (what a JPEG XL, a PNG and the
/// anti-aliasing all can hold).
const MAX_SIDE: u32 = 32_767;
/// The long side of a drawing whose own size is more than that: such a file
/// has its size in the wrong unit, or is a sign to be printed.
const TOO_LARGE_SIDE: u32 = 8192;

/// The picture at the size asked for. `Ok(None)`: not an SVG.
pub(crate) fn plan(path: &Path, kind: Kind, budget: Budget) -> Result<Option<Planned>, Error> {
    if kind != Kind::Svg {
        return Ok(None);
    }
    let mut header = Header::new(path, kind);
    let asked = how::asked();
    let (drawing, times) = read::tree(&header.file, budget, |tree| {
        let own = (tree.size().width(), tree.size().height());
        let (view, times) = view_of(own, asked)?;
        // (The frame, and what a band takes beside it.)
        let memory = budget.ram.saturating_sub(view.width as u64 * view.height as u64 * 3);
        Ok((Drawing::new(Arc::new(tree), view, memory)?, times))
    })?;
    let view = drawing.view();
    (header.width, header.height) = (view.width, view.height);
    header.how = match times {
        1 => "SVG via resvg".to_string(),
        _ => format!("SVG via resvg, drawn {times} times its size"),
    };
    let scratch = drawing.scratch(header.band_h);
    // (What a drawing leaves clear can be seen through, and nearly all do. One that
    // doesn't says so once it is drawn: `Bands::opaque`.)
    header.alpha = true;
    header.more = Some(More { alpha: true, bits: 8, brightened: false, measured: None });
    let bands = Bands { drawing, seen_through: AtomicBool::new(false), left: Mutex::new(vec![true; view.height as usize]), opaque: header.opaque.clone() };
    Ok(Some((header, Plan::Bands { fill: Box::new(bands), scratch })))
}

/// The drawing in the file at `path`, opened as `how` says, with what is clear
/// in it left clear, for the formats that keep that (`rich/`, items E5 and E6):
/// RGBA, the colours not multiplied.
pub fn picture(path: &Path, how: How, budget: Budget, stop: &AtomicI32) -> Result<Picture, Error> {
    let drawing = read::tree(path, budget, |tree| {
        let own = (tree.size().width(), tree.size().height());
        let (view, _) = view_of(own, how)?;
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

/// Any part of the drawing in the file at `path`, at any size, for what is on
/// the screen of a drawing zoomed into (item F19): read once, then as many
/// `Drawing`s of it as are looked at.
#[allow(dead_code)] // (F19 is the first to call it.)
pub(crate) fn tree(path: &Path, budget: Budget) -> Result<Arc<usvg::Tree>, Error> {
    read::tree(path, budget, |tree| Ok(Arc::new(tree)))
}

/// A size asked for, if it is one that is drawn.
fn sized(w: u32, h: u32) -> Result<(u32, u32), Error> {
    if w == 0 || h == 0 {
        return Err(Error::value(messages::NOTHING_TO_SAVE));
    }
    if w > MAX_SIDE || h > MAX_SIDE {
        return Err(Error::too_big(messages::svg_too_large(w.into(), h.into(), MAX_SIDE.into())).final_());
    }
    Ok((w, h))
}

/// What of a drawing `own` pixels big `how` asks for, and how many times as big
/// as it is.
fn view_of(own: (f32, f32), how: How) -> Result<(View, u32), Error> {
    Ok(match (how.size, how.part) {
        (Some((w, h)), Some(part)) => (part_at(own, part, sized(w, h)?), 1),
        (Some((w, h)), None) => (whole_at(own, sized(w, h)?), 1),
        (None, _) => own_view(own, how.shown),
    })
}

/// All of a drawing `own` pixels big, at `size`.
fn whole_at(own: (f32, f32), (width, height): (u32, u32)) -> View {
    View { sx: width as f32 / own.0, sy: height as f32 / own.1, x: 0.0, y: 0.0, width, height }
}

/// A part of a drawing `own` pixels big, at `size`.
fn part_at(own: (f32, f32), [left, top, wide, high]: [f64; 4], (width, height): (u32, u32)) -> View {
    let whole = own_view(own, false).0;
    let (x, y) = (width as f64 / wide, height as f64 / high);
    let of = |scale: f32, times: f64| (scale as f64 * times) as f32;
    View { sx: of(whole.sx, x), sy: of(whole.sy, y), x: (left * x) as f32, y: (top * y) as f32, width, height }
}

/// How a drawing, opened at its own size as `h` says, is opened to save the
/// part `box_` of it (its middle, width and height), turned by `angle`, at
/// `size`: so that it is drawn at that size, not its pixels made larger. And
/// the box in what is then opened; None: all of it. None for a picture that has
/// pixels of its own.
pub fn to_save(h: &Header, box_: [f64; 4], angle: f64, size: (u32, u32)) -> Option<(How, Option<[f64; 4]>)> {
    /// A turned part is cut out of the whole, drawn as much larger: in as many
    /// pixels as this at the most.
    const MOST: f64 = 100e6;
    let [cx, cy, w, h_] = box_;
    let (all_w, all_h) = (h.width as f64, h.height as f64);
    let fine = w > 0.0 && h_ > 0.0 && size.0 > 0 && size.1 > 0;
    if h.kind != Kind::Svg || !fine {
        return None;
    }
    let (left, top) = (cx - w / 2.0, cy - h_ / 2.0);
    if is_level(angle) && left >= 0.0 && top >= 0.0 && left + w <= all_w && top + h_ <= all_h {
        return Some((How { size: Some(size), part: Some([left, top, w, h_]), ..h.asked }, None));
    }
    let times = (size.0 as f64 / w).max(size.1 as f64 / h_);
    let times = times.min((MOST / (all_w * all_h)).sqrt()).min(MAX_SIDE as f64 / all_w.max(all_h));
    if times <= 1.0 {
        return None;
    }
    let (new_w, new_h) = ((all_w * times).round(), (all_h * times).round());
    let (x, y) = (new_w / all_w, new_h / all_h);
    let how = How { size: Some((new_w as u32, new_h as u32)), ..h.asked };
    Some((how, Some([cx * x, cy * y, w * x, h_ * y])))
}

/// All of a drawing at its own size, or at the one to show it at; and how many
/// times as big that is.
fn own_view(own: (f32, f32), shown: bool) -> (View, u32) {
    // (resvg's rounding: a part of a pixel is one more.)
    let size = [own.0, own.1].map(|side| (side.ceil().max(1.0) as u32).max(1));
    let long = size[0].max(size[1]);
    let most = if shown { TOO_LARGE_SIDE } else { MAX_SIDE };
    if long > most {
        let less = |side: f32| ((side as f64 * TOO_LARGE_SIDE as f64 / own.0.max(own.1) as f64).round() as u32).clamp(1, TOO_LARGE_SIDE);
        return (whole_at(own, (less(own.0), less(own.1))), 1);
    }
    let times = if shown { times_to_show(size) } else { 1 };
    let of = times as f32;
    (View { sx: of, sy: of, x: 0.0, y: 0.0, width: size[0] * times, height: size[1] * times }, times)
}

/// How many times its size a drawing is drawn to be shown: a whole number, so
/// that its lines lie on pixels as they were meant to. An icon of 16 to 1024
/// pixels fills most of a screen so. A page (A4 is 794 x 1123) or a slide is
/// drawn twice its size, for a screen of 4K or a closer look, if that has no
/// more pixels than such a screen; what is bigger is shown as it is.
fn times_to_show([width, height]: [u32; 2]) -> u32 {
    const ENOUGH: u32 = 2048;
    const SCREEN: u64 = 3840 * 2160;
    let long = width.max(height).max(1);
    let twice = long * 2 <= TOO_LARGE_SIDE && width as u64 * height as u64 * 4 <= SCREEN;
    (ENOUGH / long).max(if twice { 2 } else { 1 })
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
fn on_page(rgba: &[u8], rgb: &mut [u8]) {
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
    fn the_size_it_is_drawn_at() {
        let size = |own, shown| {
            let (view, times) = own_view(own, shown);
            (view.width, view.height, times)
        };
        assert_eq!(size((24.0, 24.0), false), (24, 24, 1));
        assert_eq!(size((24.0, 24.0), true), (2040, 2040, 85));
        assert_eq!(size((16.0, 15.2), true), (2048, 2048, 128));
        assert_eq!(size((1024.0, 10.0), true), (2048, 20, 2));
        assert_eq!(size((1025.0, 700.0), true), (2050, 1400, 2));
        assert_eq!(size((793.7, 1122.5), true), (1588, 2246, 2));
        assert_eq!(size((793.7, 1122.5), false), (794, 1123, 1));
        assert_eq!(size((1920.0, 1080.0), true), (3840, 2160, 2));
        assert_eq!(size((1920.0, 1081.0), true), (1920, 1081, 1));
        assert_eq!(size((4096.0, 100.0), true), (8192, 200, 2));
        assert_eq!(size((4097.0, 100.0), true), (4097, 100, 1));
        assert_eq!(size((9000.0, 4500.0), false), (9000, 4500, 1));
        assert_eq!(size((9000.0, 4500.0), true), (8192, 4096, 1));
        assert_eq!(size((1.0e9, 1.0), false), (8192, 1, 1));
        assert_eq!(size((0.001, 0.002), true), (2048, 2048, 2048));
        assert_eq!(size((32_767.0, 1.0), false), (32_767, 1, 1));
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
