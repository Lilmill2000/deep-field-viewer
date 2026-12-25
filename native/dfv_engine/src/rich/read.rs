//! Pictures read for the rich road: PNG (`png::rich`) and TIFF (`tiff::rich`)
//! by item E4, WebP, AVIF, JPEG XL and JPEG 2000 by E6; and drawings (SVG).

use std::path::Path;
use std::sync::atomic::AtomicI32;

use super::{Picture, Samples};
use crate::budget::Budget;
use crate::error::{Error, ErrorKind};
use crate::how::How;
use crate::mapped::Reading;
use crate::messages;
use crate::sink::{upright_at, upright_size};
use crate::sniff::Kind;
use crate::RAM_SHARE;

/// What `read` gives of a picture, as its header says: a save chooses its road
/// by that (`Header::more`), so that no file is looked at in vain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct More {
    pub alpha: bool,
    /// Of each sample: 8, 16 or 32 (float).
    pub bits: u8,
    /// The plain road brightens it, to be seen at all. Then `read` gives it to
    /// a target of floats only.
    pub brightened: bool,
    /// Floats of a TIFF that go beyond 1.0 or below 0, or are hardly there, so the
    /// plain road scales them: measured numbers, not the values of a screen. None:
    /// that isn't known before all of them are read.
    pub measured: Option<bool>,
}

/// The kinds `read` reads. (Of the others some hold their picture ready:
/// `rich::rare`.)
pub(crate) fn reads(kind: Kind) -> bool {
    matches!(kind, Kind::Png | Kind::Apng | Kind::Tiff | Kind::Svg)
}

/// What `Store::rich` gives.
pub(crate) struct Got {
    pub picture: Picture,
    /// Its floats are light, as the kinds of files that hold it have them, not
    /// display values.
    pub light: bool,
    /// What lies under it shows through in light, not in display values: its
    /// colours were light when they were multiplied by the opacity (a render's, in
    /// OpenEXR), and so the plain road shows it.
    pub mixes_light: bool,
}

/// The file's picture with its transparency and all its bits, upright; None
/// when it has no more than the plain road carries (but for a drawing that turns
/// out to be covered: that comes as RGB), or must be brightened to be seen at all
/// (then it is saved as shown). None too when it is damaged or
/// no reader here takes it: the plain road shows what there is, and has the
/// words.
///
/// `floats`: the target takes them. Then a picture of floats comes with the
/// very numbers of the file, however dark or bright they are.
pub fn read(path: &Path, kind: Kind, how: How, floats: bool, budget: Budget, cancel: &AtomicI32) -> Result<Option<Picture>, Error> {
    let read = Reading::default().run(|| match kind {
        Kind::Png | Kind::Apng => crate::png::rich::read(path, kind, budget, cancel),
        Kind::Tiff => crate::tiff::rich::read(path, how.page, floats, budget, cancel),
        Kind::Svg => crate::svg::picture(path, how, budget, cancel).map(|p| Some(covered(p))),
        _ => Ok(None),
    });
    match read {
        Err(e) if e.kind == ErrorKind::Damaged => Ok(None),
        read => read,
    }
}

/// A drawing (8 bits), without its opacity if all of it is covered. (That is known
/// only when it is drawn: the plain road would draw it a second time.)
fn covered(mut p: Picture) -> Picture {
    if let (true, Samples::U8(samples)) = (p.alpha, &mut p.samples) {
        if samples.chunks_exact(4).all(|p| p[3] == 255) {
            let pixels = samples.len() / 4;
            (1..pixels).for_each(|i| samples.copy_within(i * 4..i * 4 + 3, i * 3));
            samples.truncate(pixels * 3);
            p.alpha = false;
        }
    }
    p
}

/// `Picture::blank` for a picture of `w` x `h` stored turned (`turn`), unless
/// it and the `work` bytes to read it with are more than an open's share of
/// the free memory.
pub(crate) fn blank(kind: Kind, turn: u8, (w, h): (u32, u32), alpha: bool, bits: u8, work: u64, budget: Budget) -> Result<Picture, Error> {
    room(kind.display_name().unwrap_or("picture"), upright_size(turn, w, h), alpha, bits, work, budget)
}

/// `blank` for an upright picture, called `kind`.
pub(super) fn room(kind: &str, (w, h): (u32, u32), alpha: bool, bits: u8, work: u64, budget: Budget) -> Result<Picture, Error> {
    let need = w as f64 * h as f64 * ((3 + alpha as u32) * bits as u32 / 8) as f64 + work as f64;
    let share = budget.ram as f64 * RAM_SHARE;
    if need > share {
        return Err(Error::too_big(messages::check_need(kind, w.into(), h.into(), need, share)));
    }
    Picture::blank(w, h, alpha, bits)
}

/// Where the pixels of a `w` x `h` picture stored turned go in the upright
/// one, counted in its pixels: the first of them, the way from one to the
/// next in its row, and from a row to the next.
pub(crate) fn places(turn: u8, w: u32, h: u32) -> (usize, isize, isize) {
    let across = upright_size(turn, w, h).0 as isize;
    let at = |y, x| {
        let (y, x) = upright_at(turn, y, x, w, h);
        y as isize * across + x as isize
    };
    let first = at(0, 0);
    (first as usize, if w > 1 { at(0, 1) - first } else { 1 }, if h > 1 { at(1, 0) - first } else { across })
}
