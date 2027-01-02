//! Pictures read for the rich road: PNG (`png::rich`) and TIFF (`tiff::rich`)
//! by item E4, drawings (SVG) by F7, JPEG-LS (`jls::rich`) by F13. The other kinds' own readers give theirs
//! (`Whole::rich`): GIF, WebP, AVIF, JPEG XL and JPEG 2000 (E6), and those that
//! hold their picture ready (`rich::rare`, E5).

use std::path::Path;
use std::sync::atomic::AtomicI32;

use super::change::{by_rows, Row};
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

/// The kinds `read` reads. (Of the others the plan gives it: `Whole::rich`.)
pub(crate) fn reads(kind: Kind) -> bool {
    matches!(kind, Kind::Png | Kind::Apng | Kind::Tiff | Kind::JpegLs | Kind::Svg)
}

/// What `Store::rich` gives.
pub struct Got {
    pub picture: Picture,
    /// Its floats are light, as the kinds of files that hold it have them, not
    /// display values.
    pub light: bool,
    /// What lies under it shows through in light, not in display values: its
    /// colours were light when they were multiplied by the opacity (a render's, in
    /// OpenEXR), and so the plain road shows it.
    pub mixes_light: bool,
}

impl Got {
    /// Of display values.
    pub fn shown(picture: Picture) -> Got {
        Got { picture, light: false, mixes_light: false }
    }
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
        Kind::JpegLs => crate::jls::rich(path, budget, cancel),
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

/// `picture`, which is as its file stores it, turned upright.
pub(crate) fn upright(picture: Picture, turn: u8, threads: usize, cancel: &AtomicI32) -> Result<Picture, Error> {
    if turn <= 1 {
        return Ok(picture);
    }
    let (w, h) = upright_size(turn, picture.width, picture.height);
    let mut to = Picture::blank(w, h, picture.alpha, picture.bits())?;
    // (Where each pixel comes from: the same turn back.)
    let (first, dx, dy) = places([1, 1, 2, 3, 4, 5, 8, 7, 6].get(turn as usize).copied().unwrap_or(1), w, h);
    let c = picture.channels();
    fn row<T: Copy>(from: &[T], to: &mut [T], c: usize, at: isize, dx: isize) {
        for (x, d) in to.chunks_exact_mut(c).enumerate() {
            let at = (at + x as isize * dx) as usize * c;
            d.copy_from_slice(&from[at..at + c]);
        }
    }
    let done = by_rows(&mut to.samples, 0..h, w as usize * c, threads, cancel, &|y, to| {
        let at = first as isize + y as isize * dy;
        match (&picture.samples, to) {
            (Samples::U8(from), Row::U8(to)) => row(from, to, c, at, dx),
            (Samples::U16(from), Row::U16(to)) => row(from, to, c, at, dx),
            (Samples::F32(from), Row::F32(to)) => row(from, to, c, at, dx),
            _ => {}
        }
    });
    if done.is_err() {
        // (Only a cancel ends that.)
        picture.give_back();
    }
    to.once(done)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_turn_goes_where_the_rows_of_a_load_go() {
        for turn in 1..=8u8 {
            let mut p = Picture::blank(301, 200, true, 16).unwrap();
            let Samples::U16(s) = &mut p.samples else { unreachable!() };
            s.iter_mut().enumerate().for_each(|(i, v)| *v = (i * 7919) as u16);
            let got = upright(p.clone(), turn, 3, &AtomicI32::new(0)).unwrap();
            let (Samples::U16(from), Samples::U16(to)) = (&p.samples, &got.samples) else { unreachable!() };
            assert_eq!((got.width, got.height), upright_size(turn, 301, 200));
            for (y, x) in (0..200).flat_map(|y| (0..301).map(move |x| (y, x))) {
                let (uy, ux) = upright_at(turn, y, x, 301, 200);
                let (a, b) = ((y * 301 + x) as usize * 4, (uy * got.width + ux) as usize * 4);
                assert_eq!(from[a..a + 4], to[b..b + 4], "turn {turn}, {x} {y}");
            }
        }
    }
}
