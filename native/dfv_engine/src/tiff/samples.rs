//! TIFF samples of any type (T15): tifffile's sample types (`SAMPLE_DTYPES`),
//! what `TiffPage.decode` does after the codec (bits packed below 8 or
//! between whole bytes unpacked, the byte order made the machine's, the
//! predictors undone), and `_tiff_pixels` (imaging.py:489-517) for every
//! type: `_to8`'s depths, the top byte of 16-bit numbers, `tiff_stretch`
//! for floats and wide whole numbers, and `to_rgb8`'s alpha step.
//!
//! Decoded samples are held in the machine's byte order (little-endian),
//! `size` bytes each, as numpy holds them after tifffile's `astype('=' ...)`.

use std::sync::OnceLock;

use super::strips::Pixels;
use super::tone::Stretch;

/// numpy's kinds of number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Num {
    /// Unsigned whole numbers (`u`).
    U,
    /// Signed whole numbers (`i`).
    I,
    /// Floats (`f`).
    F,
    /// One bit a pixel (`?`, numpy's bool).
    Bool,
    /// Complex numbers: a type numpy has, which no reader here shows.
    Other,
}

/// A sample type, as tifffile's `page.dtype`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Dtype {
    pub num: Num,
    /// Bytes a sample.
    pub size: usize,
}

impl Dtype {
    pub const U8: Dtype = Dtype { num: Num::U, size: 1 };
    pub const U16: Dtype = Dtype { num: Num::U, size: 2 };

    /// Unsigned 8- or 16-bit: the types `_tiff_plan` does not call wide.
    pub fn narrow(&self) -> bool {
        *self == Dtype::U8 || *self == Dtype::U16
    }

    /// numpy's `kind in "uif"`.
    pub fn uif(&self) -> bool {
        matches!(self.num, Num::U | Num::I | Num::F)
    }

    /// `np.iinfo(dtype)` (min, max) for whole numbers.
    pub fn int_range(&self) -> (f64, f64) {
        let bits = self.size as i32 * 8;
        match self.num {
            Num::I => (-(2f64.powi(bits - 1)), 2f64.powi(bits - 1) - 1.0),
            _ => (0.0, 2f64.powi(bits) - 1.0),
        }
    }
}

/// tifffile's `SAMPLE_DTYPES` for (SampleFormat, BitsPerSample): None where
/// tifffile has no type (and `page.dtype` is None).
pub fn dtype(sampleformat: Option<u64>, bits: Option<u64>) -> Option<Dtype> {
    let (f, b) = (sampleformat?, bits?);
    let d = |num, size| Some(Dtype { num, size });
    match (f, b) {
        (1 | 4, 1) => d(Num::Bool, 1),
        (1 | 4, 2..=8) => d(Num::U, 1),
        (1 | 4, 9..=16) => d(Num::U, 2),
        (1 | 4, 17..=32) => d(Num::U, 4),
        (1 | 4, 64) => d(Num::U, 8),
        (2, 8) => d(Num::I, 1),
        (2, 16) => d(Num::I, 2),
        (2, 32) => d(Num::I, 4),
        (2, 64) => d(Num::I, 8),
        (3, 16) => d(Num::F, 2),
        (3, 24 | 32) => d(Num::F, 4),
        (3, 64) => d(Num::F, 8),
        (5, 16) | (6, 64) => d(Num::Other, 8),
        (5, 32) | (6, 128) | (5, 64) => d(Num::Other, 16),
        _ => None,
    }
}

/// IEEE half to single precision (exact).
pub fn half(h: u16) -> f32 {
    let sign = (h as u32 & 0x8000) << 16;
    let exp = (h >> 10) & 0x1f;
    let man = (h & 0x3ff) as u32;
    let bits = match (exp, man) {
        (0, 0) => sign,
        (0, _) => {
            // Subnormal: normalise.
            let mut e = 127 - 15 + 1;
            let mut m = man;
            while m & 0x400 == 0 {
                m <<= 1;
                e -= 1;
            }
            sign | ((e as u32) << 23) | ((m & 0x3ff) << 13)
        }
        (0x1f, 0) => sign | 0x7f80_0000,
        (0x1f, _) => sign | 0x7fc0_0000 | (man << 13),
        _ => sign | (((exp as u32) + 127 - 15) << 23) | (man << 13),
    };
    f32::from_bits(bits)
}

/// The sample at `s` (machine byte order) as float64, as `astype(np.float64)`.
#[inline]
pub fn value(dt: Dtype, s: &[u8]) -> f64 {
    match (dt.num, dt.size) {
        (Num::U | Num::Bool, 1) => s[0] as f64,
        (Num::U, 2) => u16::from_le_bytes([s[0], s[1]]) as f64,
        (Num::U, 4) => u32::from_le_bytes(s[..4].try_into().unwrap()) as f64,
        (Num::U, 8) => u64::from_le_bytes(s[..8].try_into().unwrap()) as f64,
        (Num::I, 1) => s[0] as i8 as f64,
        (Num::I, 2) => i16::from_le_bytes([s[0], s[1]]) as f64,
        (Num::I, 4) => i32::from_le_bytes(s[..4].try_into().unwrap()) as f64,
        (Num::I, 8) => i64::from_le_bytes(s[..8].try_into().unwrap()) as f64,
        (Num::F, 2) => half(u16::from_le_bytes([s[0], s[1]])) as f64,
        (Num::F, 4) => f32::from_le_bytes(s[..4].try_into().unwrap()) as f64,
        (Num::F, 8) => f64::from_le_bytes(s[..8].try_into().unwrap()),
        _ => f64::NAN,
    }
}

/// A whole-number sample as u64 (its bits, for unsigned types).
#[inline]
fn whole(size: usize, s: &[u8]) -> u64 {
    match size {
        1 => s[0] as u64,
        2 => u16::from_le_bytes([s[0], s[1]]) as u64,
        4 => u32::from_le_bytes(s[..4].try_into().unwrap()) as u64,
        _ => u64::from_le_bytes(s[..8].try_into().unwrap()),
    }
}

/// Reverse the byte order of every `size`-byte sample in `buf`.
pub fn swap(buf: &mut [u8], size: usize) {
    if size > 1 {
        for s in buf.chunks_exact_mut(size) {
            s.reverse();
        }
    }
}

/// imagecodecs' `packints_decode(data, dtype, bits, runlen)`: runs of `run`
/// samples of `bits` bits each, most significant bit first, every run
/// starting on a byte; into `out`, `size` bytes a sample (machine order).
/// Gives the number of whole samples written (fewer when `data` ends first).
pub fn unpack_bits(data: &[u8], bits: u32, run: usize, size: usize, out: &mut [u8]) -> usize {
    let per_run = (run * bits as usize).div_ceil(8);
    let room = out.len() / size;
    if size == 1 && run > 0 {
        match bits {
            1 => return unpack_small::<1, 8>(data, run, per_run, out),
            2 => return unpack_small::<2, 4>(data, run, per_run, out),
            4 => return unpack_small::<4, 2>(data, run, per_run, out),
            _ => {}
        }
    }
    let mut n = 0;
    for chunk in data.chunks(per_run.max(1)) {
        let (mut acc, mut have, mut i) = (0u64, 0u32, 0usize);
        for _ in 0..run {
            if n >= room {
                return n;
            }
            while have < bits {
                if i >= chunk.len() {
                    return n;
                }
                acc = (acc << 8) | chunk[i] as u64;
                i += 1;
                have += 8;
            }
            let v = (acc >> (have - bits)) & ((1u64 << bits) - 1);
            have -= bits;
            acc &= (1u64 << have) - 1;
            out[n * size..(n + 1) * size].copy_from_slice(&v.to_le_bytes()[..size]);
            n += 1;
        }
    }
    n
}

/// Eight pixels, white for a set bit, of every byte.
fn bits_table() -> &'static [[u8; 24]; 256] {
    static TABLE: OnceLock<Box<[[u8; 24]; 256]>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table = Box::new([[0; 24]; 256]);
        for (byte, px) in table.iter_mut().enumerate() {
            px.chunks_exact_mut(3).enumerate().for_each(|(i, px)| px.fill(if byte << i & 0x80 != 0 { 255 } else { 0 }));
        }
        table
    })
}

/// A row of 1-bit samples, eight to a byte, to the RGB pixels of `dst`: white
/// for 1, or (`turned`) for 0.
pub fn bits(src: &[u8], dst: &mut [u8], turned: bool) {
    let (turn, table) = (if turned { 0xFF } else { 0 }, bits_table());
    let (whole, rest) = dst.split_at_mut(dst.len() / 24 * 24);
    for (s, d) in src.iter().zip(whole.chunks_exact_mut(24)) {
        d.copy_from_slice(&table[(s ^ turn) as usize]);
    }
    if let (Some(s), true) = (src.last(), !rest.is_empty()) {
        rest.copy_from_slice(&table[(s ^ turn) as usize][..rest.len()]);
    }
}

/// `unpack_bits` where a byte has `PER` samples of `BITS` bits, a byte at a time.
fn unpack_small<const BITS: usize, const PER: usize>(data: &[u8], run: usize, per_run: usize, out: &mut [u8]) -> usize {
    let split = |b: u8| -> [u8; PER] { std::array::from_fn(|k| b >> (8 - BITS * (k + 1)) & ((1 << BITS) - 1)) };
    let mut n = 0;
    for (chunk, out) in data.chunks(per_run).zip(out.chunks_mut(run)) {
        let mut samples = out.chunks_exact_mut(PER);
        for (o, &b) in samples.by_ref().zip(chunk) {
            o.copy_from_slice(&split(b));
        }
        let (whole, rest) = (out.len() / PER, out.len() % PER);
        if let (Some(&b), 1..) = (chunk.get(whole), rest) {
            out[whole * PER..].copy_from_slice(&split(b)[..rest]);
        }
        n += out.len().min(chunk.len() * PER);
    }
    n
}

/// imagecodecs' `float24_decode`: 24-bit floats (a sign, 7 bits of
/// exponent biased by 63, 16 of mantissa) as 32-bit ones into `out`
/// (machine order); whole values only. Gives the number written.
pub fn float24_decode(data: &[u8], little: bool, out: &mut [u8]) -> usize {
    let mut n = 0;
    for (v, o) in data.chunks_exact(3).zip(out.chunks_exact_mut(4)) {
        let raw = if little {
            v[0] as u32 | (v[1] as u32) << 8 | (v[2] as u32) << 16
        } else {
            (v[0] as u32) << 16 | (v[1] as u32) << 8 | v[2] as u32
        };
        o.copy_from_slice(&float24(raw).to_le_bytes());
        n += 1;
    }
    n
}

/// One 24-bit float as imagecodecs widens it.
fn float24(raw: u32) -> f32 {
    let sign = (raw >> 23) & 1;
    let exp = (raw >> 16) & 0x7f;
    let man = raw & 0xffff;
    match exp {
        0 => {
            // Below the normal range: man * 2^-78.
            let v = man as f32 * f32::from_bits((127 - 78) << 23);
            if sign == 1 {
                -v
            } else {
                v
            }
        }
        0x7f if man == 0 => f32::from_bits(sign << 31 | 0x7f80_0000),
        0x7f => f32::from_bits(0x7fc0_0000),
        _ => f32::from_bits(sign << 31 | (exp + 64) << 23 | man << 7),
    }
}

/// Undo TIFF's horizontal predictor (2) on samples of `size` bytes (machine
/// order): each row of `cols` pixels of `spp` samples, wrapping as numpy's
/// whole numbers wrap.
pub fn unpredict(buf: &mut [u8], rows: usize, cols: usize, spp: usize, size: usize) {
    if size == 1 {
        return super::strips::unpredict8(buf, rows, cols, spp);
    }
    let row = cols * spp * size;
    if row == 0 {
        return;
    }
    for r in buf.chunks_exact_mut(row).take(rows) {
        for i in spp..cols * spp {
            let (a, b) = ((i - spp) * size, i * size);
            match size {
                2 => {
                    let v = u16::from_le_bytes([r[a], r[a + 1]]).wrapping_add(u16::from_le_bytes([r[b], r[b + 1]]));
                    r[b..b + 2].copy_from_slice(&v.to_le_bytes());
                }
                4 => {
                    let v = u32::from_le_bytes(r[a..a + 4].try_into().unwrap())
                        .wrapping_add(u32::from_le_bytes(r[b..b + 4].try_into().unwrap()));
                    r[b..b + 4].copy_from_slice(&v.to_le_bytes());
                }
                _ => {
                    let v = u64::from_le_bytes(r[a..a + 8].try_into().unwrap())
                        .wrapping_add(u64::from_le_bytes(r[b..b + 8].try_into().unwrap()));
                    r[b..b + 8].copy_from_slice(&v.to_le_bytes());
                }
            }
        }
    }
}

/// Undo the floating-point predictor (3; Adobe's Technical Note 3, as
/// libtiff's `fpAcc` and imagecodecs' `floatpred_decode`): in each row the
/// bytes were differenced (`spp` apart), after the samples' bytes were laid
/// out most significant byte first, one byte plane after another. `src` is
/// as decompressed, `out` gets the samples in machine order.
pub fn unpredict_float(src: &mut [u8], out: &mut [u8], rows: usize, cols: usize, spp: usize, size: usize) {
    let wc = cols * spp;
    let row = wc * size;
    if row == 0 {
        return;
    }
    for (s, o) in src.chunks_exact_mut(row).zip(out.chunks_exact_mut(row)).take(rows) {
        for i in spp..row {
            s[i] = s[i].wrapping_add(s[i - spp]);
        }
        match size {
            2 => together::<2>(s, o),
            4 => together::<4>(s, o),
            _ => together::<8>(s, o),
        }
    }
}

/// Samples whose bytes lie apart, the most significant ones first.
fn together<const S: usize>(s: &[u8], o: &mut [u8]) {
    let n = s.len() / S;
    // Byte b of a sample in little-endian order is plane S-1-b.
    let planes: [&[u8]; S] = std::array::from_fn(|b| &s[(S - 1 - b) * n..][..n]);
    for (k, o) in o.chunks_exact_mut(S).enumerate() {
        for b in 0..S {
            o[b] = planes[b][k];
        }
    }
}

/// How one colour or alpha sample becomes a display byte (`_to8`'s cases
/// and `_high_bytes`, for the types that are not stretched).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Depth {
    /// 8-bit samples: as they are.
    Plain8,
    /// 16-bit samples: the top byte.
    High16,
    /// 1 to 7 bits in a byte: `min(v, most) * 255 // most`.
    Low { most: u32 },
    /// 9 to 15 bits in 16: `min(v >> (bits - 8), 255)`.
    Shift { by: u32 },
}

/// `_tiff_pixels` for any type: decoded samples to 8-bit RGB.
#[derive(Clone, Debug)]
pub enum Convert {
    /// 8-bit samples (the Gate 1 subset's own fast path).
    Bytes(Pixels),
    /// Anything else.
    General(General),
}

#[derive(Clone, Debug)]
pub struct General {
    pub dtype: Dtype,
    pub spp: usize,
    pub colours: usize,
    pub alpha: Option<usize>,
    pub premultiplied: bool,
    pub depth: Option<Depth>,
    /// For floats and wide whole numbers: `formats.tiff_stretch`'s function.
    pub stretch: Option<Stretch>,
    /// `stretch` for every value of a 1- or 2-byte type (numpy would give the
    /// same for each, so a table is the same function).
    table: Option<Vec<u8>>,
}

impl Convert {
    /// `_tiff_pixels(dtype, depth, samples, colours, alpha, premultiplied, stretch)`.
    /// `stretch` must be given exactly when the type is wide.
    pub fn new(
        dtype: Dtype,
        bits: u64,
        spp: usize,
        colours: usize,
        alpha: Option<usize>,
        premultiplied: bool,
        stretch: Option<Stretch>,
    ) -> Convert {
        if dtype == Dtype::U8 && bits == 8 {
            return Convert::Bytes(Pixels { spp, colours, alpha, premultiplied });
        }
        let depth = if stretch.is_some() {
            None
        } else if dtype == Dtype::U16 && bits == 16 {
            Some(Depth::High16)
        } else if dtype.size == 1 && (1..8).contains(&bits) {
            Some(Depth::Low { most: (1u32 << bits) - 1 })
        } else if dtype.size == 2 && (9..16).contains(&bits) {
            Some(Depth::Shift { by: bits as u32 - 8 })
        } else if dtype.size == 1 {
            // (a u8 with any other depth: _to8 takes the type's full range)
            Some(Depth::Plain8)
        } else {
            Some(Depth::High16)
        };
        let table = match &stretch {
            Some(s) if dtype.size <= 2 => Some(
                (0..1usize << (8 * dtype.size))
                    .map(|v| s.byte(value(dtype, &(v as u16).to_le_bytes()[..dtype.size])))
                    .collect(),
            ),
            _ => None,
        };
        Convert::General(General { dtype, spp, colours, alpha, premultiplied, depth, stretch, table })
    }

    /// One sample of 0 or 1 a pixel: black and white, or (`turned`) white and black.
    pub fn ink(turned: bool) -> Convert {
        let table = Some(if turned { vec![255, 0] } else { vec![0, 255] });
        Convert::General(General { dtype: Dtype::U8, spp: 1, colours: 1, alpha: None, premultiplied: false, depth: None, stretch: None, table })
    }

    /// Whether it is `ink`, and of which kind.
    pub fn of_ink(&self) -> Option<bool> {
        match self {
            Convert::General(General { depth: None, stretch: None, table: Some(t), .. }) => Some(t[0] == 255),
            _ => None,
        }
    }

    /// What a strip that isn't in the file shows: samples of 0 on a page of ink
    /// (white by most of them); the page (`PAGE`) where there is an opacity, which is 0
    /// there; else black, whatever a sample of 0 is. So is one with an opacity that is
    /// `lost`: what was there isn't known.
    pub fn nothing(&self, lost: bool) -> u8 {
        let clear = match self {
            Convert::Bytes(p) => p.alpha.is_some(),
            Convert::General(g) => g.alpha.is_some(),
        };
        if clear && !lost || self.of_ink() == Some(true) { 255 } else { 0 }
    }

    /// Whether the decoded samples are the picture already (no conversion).
    pub fn plain(&self) -> bool {
        matches!(self, Convert::Bytes(p) if p.plain())
    }

    /// Where every sample is a byte and a colour of its own: what each gives.
    pub fn each_byte(&self) -> Option<[u8; 256]> {
        match self {
            Convert::General(g) if g.dtype.size == 1 && g.alpha.is_none() && g.colours == 3 && g.spp == 3 => {
                Some(std::array::from_fn(|v| g.ink(&[v as u8])))
            }
            _ => None,
        }
    }

    /// Samples a pixel.
    pub fn spp(&self) -> usize {
        match self {
            Convert::Bytes(p) => p.spp,
            Convert::General(g) => g.spp,
        }
    }

    /// One row: `src` holds `cols` pixels of decoded samples (machine
    /// order), `dst` gets `cols` RGB pixels.
    pub fn row(&self, src: &[u8], dst: &mut [u8], cols: usize) {
        match self {
            Convert::Bytes(p) => p.row(src, dst, cols),
            Convert::General(g) => g.row(src, dst, cols),
        }
    }
}

impl General {
    /// A colour sample's display byte.
    #[inline]
    fn ink(&self, s: &[u8]) -> u8 {
        if let Some(t) = &self.table {
            let v = if self.dtype.size == 1 { s[0] as usize } else { u16::from_le_bytes([s[0], s[1]]) as usize };
            return t[v];
        }
        if let Some(st) = &self.stretch {
            return st.byte(value(self.dtype, s));
        }
        self.fixed(s)
    }

    /// `_to8` / `_high_bytes` for the types that are not stretched.
    #[inline]
    fn fixed(&self, s: &[u8]) -> u8 {
        let v = whole(self.dtype.size, s);
        match self.depth {
            Some(Depth::Plain8) | None => v as u8,
            Some(Depth::High16) => (v >> 8) as u8,
            Some(Depth::Low { most }) => (v.min(most as u64) * 255 / most as u64) as u8,
            Some(Depth::Shift { by }) => (v >> by).min(255) as u8,
        }
    }

    /// The alpha sample's byte: for stretched types, 0..1 (floats) or the
    /// type's whole range (whole numbers) onto 0..255 (imaging.py:509-511).
    #[inline]
    fn cover(&self, s: &[u8]) -> u8 {
        if self.stretch.is_some() {
            let top = if self.dtype.num == Num::F { 1.0 } else { self.dtype.int_range().1 };
            let mut v = value(self.dtype, s);
            if v.is_nan() {
                v = 0.0;
            } else if v.is_infinite() {
                v = if v > 0.0 { f64::MAX } else { f64::MIN };
            }
            let c = v * (255.0 / top) + 0.5;
            return c.clamp(0.0, 255.0) as u8;
        }
        self.fixed(s)
    }

    fn row(&self, src: &[u8], dst: &mut [u8], cols: usize) {
        let size = self.dtype.size;
        let px = self.spp * size;
        let page = crate::PAGE;
        // A curve, or a black that isn't 0, was measured on the colours as they were
        // before the opacity was multiplied in (`Scale::seen`): they are shown by it so.
        let apart = self.stretch.filter(|s| self.premultiplied && (s.lo, s.c0, s.m) != (0.0, 0.0, 0.5));
        for (s, d) in src[..cols * px].chunks_exact(px).zip(dst[..cols * 3].chunks_exact_mut(3)) {
            let sample = |k: usize| &s[k * size..(k + 1) * size];
            let mut ink = [0u8; 3];
            if self.colours == 1 {
                ink = [self.ink(sample(0)); 3];
            } else {
                for (k, v) in ink.iter_mut().enumerate() {
                    *v = self.ink(sample(k));
                }
            }
            match self.alpha {
                None => d.copy_from_slice(&ink),
                Some(a) => {
                    let al = self.cover(sample(a)) as u32;
                    if let (Some(st), 1..) = (&apart, al) {
                        let by = value(self.dtype, sample(a)) / if self.dtype.num == Num::F { 1.0 } else { self.dtype.int_range().1 };
                        for (k, v) in ink.iter_mut().enumerate() {
                            *v = st.byte(value(self.dtype, sample(k.min(self.colours - 1))) / by);
                        }
                    }
                    for k in 0..3 {
                        let c = ink[k] as u32;
                        let c = if self.premultiplied && apart.is_none() { c.min(al) * 255 } else { c * al };
                        d[k] = ((c + page[k] as u32 * (255 - al) + 127) / 255) as u8;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn float24_widens_as_imagecodecs() {
        // 1.0: exponent 63, mantissa 0; -2.5: exponent 64, mantissa 0x4000.
        assert_eq!(float24(63 << 16), 1.0);
        assert_eq!(float24(1 << 23 | 64 << 16 | 0x4000), -2.5);
        assert_eq!(float24(1), f32::from_bits((127 - 78) << 23));
        assert_eq!(float24(0x7f << 16), f32::INFINITY);
        assert!(float24(0x7f << 16 | 1).is_nan());
        // imagecodecs writes 1.0 as 00 00 3f (little-endian), 3f 00 00 (big).
        let mut out = [0u8; 8];
        assert_eq!(float24_decode(&[0x00, 0x00, 0x3f, 0x00, 0x40, 0xc0], true, &mut out), 2);
        assert_eq!(f32::from_le_bytes(out[..4].try_into().unwrap()), 1.0);
        assert_eq!(f32::from_le_bytes(out[4..].try_into().unwrap()), -2.5);
        assert_eq!(float24_decode(&[0x3f, 0x00, 0x00, 0x00], false, &mut out), 1);
        assert_eq!(f32::from_le_bytes(out[..4].try_into().unwrap()), 1.0);
    }

    #[test]
    fn dtypes_like_tifffile() {
        assert_eq!(dtype(Some(1), Some(1)), Some(Dtype { num: Num::Bool, size: 1 }));
        assert_eq!(dtype(Some(1), Some(4)), Some(Dtype::U8));
        assert_eq!(dtype(Some(4), Some(12)), Some(Dtype::U16));
        assert_eq!(dtype(Some(1), Some(24)), Some(Dtype { num: Num::U, size: 4 }));
        assert_eq!(dtype(Some(1), Some(48)), None);
        assert_eq!(dtype(Some(2), Some(12)), None);
        assert_eq!(dtype(Some(3), Some(16)), Some(Dtype { num: Num::F, size: 2 }));
        assert_eq!(dtype(Some(3), Some(8)), None);
        assert_eq!(dtype(None, Some(8)), None);
        assert_eq!(Dtype { num: Num::I, size: 2 }.int_range(), (-32768.0, 32767.0));
        assert_eq!(Dtype { num: Num::U, size: 4 }.int_range(), (0.0, 4294967295.0));
    }

    #[test]
    fn halves() {
        for (h, f) in [(0x3c00u16, 1.0f32), (0xc000, -2.0), (0x0001, 5.960464477539063e-8), (0x7bff, 65504.0), (0x0000, 0.0)] {
            assert_eq!(half(h), f, "{h:#x}");
        }
        assert!(half(0x7c00).is_infinite() && half(0xfc00) < 0.0);
        assert!(half(0x7e00).is_nan());
    }

    #[test]
    fn packed_bits_like_imagecodecs() {
        // imagecodecs.packints_encode([1, 2, 3, 4095, 5], 12) = 001002003fff0050 (and 10 bits: 0040200fff0140).
        let mut out = [0u8; 10];
        assert_eq!(unpack_bits(&[0x00, 0x10, 0x02, 0x00, 0x3f, 0xff, 0x00, 0x50], 12, 5, 2, &mut out), 5);
        let v: Vec<u16> = out.chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        assert_eq!(v, [1, 2, 3, 4095, 5]);
        assert_eq!(unpack_bits(&[0x00, 0x40, 0x20, 0x0f, 0xff, 0x01, 0x40], 10, 5, 2, &mut out), 5);
        let v: Vec<u16> = out.chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        assert_eq!(v, [1, 2, 3, 1023, 5]);
        // Runs start on a byte: two rows of three 2-bit samples.
        let mut out = [0u8; 6];
        assert_eq!(unpack_bits(&[0b01_10_11_00, 0b11_00_01_00], 2, 3, 1, &mut out), 6);
        assert_eq!(out, [1, 2, 3, 3, 0, 1]);
    }

    /// What a byte gives is what it gives in a row.
    #[test]
    fn bytes_by_a_table() {
        let all: Vec<u8> = (0..=255).flat_map(|v: u8| [v, v.wrapping_add(1), v.wrapping_mul(3)]).collect();
        for bits in [1, 2, 4, 7, 9] {
            let convert = Convert::new(Dtype::U8, bits, 3, 3, None, false, None);
            let (table, mut row) = (convert.each_byte().unwrap(), vec![0; all.len()]);
            convert.row(&all, &mut row, 256);
            assert!(all.iter().zip(&row).all(|(&v, &r)| table[v as usize] == r), "{bits} bits");
        }
        // Not where a pixel is more than its three colours, or one of them is all.
        assert!(Convert::new(Dtype::U8, 4, 4, 3, Some(3), false, None).each_byte().is_none());
        assert!(Convert::new(Dtype::U8, 4, 3, 1, None, false, None).each_byte().is_none());
    }

    /// Those of less than a byte, taken a byte at a time, are what they are
    /// taken one by one, wherever the data or the room ends.
    #[test]
    fn small_samples_a_byte_at_a_time() {
        let data: Vec<u8> = (0..40u32).map(|i| (i * 73 + 41) as u8).collect();
        for (bits, run, len, room) in [1, 2, 4].iter().flat_map(|&b| (1..20).map(move |r| (b, r))).flat_map(|(b, r)| [(b, r, 40, 100), (b, r, 7, 100), (b, r, 40, 37)]) {
            // (Samples of two bytes take the other way.)
            let (mut one, mut two) = (vec![9u8; room], vec![9u8; room * 2]);
            let n = unpack_bits(&data[..len], bits, run, 1, &mut one);
            assert_eq!(n, unpack_bits(&data[..len], bits, run, 2, &mut two), "{bits} bits, {run} a row, {len} bytes, room for {room}");
            assert!(one[..n].iter().zip(two.chunks_exact(2)).all(|(a, b)| *a == b[0]) && one[n..].iter().all(|&v| v == 9));
        }
    }

    #[test]
    fn predictors() {
        let mut b: Vec<u8> = [1u16, 1, 65535, 2].iter().flat_map(|v| v.to_le_bytes()).collect();
        unpredict(&mut b, 1, 4, 1, 2);
        let v: Vec<u16> = b.chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        assert_eq!(v, [1, 2, 1, 3]);
        // Floats 1.0 and 2.0 (3f800000, 40000000), one sample a pixel:
        // planes [3f 40][80 00][00 00][00 00], then differenced.
        let mut src = vec![0x3f, 0x01, 0x40, 0x80, 0x00, 0x00, 0x00, 0x00];
        let mut out = vec![0u8; 8];
        unpredict_float(&mut src, &mut out, 1, 2, 1, 4);
        assert_eq!(f32::from_le_bytes(out[..4].try_into().unwrap()), 1.0);
        assert_eq!(f32::from_le_bytes(out[4..].try_into().unwrap()), 2.0);
    }

    #[test]
    fn depths_like_to8() {
        let c = Convert::new(Dtype::U16, 12, 1, 1, None, false, None);
        let mut d = [0u8; 3];
        c.row(&4095u16.to_le_bytes(), &mut d, 1);
        assert_eq!(d, [255; 3]);
        c.row(&65535u16.to_le_bytes(), &mut d, 1); // above the range: white, not wrapped
        assert_eq!(d, [255; 3]);
        c.row(&2048u16.to_le_bytes(), &mut d, 1);
        assert_eq!(d, [128; 3]);
        let c = Convert::new(Dtype::U8, 4, 1, 1, None, false, None);
        c.row(&[7], &mut d, 1);
        assert_eq!(d, [(7u32 * 255 / 15) as u8; 3]);
        let c = Convert::new(Dtype::U16, 16, 4, 3, Some(3), false, None);
        let px: Vec<u8> = [0xff00u16, 0x8000, 0x00ff, 0x8080].iter().flat_map(|v| v.to_le_bytes()).collect();
        c.row(&px, &mut d, 1);
        let f = |ink: u32, a: u32| ((ink * a + 255 * (255 - a) + 127) / 255) as u8;
        assert_eq!(d, [f(255, 128), f(128, 128), f(0, 128)]);
    }
}
