//! Pictures that have a size but no pixels of their own: drawings (SVG, item
//! F19), and the pages of a PDF (F18). They are drawn, at any size.
//!
//! The viewer shows one as large as its window (`Store::open_shown`): the frame
//! that the store loads is all of it, `Sizeless::scale` times its own size.
//! `Header::width` and `height` stay its own, and so does all that is counted in
//! pixels: the numbers under the mouse, the crop box, the size it is saved at.
//! Zoomed into, the part that is looked at is drawn again (`Draws::draw`). Saved,
//! it is opened again to be drawn at the size asked for (`to_save`), since the
//! frame's pixels aren't the picture's.
//!
//! A kind gives (its planner, when `asked` is `Some`): the header with the
//! picture's own size and `Header::sizeless`, a plan whose rows are the frame's
//! (`Sizeless::frame`), and `Draws`. And, however it is opened, it says so
//! (`Header::drawn`) and it draws at `How::size`, a part of it
//! when `How::part` names one, for what is saved.

use std::sync::atomic::AtomicI32;
use std::sync::Arc;

use crate::budget::Budget;
use crate::error::Error;
use crate::export::geometry::is_level;
use crate::how::{self, How};
use crate::store::Header;

/// The room a picture has on the screen, in pixels: across and down. Asked once
/// the size of the picture is known, on the thread that opens it; it may wait
/// for a window that is being made.
pub type Room = Arc<dyn Fn() -> (f64, f64) + Send + Sync>;

/// The most pixels a side that are drawn (what a JPEG XL, a PNG and the
/// anti-aliasing of a drawing all can hold).
pub const MAX_SIDE: u32 = 32_767;

/// How a picture without pixels is held, and what draws it.
#[derive(Clone)]
pub struct Sizeless {
    /// The frame is all of the picture, this many times its own size.
    pub scale: f64,
    pub by: Arc<dyn Draws>,
}

/// What a kind has to give for any part of a picture to be drawn at any size.
pub trait Draws: Send + Sync {
    /// Columns `x0..x1` and rows `y0..y1` of the picture drawn `scale` times its
    /// own size (`size_at`), as packed RGB on PAGE. Any thread may ask, one at a
    /// time. `budget`: the memory and the threads there are for it. `stop` is
    /// looked at often; what takes longer is refused in words, like what takes
    /// more memory.
    fn draw(&self, scale: f64, part: [u32; 4], budget: Budget, stop: &AtomicI32) -> Result<Vec<u8>, Error>;

    /// The bytes that are held for that all the while.
    fn holds(&self) -> u64;
}

impl Sizeless {
    /// The size of the frame of a picture `own` pixels big.
    pub fn frame(&self, own: (u32, u32)) -> (u32, u32) {
        size_at(own, self.scale)
    }

    /// Whether what is drawn `scale` times its own size is the frame as it is.
    pub fn is(&self, scale: f64) -> bool {
        same(self.scale, scale)
    }
}

impl std::fmt::Debug for Sizeless {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Sizeless({})", self.scale)
    }
}

impl PartialEq for Sizeless {
    fn eq(&self, other: &Sizeless) -> bool {
        self.scale == other.scale
    }
}

/// Whether two scales draw the same pixels.
pub fn same(a: f64, b: f64) -> bool {
    (a - b).abs() <= a.abs() * 1e-9
}

/// The size in pixels of a picture `own` big drawn `scale` times as big.
pub fn size_at((w, h): (u32, u32), scale: f64) -> (u32, u32) {
    let side = |n: u32| (n as f64 * scale).round().clamp(1.0, u32::MAX as f64) as u32;
    (side(w), side(h))
}

/// How many times its own size the picture being planned on this thread is to
/// be drawn to fill the room it is shown in (as the viewer's `fit_zoom` counts);
/// None: it isn't opened to be shown. No more than fits into `budget` as a
/// frame.
pub(crate) fn asked((w, h): (u32, u32), room: Option<&Room>, budget: Budget) -> Option<f64> {
    /// Of the memory there is, for the frame.
    const SHARE: f64 = 0.25;
    let (wide, high) = room?();
    let (w, h) = (w as f64, h as f64);
    let most = (budget.ram as f64 * SHARE / (w * h * 3.0)).sqrt().min(MAX_SIDE as f64 / w.max(h));
    Some((wide / w).min(high / h).min(most).max(1e-4))
}

/// The room for the picture being planned on this thread, if it is opened to be
/// shown at a size of the viewer's choice. (Not where a size was asked for.)
pub(crate) fn room() -> Option<Room> {
    how::room().filter(|_| how::asked().size.is_none())
}

/// How a picture without pixels, of which `h` says its own size, is opened to
/// save the part `box_` of it (its middle, width and height), turned by `angle`,
/// at `size`: so that it is drawn at that size, not its pixels made larger. And
/// the box in what is then opened; None: all of it. None for a picture that has
/// pixels of its own, and where those of its own size do.
pub fn to_save(h: &Header, box_: [f64; 4], angle: f64, size: (u32, u32)) -> Option<(How, Option<[f64; 4]>)> {
    /// A turned part is cut out of the whole, drawn as much larger: in as many
    /// pixels as this at the most.
    const MOST: f64 = 100e6;
    let [cx, cy, w, h_] = box_;
    let (all_w, all_h) = (h.width as f64, h.height as f64);
    let fine = w > 0.0 && h_ > 0.0 && size.0 > 0 && size.1 > 0;
    if !h.drawn || !fine {
        return None;
    }
    let (left, top) = (cx - w / 2.0, cy - h_ / 2.0);
    if is_level(angle) && left >= 0.0 && top >= 0.0 && left + w <= all_w && top + h_ <= all_h {
        let part = [left, top, w, h_];
        // (All of it isn't a part: it ends where the drawing does, not where its last pixel does.)
        let part = Some(part).filter(|p| *p != [0.0, 0.0, all_w, all_h]);
        return Some((How { size: Some(size), part, ..h.asked }, None));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn as_large_as_the_room() {
        let budget = Budget { ram: 16 << 30, workers: 1 };
        let room = |w: f64, h: f64| -> Room { Arc::new(move || (w, h)) };
        assert_eq!(asked((24, 24), None, budget), None);
        assert_eq!(asked((24, 24), Some(&room(1900.0, 998.0)), budget), Some(998.0 / 24.0));
        assert_eq!(asked((4000, 1000), Some(&room(1900.0, 998.0)), budget), Some(1900.0 / 4000.0));
        // A window as good as shut.
        assert_eq!(asked((4000, 1000), Some(&room(-20.0, 9.0)), budget), Some(1e-4));
        // Not a frame that there is no memory for.
        let little = asked((100, 100), Some(&room(4000.0, 4000.0)), Budget { ram: 12_000_000, ..budget }).unwrap();
        assert_eq!(size_at((100, 100), little), (1000, 1000));
        assert_eq!(size_at((793, 1), 0.0001), (1, 1));
        assert!(same(998.0 / 24.0, 998.0 / 24.0 * (1.0 + 1e-12)) && !same(1.0, 1.0001));
    }
}
