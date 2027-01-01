//! The PPM family, uncompressed: PPM and PGM (P6 and P5), PAM (P7) and PFM.
//! 8 and 16 bit, PAM also with transparency, PFM in 32-bit float.
//!
//! A PFM holds light, not display values, as its readers take it (ours:
//! `rare::pfm`): 8 and 16-bit pixels are written through sRGB's curve, 1.0 for
//! white, and an 8-bit picture reads back exactly. Float pixels are taken for
//! light already and written bit for bit.
//!
//! Here too: what the other uncompressed writers share. Bands of rows are
//! made on dfv_core's pool and written in order, each in one piece.

use std::ops::Range;
use std::sync::Mutex;

use dfv_core::api::CoreError;

use super::{io_refusal, Out, Page, Pixels};
use crate::error::Error;
use crate::export::jpeg::{in_order_when, Stop};
use crate::export::{cancelled, tiff, Refusal};
use crate::messages::NO_MEMORY_SAVE;
use crate::rich::Samples;
use crate::text::thousands;

/// All four are written.
pub const READY: bool = true;

/// How many bytes at least are made, and written, at a time: as many as
/// `extra::save` gathers, so that they go to the file without being copied.
const BAND: usize = 1 << 20;

pub fn ppm(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let p = Picture::of(page, false)?;
    let most = if matches!(p.samples, Values::U16(_)) { 65535 } else { 255 };
    start(out, format!("P6\n{} {}\n{most}\n", p.w, p.h).as_bytes())?;
    as_they_are(page, out, &p)
}

/// Grey: the picture's brightness (`luma`).
pub fn pgm(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let p = Picture::of(page, false)?;
    let (w, h) = (p.w, p.h);
    match p.samples {
        Values::U8(v) => {
            start(out, format!("P5\n{w} {h}\n255\n").as_bytes())?;
            write_rows(page, out, h, w, false, &|y, dst| {
                each(p.row(v, y).as_chunks::<3>().0, dst, |s| [luma(s.map(u32::from)) as u8])
            })
        }
        Values::U16(v) => {
            start(out, format!("P5\n{w} {h}\n65535\n").as_bytes())?;
            write_rows(page, out, h, w * 2, false, &|y, dst| {
                each(p.row(v, y).as_chunks::<3>().0, dst, |s| (luma(s.map(u32::from)) as u16).to_be_bytes())
            })
        }
        Values::F32(_) => Err(refused("PGM takes whole numbers only")),
    }
}

pub fn pam(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let p = Picture::of(page, true)?;
    let most = if matches!(p.samples, Values::U16(_)) { 65535 } else { 255 };
    let kind = if p.channels == 4 { "RGB_ALPHA" } else { "RGB" };
    let head = format!(
        "P7\nWIDTH {}\nHEIGHT {}\nDEPTH {}\nMAXVAL {most}\nTUPLTYPE {kind}\nENDHDR\n",
        p.w, p.h, p.channels
    );
    start(out, head.as_bytes())?;
    as_they_are(page, out, &p)
}

/// Float samples of light, 1.0 for white, little-endian, the bottom row first.
pub fn pfm(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let p = Picture::of(page, false)?;
    start(out, format!("PF\n{} {}\n-1.0\n", p.w, p.h).as_bytes())?;
    let row = p.w * 12;
    // A sample's four bytes, for each value it can have.
    let table = |most: u32| -> Vec<[u8; 4]> { (0..most + 1).map(|v| light(v as f64 / most as f64).to_le_bytes()).collect() };
    match p.samples {
        Values::U8(v) => {
            let t: &[[u8; 4]; 256] = &table(255).try_into().expect("256 values");
            write_rows(page, out, p.h, row, true, &|y, dst| each(p.row(v, y), dst, |s| t[s as usize]))
        }
        Values::U16(v) => {
            let t = table(65535);
            write_rows(page, out, p.h, row, true, &|y, dst| each(p.row(v, y), dst, |s| t[s as usize]))
        }
        Values::F32(v) => write_rows(page, out, p.h, row, true, &|y, dst| each(p.row(v, y), dst, f32::to_le_bytes)),
    }
}

/// Light, 0 to 1, for a display value, 0 to 1: sRGB's curve undone.
pub(super) fn light(v: f64) -> f32 {
    (if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }) as f32
}

/// Rec. 601's brightness of red, green and blue, as Pillow's "L" has it: a
/// grey pixel keeps its value. (At 16 bits the sum just fits.)
pub(super) fn luma([r, g, b]: [u32; 3]) -> u32 {
    (r * 19595 + g * 38470 + b * 7471 + 0x8000) >> 16
}

/// Every sample (or pixel) through `f` into its `N` bytes. (Not put into the
/// closures that call it, of which the program holds two copies.)
#[inline(never)]
pub(super) fn each<T: Copy, const N: usize>(src: &[T], dst: &mut [u8], f: impl Fn(T) -> [u8; N]) {
    for (d, &s) in dst.as_chunks_mut::<N>().0.iter_mut().zip(src) {
        *d = f(s);
    }
}

/// Every pixel of `step` samples through `f` into its `N` bytes: one channel of a row.
pub(super) fn channel<T, const N: usize>(src: &[T], step: usize, dst: &mut [u8], f: impl Fn(&[T]) -> [u8; N]) {
    for (d, s) in dst.as_chunks_mut::<N>().0.iter_mut().zip(src.chunks_exact(step)) {
        *d = f(s);
    }
}

/// The samples as they are, 16-bit ones big-endian, the top row first.
fn as_they_are(page: &Page, out: &mut dyn Out, p: &Picture) -> Result<(), Refusal> {
    let row = p.w * p.channels;
    match p.samples {
        // Nothing between the rows: they are written from where they lie.
        Values::U8(v) if p.stride == row => {
            let cut = Cut::new(p.h, row);
            for band in (0..cut.bands()).map(|k| cut.band(k)) {
                if cancelled(page.cancel) {
                    return Err(Refusal::Cancelled);
                }
                out.write_all(&v[band.start as usize * row..band.end as usize * row]).map_err(io_refusal)?;
                (page.rows_done)(band.end);
            }
            Ok(())
        }
        Values::U8(v) => write_rows(page, out, p.h, row, false, &|y, dst| dst.copy_from_slice(p.row(v, y))),
        Values::U16(v) => write_rows(page, out, p.h, row * 2, false, &|y, dst| each(p.row(v, y), dst, u16::to_be_bytes)),
        Values::F32(_) => Err(refused("PPM and PAM take whole numbers only")),
    }
}

// -- shared with the other uncompressed writers -----------------------------------

/// The samples of a picture on either road.
#[derive(Clone, Copy)]
pub(super) enum Values<'a> {
    U8(&'a [u8]),
    U16(&'a [u16]),
    F32(&'a [f32]),
}

/// The pixels on either road, as rows of samples.
#[derive(Clone, Copy)]
pub(super) struct Picture<'a> {
    pub samples: Values<'a>,
    /// Samples from one row to the next.
    pub stride: usize,
    pub w: usize,
    pub h: u32,
    /// Samples a pixel: 3, or 4 with opacity.
    pub channels: usize,
}

impl<'a> Picture<'a> {
    /// The page's pixels; `alpha`: whether the format has transparency. (For
    /// one that hasn't, E5 puts the picture on white before.)
    pub fn of(page: &Page<'a>, alpha: bool) -> Result<Picture<'a>, Refusal> {
        let p = match page.pixels {
            Pixels::Plain(v) => {
                Picture { samples: Values::U8(v.data), stride: v.stride, w: v.w as usize, h: v.h, channels: 3 }
            }
            Pixels::Rich(p) => {
                let samples = match &p.samples {
                    Samples::U8(v) => Values::U8(v),
                    Samples::U16(v) => Values::U16(v),
                    Samples::F32(v) => Values::F32(v),
                };
                let (w, channels) = (p.width as usize, p.channels());
                Picture { samples, stride: w * channels, w, h: p.height, channels }
            }
        };
        if p.w == 0 || p.h == 0 {
            return Err(refused("the picture has no pixels"));
        }
        if p.channels == 4 && !alpha {
            return Err(refused("this format has no transparency"));
        }
        Ok(p)
    }

    /// The samples of a format that takes 8 bits only.
    pub fn bytes(&self) -> Result<&'a [u8], Refusal> {
        match self.samples {
            Values::U8(v) => Ok(v),
            _ => Err(refused("this format takes 8 bits a channel only")),
        }
    }

    /// Row `y` of `samples`, which are this picture's.
    pub fn row<T>(&self, samples: &'a [T], y: u32) -> &'a [T] {
        let at = y as usize * self.stride;
        &samples[at..at + self.w * self.channels]
    }
}

/// The answer to pixels that a format doesn't take, which `Row::keeps` and
/// `check_size` leave no way to.
fn refused(why: &str) -> Refusal {
    Refusal::Words(Error::internal(why))
}

/// The file's first bytes.
pub(super) fn start(out: &mut dyn Out, head: &[u8]) -> Result<(), Refusal> {
    out.write_all(head).map_err(io_refusal)
}

/// The refusal of a picture that is over a format's limit.
#[cold]
pub(super) fn too_big(p: &Picture, limit: &str) -> Refusal {
    let (w, h) = (thousands(p.w as i128), thousands(p.h as i128));
    Refusal::Words(Error::value(format!(
        "{limit} (this is {w} x {h}). Use TIFF or PNG, or a smaller size."
    )))
}

/// `h` rows cut in bands of about `BAND` bytes, smaller for a smaller picture
/// (every band written is a step of the bar).
#[derive(Clone, Copy)]
pub(super) struct Cut {
    h: u32,
    rows: u32,
}

impl Cut {
    /// `row`: a row's bytes.
    pub fn new(h: u32, row: usize) -> Cut {
        let band = (h as usize).saturating_mul(row) / 64;
        Cut { h, rows: band.clamp(BAND / 8, BAND).div_ceil(row).min(h as usize) as u32 }
    }

    pub fn bands(self) -> usize {
        self.h.div_ceil(self.rows) as usize
    }

    /// The rows of a band, at most.
    pub fn rows(self) -> usize {
        self.rows as usize
    }

    pub fn band(self, k: usize) -> Range<u32> {
        let start = k as u32 * self.rows;
        start..start.saturating_add(self.rows).min(self.h)
    }
}

/// Make `n` pieces on the pool, `ahead` of them held at a time, and `take`
/// them in order. `make` fills the buffer it is given (which holds an earlier
/// piece) with piece `k`; the number it gives goes to `take` with the piece.
/// (The closures come as references so that all writers share one copy of the
/// code: `in_order_when` is long.)
pub(super) fn in_order(
    page: &Page,
    n: usize,
    ahead: usize,
    make: &(dyn Fn(usize, &mut Vec<u8>) -> Result<u32, CoreError> + Sync),
    take: &mut dyn FnMut(&[u8], u32) -> Result<(), Stop>,
) -> Result<(), Refusal> {
    let spare: Mutex<Vec<Vec<u8>>> = Mutex::new(Vec::new());
    let spare = || spare.lock().unwrap_or_else(|p| p.into_inner());
    in_order_when(
        n,
        ahead,
        page.threads.max(1),
        page.cancel,
        &|_| true,
        &|| Ok(()),
        |k| {
            let mut buf = spare().pop().unwrap_or_default();
            let number = make(k, &mut buf)?;
            Ok((buf, number))
        },
        |_, (buf, number)| {
            take(&buf, number)?;
            spare().push(buf);
            Ok(())
        },
    )
    .map_err(|stop| tiff::refusal(stop, page.cancel))
}

/// Room for `n` bytes in `buf` all told, asked for: a band is too large for what is
/// held back (P6-W5).
pub(super) fn room(buf: &mut Vec<u8>, n: usize) -> Result<(), CoreError> {
    let no_memory = |_| CoreError { code: dfv_core::ERR_MEMORY, message: NO_MEMORY_SAVE.into() };
    buf.try_reserve(n.saturating_sub(buf.len())).map_err(no_memory)
}

/// Write `n` pieces of at most `most` bytes in order, made on the pool. `make`
/// fills its buffer with piece `k`, and says how many of the picture's rows are
/// done with it.
pub(super) fn write_pieces(
    page: &Page,
    out: &mut dyn Out,
    n: usize,
    most: usize,
    make: &(dyn Fn(usize, &mut Vec<u8>) -> u32 + Sync),
) -> Result<(), Refusal> {
    let made = |k: usize, buf: &mut Vec<u8>| {
        room(buf, most)?;
        Ok(make(k, buf))
    };
    in_order(page, n, 2 * page.threads.max(1), &made, &mut |buf, rows| {
        out.write_all(buf).map_err(Stop::Io)?;
        (page.rows_done)(rows);
        Ok(())
    })
}

/// Write `h` rows of `row` bytes, each filled whole by `make` from the
/// picture's row of that number: the top one first, or the bottom one.
pub(super) fn write_rows(
    page: &Page,
    out: &mut dyn Out,
    h: u32,
    row: usize,
    upward: bool,
    make: &(dyn Fn(u32, &mut [u8]) + Sync),
) -> Result<(), Refusal> {
    let cut = Cut::new(h, row);
    write_pieces(page, out, cut.bands(), cut.rows() * row, &|k, buf| {
        let band = cut.band(k);
        let done = band.end;
        buf.resize(band.len() * row, 0);
        for (y, dst) in band.zip(buf.chunks_exact_mut(row)) {
            make(if upward { h - 1 - y } else { y }, dst);
        }
        done
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rare::tone::srgb_curve;

    #[test]
    fn light_and_back() {
        for v in 0..=255u8 {
            let shown = srgb_curve(light(v as f64 / 255.0) as f64) * 255.0;
            assert!((shown - v as f64).abs() < 1e-4, "{v}: {shown}");
        }
        for v in [0u32, 1, 128, 255, 65535] {
            assert_eq!(luma([v; 3]), v);
        }
    }

    #[test]
    fn bands_cover_the_rows() {
        for (h, row) in [(1, 1), (7, 3), (3464, 15606), (5, BAND * 3), (u32::MAX, 3), (u32::MAX, BAND)] {
            let cut = Cut::new(h, row);
            assert_eq!((cut.band(0).start, cut.band(cut.bands() - 1).end), (0, h));
            assert!(cut.bands() == 1 || cut.band(0).end == cut.band(1).start);
        }
    }
}
