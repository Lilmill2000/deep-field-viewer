//! A JPEG read at an eighth, a quarter or half of its size, where no more is
//! needed for what is made of it (`How::enough`, ENGINE_DESIGN 6.2).
//!
//! The scan is read as ever (`huffman.rs`), so that damage is found as ever. But of each
//! block only the means of its pixels go on that stand for one of the smaller picture, and the
//! colours, the turning and the writing have less to do. Colours that are halved in the file
//! need no doubling then; and of a block that becomes one pixel only its first coefficient
//! counts. It is read at the open, on one thread: should
//! anything be wrong with the file, its own reader takes it then, and says so, as if this
//! one weren't there. (libjpeg-turbo can read a JPEG smaller, too. It takes longer, and
//! passes over one in ten of the flaws without a word.)
//!
//! What is left to the other readers: what the two-stage decoder doesn't take, as
//! progressive files, which gain nothing.

use std::path::Path;
use std::sync::{Arc, Mutex};

use zune_core::bytestream::ZCursor;
use zune_core::colorspace::ColorSpace;
use zune_jpeg::dfv::{CoeffLayout, CoeffRows};
use zune_jpeg::dfv_rows::{Rows, Steps};
use zune_jpeg::JpegDecoder;

use crate::budget::{usable_cpus, Budget};
use crate::error::Error;
use crate::fit::Want;
use crate::how::{self, Decodes, How};
use crate::jpeg::huffman::{self, parse_scan};
use crate::jpeg::segments::{FrameInfo, JpegHeader};
use crate::jpeg::whole;
use crate::mapped::Mapped;
use crate::sink::upright_size;
use crate::small::Pixels;
use crate::sniff::Kind;
use crate::store::{whole_fits, Header, Plan};
use crate::room;

/// The picture that is read has at least so many pixels for one of the result's, each
/// way. (At 1.5 the result is within 48 dB of what the whole picture gives, at a
/// little over 1 only within 36.)
pub(crate) const SPARE: f64 = 1.5;

/// What is to be made of a JPEG.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Smaller {
    pub want: Want,
    /// The upright size that `want` counts from, if it isn't the JPEG's own: the
    /// sensor's, for a RAW's own JPEG.
    pub full: Option<(u32, u32)>,
    /// It is read on one thread, whoever reads it.
    one_thread: bool,
}

impl Smaller {
    /// What `how` asks for; None: all of the picture.
    pub fn of(how: &How, full: Option<(u32, u32)>, budget: Budget) -> Option<Smaller> {
        let want = how.enough.filter(|_| how.page == 0)?;
        let one_thread = budget.workers <= 1 || how.cpus == 1 || usable_cpus() == Some(1);
        Some(Smaller { want, full, one_thread })
    }

    /// How many times smaller the result is than a JPEG of the upright size `own`, by the
    /// side that shrinks less.
    pub fn shrinks(&self, own: (u32, u32)) -> f64 {
        let (w, h) = self.want.size(self.full.unwrap_or(own));
        (f64::from(own.0) / f64::from(w)).min(f64::from(own.1) / f64::from(h))
    }

    /// The first of these eighths of its size that is enough of such a picture; None: none is.
    pub fn eighths(&self, own: (u32, u32), sizes: &[u32]) -> Option<u32> {
        let shrinks = self.shrinks(own);
        sizes.iter().copied().find(|&n| shrinks * f64::from(n) / 8.0 >= SPARE)
    }

    /// The eighths that a JPEG is read at.
    fn sizes(&self) -> &'static [u32] {
        // (Half of it takes longer than all of it on two threads.)
        if self.one_thread { &[1, 2, 4] } else { &[1, 2] }
    }
}

/// The picture of `path` at the smallest of these sizes that is enough; None: no such
/// size is, or this reader isn't for it, and all of it is read.
pub(crate) fn plan_scaled(path: &Path, kind: Kind, budget: Budget) -> Result<Option<(Header, Plan)>, Error> {
    let Some(smaller) = Smaller::of(&how::asked(), None, budget).filter(|_| kind == Kind::Jpeg) else { return Ok(None) };
    // (What is wrong with it the other readers say.)
    let Ok((header, data, Ok(jpeg))) = whole::read(path, budget) else { return Ok(None) };
    plan_scaled_from(header, &data, &jpeg, smaller, budget)
}

/// `plan_scaled` on a file already mapped and walked (also a JPEG inside a camera RAW).
pub(crate) fn plan_scaled_from(
    header: Header,
    data: &Arc<Mapped>,
    jpeg: &JpegHeader,
    smaller: Smaller,
    budget: Budget,
) -> Result<Option<(Header, Plan)>, Error> {
    let baseline = |f: &FrameInfo| matches!(f.sof, 0xC0 | 0xC1) && f.precision == 8 && matches!(f.bands, 1 | 3);
    if !jpeg.frame.as_ref().is_some_and(baseline) {
        return Ok(None);
    }
    let Ok((mut header, _)) = whole::prepare(header, data.clone(), jpeg) else { return Ok(None) };
    let own = (header.width, header.height);
    let Some(eighths) = smaller.eighths(own, smaller.sizes()) else { return Ok(None) };

    let stored = header.stored_size();
    let (w, h) = header.read_at(eighths);
    header.how = format!("{}, 1/{} of its size", whole::HOW, 8 / eighths);
    let raw = w as u128 * h as u128 * 3;
    let scratch = if header.turn == 1 { 0 } else { raw };
    if whole_fits(&header, scratch, budget).is_err() {
        return Ok(None); // (it is read by rows, or into a scratch file)
    }
    let Some(reader) = Reader::new(data, stored, eighths as usize) else { return Ok(None) };
    let bytes = how::long(raw * 2 + scratch + reader.holds() as u128);
    let (width, height) = (header.width, header.height);
    how::takes(Decodes { width, height, full: header.full, bytes, scratch: 0, tasks: 1, spreads: false })?;

    let mut pixels = room::filled::<u8>(raw as usize)?;
    if !reader.read(data, &mut pixels, w as usize)?.is_some_and(|end| whole::sound(data, jpeg, &end)) {
        return Ok(None);
    }
    let whole = Pixels { pixels: Mutex::new(Some(pixels)), warning: None };
    Ok(Some((header, Plan::Whole { decode: Box::new(whole), scratch })))
}

impl Header {
    /// It is read at `eighths`/8 of its size: the stored size then.
    pub(crate) fn read_at(&mut self, eighths: u32) -> (u32, u32) {
        let (own, stored) = ((self.width, self.height), self.stored_size());
        let (w, h) = (scaled_side(stored.0, eighths), scaled_side(stored.1, eighths));
        (self.width, self.height) = upright_size(self.turn, w, h);
        self.full = Some(own);
        self.shown = shown(self.turn, (w, h), (f64::from(stored.0 * eighths) / 8.0, f64::from(stored.1 * eighths) / 8.0));
        (w, h)
    }
}

/// A side of `n` pixels read at `eighths`/8 of its size: what is left over is a pixel, too.
fn scaled_side(n: u32, eighths: u32) -> u32 {
    (n * eighths).div_ceil(8)
}

/// A component of the smaller picture.
struct Part {
    steps: Steps,
    /// What its first coefficients are multiplied by.
    step: i32,
    /// Samples that each block is made into: 1, 2, 4 or 8 each way.
    wide: usize,
    high: usize,
    /// Its blocks in an MCU row: `down` rows of `across`.
    across: usize,
    down: usize,
}

/// The decoder: an MCU row's coefficients, then its pixels.
struct Reader {
    layout: CoeffLayout,
    scan: huffman::Scan,
    parts: Vec<Part>,
    /// Rows of the smaller picture in an MCU row.
    rows: usize,
    /// Samples in one of these, those beyond the picture's edge among them.
    stride: usize,
}

impl Reader {
    /// None for a file that the two-stage decoder doesn't take either.
    fn new(data: &[u8], stored: (u32, u32), eighths: usize) -> Option<Reader> {
        let mut dec = JpegDecoder::new_with_options(ZCursor::new(data), whole::options());
        let layout = dec.dfv_coefficient_layout().ok()??;
        if (layout.width, layout.height) != (stored.0 as usize, stored.1 as usize) {
            return None;
        }
        let parts = layout.components.iter().map(|k| {
            // (Of colours that are halved a block stands for twice as many pixels.)
            let whole = layout.h_max % k.h == 0 && layout.v_max % k.v == 0;
            let (wide, high) = (eighths * layout.h_max / k.h, eighths * layout.v_max / k.v);
            (whole && wide <= 8 && high <= 8).then(|| Part { steps: Steps::new(&k.qt), step: k.qt[0], wide, high, across: k.h * layout.mcu_x, down: k.v })
        });
        let parts = parts.collect::<Option<Vec<Part>>>()?;
        let (rows, stride) = (eighths * layout.v_max, eighths * layout.h_max * layout.mcu_x);
        let mut scan = parse_scan(data)?;
        for (c, part) in parts.iter().enumerate() {
            if (part.wide, part.high) == (1, 1) {
                scan.only_firsts(c);
            }
        }
        Some(Reader { scan, parts, rows, stride, layout })
    }

    /// Coefficients in an MCU row.
    fn coefficients(&self) -> usize {
        (0..self.parts.len()).map(|c| self.layout.row_len(c)).sum()
    }

    /// The bytes it holds while it reads.
    fn holds(&self) -> usize {
        self.coefficients() * 2 + self.parts.len() * self.rows * self.stride + self.layout.h_max * self.layout.mcu_x * 80
    }

    /// The picture, `w` pixels wide, into `out`, and how the scan ended; None if anything is
    /// wrong with it.
    fn read(&self, data: &[u8], out: &mut [u8], w: usize) -> Result<Option<huffman::End>, Error> {
        let mut coefficients = room::filled::<i16>(self.coefficients())?;
        let mut samples = room::filled::<u8>(self.parts.len() * self.rows * self.stride)?;
        let (mut walk, mut end) = (huffman::Walk::new(&self.scan), None);
        let side = self.layout.h_max * self.layout.mcu_x * 8;
        let (mut full, mut sums) = (room::filled::<u8>(side * 8)?, room::filled::<u16>(side)?);
        let cpu = Rows::new();
        // (Of the last MCU row all may lie below the picture that is smaller, but it is read.)
        let mut lines = out.chunks_mut(w * 3 * self.rows);
        for row in 0..self.layout.mcu_y {
            if crate::work::stopped() {
                return Err(Error::cancelled().final_());
            }
            let mut held = Held { layout: &self.layout, data: &mut coefficients };
            match huffman::decode_rows(data, &self.scan, &self.layout, &mut walk, row..row + 1, &mut held) {
                Ok(ended) => end = Some(ended),
                Err(_) => return Ok(None),
            }
            let mut left = &coefficients[..];
            for (part, plane) in self.parts.iter().zip(samples.chunks_exact_mut(self.rows * self.stride)) {
                for plane in plane.chunks_exact_mut(part.high * self.stride).take(part.down) {
                    let (blocks, rest) = left.split_at(part.across * 64);
                    left = rest;
                    if (part.wide, part.high) == (1, 1) {
                        for (out, block) in plane.iter_mut().zip(blocks.as_chunks::<64>().0) {
                            // (The mean of its pixels, as libjpeg rounds it.)
                            *out = (i32::from(block[0]).wrapping_mul(part.step).wrapping_add(4 + 1024) >> 3).clamp(0, 255) as u8;
                        }
                        continue;
                    }
                    let side = part.across * 8;
                    cpu.idct(blocks, &part.steps, &mut full[..side * 8], side);
                    means(&full[..side * 8], (part.wide, part.high), &mut sums[..side], plane, self.stride);
                }
            }
            for (y, line) in lines.next().into_iter().flat_map(|rows| rows.chunks_exact_mut(w * 3)).enumerate() {
                let of = |c: usize| &samples[(c * self.rows + y) * self.stride..][..w];
                match self.layout.colorspace {
                    ColorSpace::Luma => cpu.grey(of(0), line),
                    _ => cpu.rgb(of(0), of(1), of(2), line),
                }
            }
        }
        Ok(end)
    }
}

/// An MCU row's coefficients, component by component.
struct Held<'a> {
    layout: &'a CoeffLayout,
    data: &'a mut [i16],
}

impl CoeffRows for Held<'_> {
    fn begin(&mut self, _row: usize) -> [&mut [i16]; 4] {
        let mut left = &mut *self.data;
        let mut out: [&mut [i16]; 4] = [&mut [], &mut [], &mut [], &mut []];
        for (c, part) in out.iter_mut().enumerate().take(self.layout.components.len()) {
            (*part, left) = std::mem::take(&mut left).split_at_mut(self.layout.row_len(c));
        }
        out
    }

    fn end(&mut self, _row: usize) -> bool {
        true
    }
}

/// `of`, eight rows of a component's samples, to their means over pieces of it that are
/// `8 / wide` samples wide and `8 / high` tall: `high` rows, `stride` apart.
fn means(of: &[u8], (wide, high): (usize, usize), sums: &mut [u16], out: &mut [u8], stride: usize) {
    for (rows, out) in of.chunks_exact(of.len() / high).zip(out.chunks_mut(stride)) {
        sums.fill(0);
        for row in rows.chunks_exact(sums.len()) {
            for (sum, &v) in sums.iter_mut().zip(row) {
                *sum += u16::from(v);
            }
        }
        match wide {
            1 => across::<8>(sums, high, out),
            2 => across::<4>(sums, high, out),
            4 => across::<2>(sums, high, out),
            _ => across::<1>(sums, high, out),
        }
    }
}

/// The means of `N` sums each, each sum one of `8 / high` samples.
#[inline(always)]
fn across<const N: usize>(sums: &[u16], high: usize, out: &mut [u8]) {
    let samples = (N * 8 / high) as u16;
    let (half, shift) = (samples / 2, samples.trailing_zeros());
    for (out, sums) in out.iter_mut().zip(sums.as_chunks::<N>().0) {
        *out = ((sums.iter().sum::<u16>() + half) >> shift) as u8;
    }
}

/// `Header::shown` of a picture stored with orientation `turn` and read as `held` pixels, of
/// which it fills `fills` from the top left: a last column or row may stand for less than
/// eight of its own.
fn shown(turn: u8, held: (u32, u32), fills: (f64, f64)) -> Option<[f64; 4]> {
    let (right, below) = (f64::from(held.0) - fills.0, f64::from(held.1) - fills.1);
    if (right, below) == (0.0, 0.0) {
        return None;
    }
    let (left, top) = match turn {
        2 => (right, 0.0),
        3 => (right, below),
        4 => (0.0, below),
        6 => (below, 0.0),
        7 => (below, right),
        8 => (0.0, right),
        _ => (0.0, 0.0),
    };
    let (w, h) = if turn >= 5 { (fills.1, fills.0) } else { fills };
    Some([left, top, w, h])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fit::Mode;
    use crate::sink::upright_at;

    fn inside(side: u32) -> Want {
        Want { width: Some(side), height: Some(side), mode: Mode::Inside, enlarge: false }
    }

    #[test]
    fn which_size_is_read() {
        let eighths = |side, own, one_thread| {
            let s = Smaller { want: inside(side), full: None, one_thread };
            s.eighths(own, s.sizes())
        };
        // Twelve times smaller is the least for an eighth, six for a quarter, three for half.
        for (side, n) in [(1, Some(1)), (498, Some(1)), (504, Some(2)), (999, Some(2)), (1002, Some(4)), (1998, Some(4)), (2004, None), (9000, None)] {
            assert_eq!(eighths(side, (6000, 4000), true), n, "{side}");
            assert_eq!(eighths(side, (6000, 4000), false), n.filter(|&n| n < 4), "{side}");
        }
        assert_eq!(eighths(256, (32768, 1), true), None, "a row has nothing to spare");
        // The side that shrinks less decides.
        let pulled = Want { width: Some(100), height: Some(1000), mode: Mode::Stretch, enlarge: false };
        assert_eq!(Smaller { want: pulled, full: None, one_thread: true }.eighths((6000, 4000), &[1, 2, 4]), Some(4));
        // A RAW's own JPEG, smaller than the sensor's picture: by its own pixels.
        let raw = Smaller { want: inside(300), full: Some((6000, 4000)), one_thread: true };
        assert_eq!((raw.eighths((6000, 4000), raw.sizes()), raw.eighths((1800, 1200), raw.sizes())), (Some(1), Some(2)));
    }

    /// The look and the one who converts afterwards have to come to the same.
    #[test]
    fn who_reads_it_on_one_thread() {
        let of = |workers, cpus| Smaller::of(&How { cpus, enough: Some(inside(9)), ..How::default() }, None, Budget { ram: 1, workers });
        let few = usable_cpus() == Some(1);
        for (workers, cpus, one) in [(1, 0, true), (2, 0, few), (2, 1, true), (8, 1, true), (8, 4, few)] {
            assert_eq!(of(workers, cpus).unwrap().one_thread, one, "{workers} {cpus}");
        }
        let none = Budget { ram: 1, workers: 1 };
        assert!(Smaller::of(&How::default(), None, none).is_none());
        assert!(Smaller::of(&How { page: 1, enough: Some(inside(9)), ..How::default() }, None, none).is_none());
    }

    #[test]
    fn samples_made_fewer() {
        let of: Vec<u8> = (0..8 * 24).map(|i| (i * 7919 % 251) as u8).collect();
        for (wide, high) in [(8, 8), (8, 4), (4, 8), (4, 4), (4, 2), (2, 4), (2, 2), (2, 1), (1, 2)] {
            let mut out = vec![0; 30 * high];
            means(&of, (wide, high), &mut [0; 24], &mut out, 30);
            let (across, down) = (8 / wide, 8 / high);
            for y in 0..high {
                for x in 0..30 {
                    let all: Vec<u32> = (0..8 * 24).filter(|i| i / 24 / down == y && i % 24 / across == x).map(|i| of[i].into()).collect();
                    let n = all.len().max(1) as u32;
                    assert_eq!(u32::from(out[y * 30 + x]), (all.iter().sum::<u32>() + n / 2) / n, "{wide} x {high}: {x}, {y}");
                }
            }
        }
    }

    #[test]
    fn what_hangs_over_is_turned_too() {
        assert_eq!(shown(6, (20, 10), (20.0, 10.0)), None);
        let (w, h) = (20, 10);
        for turn in 1..=8 {
            let [left, top, wide, high] = shown(turn, (w, h), (19.25, 9.5)).unwrap();
            let (uw, uh) = upright_size(turn, w, h);
            // The stored picture's last pixel is the one that hangs over: three quarters across,
            // half down.
            let (y, x) = upright_at(turn, h - 1, w - 1, w, h);
            let (across, down) = if turn >= 5 { (0.5, 0.75) } else { (0.75, 0.5) };
            assert_eq!((wide, high), (f64::from(uw) - across, f64::from(uh) - down), "turn {turn}");
            assert_eq!((left, top), (if x == 0 { across } else { 0.0 }, if y == 0 { down } else { 0.0 }), "turn {turn}");
        }
    }
}
