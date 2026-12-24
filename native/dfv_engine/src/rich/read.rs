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

/// The file's picture with its transparency and all its bits, upright; None
/// when it has no more than the plain road carries, or must be brightened to
/// be seen at all (then it is saved as shown). None too when it is damaged or
/// no reader here takes it: the plain road shows what there is, and has the
/// words.
///
/// `floats`: the target takes them. Then a picture of floats comes with the
/// very numbers of the file, however dark or bright they are.
pub fn read(path: &Path, kind: Kind, how: How, floats: bool, budget: Budget, cancel: &AtomicI32) -> Result<Option<Picture>, Error> {
    let read = Reading::default().run(|| match kind {
        Kind::Png | Kind::Apng => crate::png::rich::read(path, kind, budget, cancel),
        Kind::Tiff => crate::tiff::rich::read(path, how.page, floats, budget, cancel),
        Kind::Svg => crate::svg::picture(path, how, budget, cancel).map(|p| Some(p).filter(shows_the_page)),
        _ => Ok(None),
    });
    match read {
        Err(e) if e.kind == ErrorKind::Damaged => Ok(None),
        read => read,
    }
}

/// Whether anything of 8 bits with opacity isn't covered whole.
fn shows_the_page(p: &Picture) -> bool {
    matches!(&p.samples, Samples::U8(samples) if samples.chunks_exact(4).any(|p| p[3] < 255))
}

/// `Picture::blank` for a picture of `w` x `h` stored turned (`turn`), unless
/// it and the `work` bytes to read it with are more than an open's share of
/// the free memory.
pub(crate) fn blank(kind: Kind, turn: u8, (w, h): (u32, u32), alpha: bool, bits: u8, work: u64, budget: Budget) -> Result<Picture, Error> {
    let need = w as f64 * h as f64 * ((3 + alpha as u32) * bits as u32 / 8) as f64 + work as f64;
    let share = budget.ram as f64 * RAM_SHARE;
    let (w, h) = upright_size(turn, w, h);
    if need > share {
        return Err(Error::too_big(messages::check_need(kind.display_name().unwrap_or("rich"), w.into(), h.into(), need, share)));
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
