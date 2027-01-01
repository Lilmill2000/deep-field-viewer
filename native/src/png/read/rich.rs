//! A PNG's picture with all it holds: its transparency as a fourth sample,
//! its 16 bits as 16 (PHASE6_DESIGN 6.3). The road is the plain one's
//! (mod.rs, rows.rs); only what a row becomes is another, and where its
//! pixels go: a picture stored turned is put upright as it is decoded.
//! For Rust callers (`api::png_decode_rich`), not a DLL export.

use super::super::zl;
use super::container::{self, Header};
use super::inflate::Error;
use super::pipe::{ChunkSource, Parts, Watch};
use super::rows::{self, Conv, Target};
use super::unfilter::Unfilter;
use super::{decode, fail, Job, Knobs, Source};
use crate::{cpu, zeroed, Fail, CANCELLED};
use std::sync::atomic::AtomicI32;

/// What a PNG holds that 8-bit RGB does not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PngMore {
    pub alpha: bool,
    pub sixteen: bool,
}

impl PngMore {
    /// Bytes of a pixel: RGB or RGBA, of 8 or of 16 bits.
    pub fn size(self) -> usize {
        (3 + self.alpha as usize) << self.sixteen as usize
    }
}

/// None: 8-bit RGB holds all of it. An alpha channel counts whatever is in
/// it, a palette's transparency only when an entry has some.
pub fn more(h: &Header) -> Option<PngMore> {
    let alpha = match h.color_type {
        0 => h.has_trns && h.trns.len() == 2,
        2 => h.has_trns && h.trns.len() == 6,
        3 => h.has_trns && h.trns.iter().take(h.palette.len() / 3).any(|a| *a < 255),
        _ => true,
    };
    let sixteen = h.bit_depth == 16;
    (alpha || sixteen).then_some(PngMore { alpha, sixteen })
}

/// `more` of the file `src`.
///
/// # Safety
/// As `Source::open`.
pub unsafe fn of_file(src: &Source) -> Result<Option<PngMore>, Fail> {
    Ok(more(&container::read_header(&mut src.open()?.0).map_err(fail)?))
}

/// What a row of the file holds. The transparent colour of a tRNS chunk
/// keeps its colour, at opacity 0.
pub enum Rich {
    /// The samples as they are to be (RGBA of 8 bits).
    Same,
    /// The same of 16 bits, which lie high byte first (RGB, RGBA).
    Swap,
    /// Grey or palette samples of 1 to 8 bits looked up in a table.
    Lut(u8, Box<[[u8; 4]; 256]>),
    RgbKey([u8; 3]),
    GreyA,
    Rgb16Key([u8; 6]),
    Grey16,
    Grey16Key([u8; 2]),
    GreyA16,
}

impl Rich {
    pub fn new(h: &Header, m: PngMore) -> Result<Rich, Error> {
        if more(h) != Some(m) {
            return Err(Error::BadHeader); // another file by now
        }
        Ok(match (h.color_type, m.sixteen, &h.trns[..]) {
            (0, true, &[a, b]) => Rich::Grey16Key([a, b]),
            (0, true, _) => Rich::Grey16,
            (2, true, k) if m.alpha => Rich::Rgb16Key(k.try_into().map_err(|_| Error::BadHeader)?),
            (2 | 6, true, _) => Rich::Swap,
            (4, true, _) => Rich::GreyA16,
            (0, _, k) => {
                let max = (1usize << h.bit_depth) - 1;
                let mut lut = Box::new([[0, 0, 0, 255]; 256]);
                for (v, px) in lut.iter_mut().enumerate().take(max + 1) {
                    px[..3].fill((v * 255 / max) as u8);
                }
                lut[u16::from_be_bytes([k[0], k[1]]) as usize & max][3] = 0;
                Rich::Lut(h.bit_depth, lut)
            }
            (2, _, k) => Rich::RgbKey([k[1], k[3], k[5]]),
            (3, ..) => {
                let mut lut = Box::new([[0, 0, 0, 255]; 256]);
                for ((px, p), i) in lut.iter_mut().zip(h.palette.chunks_exact(3)).zip(0..) {
                    *px = [p[0], p[1], p[2], h.trns.get(i).copied().unwrap_or(255)];
                }
                Rich::Lut(h.bit_depth, lut)
            }
            (4, ..) => Rich::GreyA,
            _ => Rich::Same,
        })
    }

    /// `w` pixels of unfiltered samples, as the picture's.
    pub fn row(&self, src: &[u8], w: usize, dst: &mut [u8]) {
        // (A 16-bit sample in this computer's order.)
        let two = |s: &[u8]| u16::from_be_bytes([s[0], s[1]]).to_ne_bytes();
        match self {
            Rich::Same => dst.copy_from_slice(&src[..dst.len()]),
            Rich::Swap => dst.chunks_exact_mut(2).zip(src.chunks_exact(2)).for_each(|(d, s)| d.copy_from_slice(&two(s))),
            Rich::Lut(8, lut) => dst.chunks_exact_mut(4).zip(src).for_each(|(d, s)| d.copy_from_slice(&lut[*s as usize])),
            Rich::Lut(bits, lut) => {
                let (bits, mask) = (*bits as usize, (1u8 << bits) - 1);
                for (d, bit) in dst.chunks_exact_mut(4).zip((0..w * bits).step_by(bits)) {
                    d.copy_from_slice(&lut[(src[bit >> 3] >> (8 - bits - (bit & 7)) & mask) as usize]);
                }
            }
            Rich::RgbKey(k) => {
                for (d, s) in dst.chunks_exact_mut(4).zip(src.chunks_exact(3)) {
                    d.copy_from_slice(&[s[0], s[1], s[2], if s == k { 0 } else { 255 }]);
                }
            }
            Rich::GreyA => dst.chunks_exact_mut(4).zip(src.chunks_exact(2)).for_each(|(d, s)| d.copy_from_slice(&[s[0], s[0], s[0], s[1]])),
            Rich::Rgb16Key(k) => {
                for (d, s) in dst.chunks_exact_mut(8).zip(src.chunks_exact(6)) {
                    d[..2].copy_from_slice(&two(s));
                    d[2..4].copy_from_slice(&two(&s[2..]));
                    d[4..6].copy_from_slice(&two(&s[4..]));
                    d[6..].fill(if s == k { 0 } else { 255 });
                }
            }
            Rich::Grey16 => {
                for (d, s) in dst.chunks_exact_mut(6).zip(src.chunks_exact(2)) {
                    let [a, b] = two(s);
                    d.copy_from_slice(&[a, b, a, b, a, b]);
                }
            }
            Rich::Grey16Key(k) => {
                for (d, s) in dst.chunks_exact_mut(8).zip(src.chunks_exact(2)) {
                    let ([a, b], o) = (two(s), if s == k { 0 } else { 255 });
                    d.copy_from_slice(&[a, b, a, b, a, b, o, o]);
                }
            }
            Rich::GreyA16 => {
                for (d, s) in dst.chunks_exact_mut(8).zip(src.chunks_exact(4)) {
                    let ([a, b], [o, p]) = (two(s), two(&s[2..]));
                    d.copy_from_slice(&[a, b, a, b, a, b, o, p]);
                }
            }
        }
    }
}

/// Where a decode puts its pixels: the first one, and the bytes from one to
/// the next in a stored row and from a row to the next.
#[derive(Clone, Copy)]
pub struct Place {
    pub out: *mut u8,
    pub step: isize,
    pub stride: isize,
}

/// As `mod.rs`'s `decode`, all the file holds. Ok(false): a checksum does
/// not match, or the file's end is missing.
///
/// # Safety
/// As `Source::open`; every pixel of the picture must have its own `more.size()`
/// writable bytes where `at` puts it; `cancel` must be alive.
pub unsafe fn decode_rich(src: &Source, more: PngMore, at: Place, width: usize, height: usize, threads: i32, cancel: &AtomicI32) -> Result<bool, Fail> {
    let job = Job {
        out: at.out,
        stride: at.stride,
        step: at.step,
        width,
        height,
        page: [0; 3],
        more: Some(more),
        threads,
        band_rows: 0,
        watch: Watch::new(cancel, None, std::ptr::null_mut()),
        level: cpu::level(),
        // (Buffers for 2 MiB of a stretch, not the plain road's 4: half the memory, and as fast.)
        knobs: Knobs { cap: 2 << 20, ..Knobs::current() },
    };
    if job.watch.stopped() {
        return Err(Fail::new(CANCELLED, "cancelled"));
    }
    decode(src, &job, &mut 0)
}

/// Bytes of rows inflated at a time from a slab: they stay in the cache
/// until they are pixels.
const PIECE: usize = 256 << 10;

/// The rows of one slab, a few at a time.
struct SlabRows<'a> {
    inf: zl::Inflating<'a>,
    piece: Vec<u8>,
    left: usize,
    /// The next row is the slab's first, below another slab.
    below: bool,
}

impl ChunkSource for SlabRows<'_> {
    fn next(&mut self) -> Result<Option<Parts>, Error> {
        let n = self.piece.len().min(self.left);
        self.left -= n;
        // (A first row that leans on the slab above: not a slab of the app's.)
        if n == 0 || !self.inf.fill(&mut self.piece[..n]) || (std::mem::take(&mut self.below) && self.piece[0] > 1) {
            return Err(Error::Corrupt);
        }
        Ok(Some([(self.piece.as_ptr(), n), (std::ptr::null(), 0)]))
    }

    fn sum_bad(&self) -> bool {
        false
    }
}

/// One slab of a picture the app's writer stored as `more` says: `data` is
/// raw deflate and holds `rows` rows exactly.
///
/// # Safety
/// `out` must be writable for the rows, packed.
pub unsafe fn read_slab(data: &[u8], first: bool, rows: usize, width: usize, more: PngMore, out: *mut u8, cancel: &AtomicI32) -> Result<(), Fail> {
    let row = width * more.size();
    let h = Header {
        width: width as u32,
        height: rows as u32,
        bit_depth: 8 << more.sixteen as u8,
        color_type: if more.alpha { 6 } else { 2 },
        ..Header::default()
    };
    // (Rows longer than the slab could unpack to: no memory for those.)
    if row as u64 > (data.len() as u64 + 64) * super::MOST_INFLATION {
        return Err(fail(Error::Corrupt));
    }
    let level = cpu::level();
    let conv = Conv::rich(&h, more).map_err(fail)?;
    let watch = Watch::new(cancel, None, std::ptr::null_mut());
    let t = Target { dst: out, stride: row as isize, step: more.size() as isize, band: usize::MAX, watch: &watch };
    let scratch = rows::Scratch::new(&h, &conv, &t).map_err(fail)?;
    let piece = zeroed((PIECE / (row + 1)).clamp(1, rows) * (row + 1)).map_err(|_| fail(Error::NoMemory))?;
    let inf = zl::Inflating::new(data).map_err(|_| fail(Error::NoMemory))?;
    let mut src = SlabRows { inf, piece, left: rows * (row + 1), below: !first };
    rows::decode_rows(&h, &conv, Unfilter::new(level), &mut src, &t, scratch, &mut 0).map_err(fail)?;
    if src.inf.ends() { Ok(()) } else { Err(fail(Error::Corrupt)) }
}
