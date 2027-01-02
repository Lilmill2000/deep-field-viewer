//! DFV CHANGE (new file): the parts of a VP8 key frame that Deep Field
//! Viewer's engine (dfv_engine, `src/small/webp.rs`) runs as two stages
//! (its PHASE5_DESIGN 4.5):
//!
//! - **Stage one**, [`Parser`]: the frame header, then a macroblock row at a
//!   time the modes (first partition) and the dequantised coefficients (the
//!   row's token partition), as libwebp's `VP8GetHeaders`, `ParseIntraMode`,
//!   `ParseResiduals` and `GetCoeffsFast` (src/dec/vp8_dec.c, tree_dec.c,
//!   quant_dec.c). The bool decoder is libwebp's `VP8BitReader` (a 56-bit
//!   window, refilled 7 bytes at a time), with its end-of-data rule: a
//!   partition whose data runs out marks the frame unreadable, as libwebp's
//!   `VP8DecodeMB` and `VP8ParseIntraModeRow` do. The second-order (WHT)
//!   transform runs here, as in libwebp; the 4x4 inverse DCTs do not.
//!   Most coefficients are read by `tokens`, a faster reader of the same decisions.
//! - **Stage two**, [`Recon`]: one macroblock at a time, intra prediction from
//!   unfiltered neighbours and the inverse DCT (libwebp's `ReconstructRow`,
//!   src/dec/frame_dec.c, and its predictors and transforms, src/dsp/dec.c),
//!   then the loop filter (`DoFilter` and the filters of src/dsp/dec.c) on its
//!   way into the caller's rows; and [`rgb_row`], the "fancy" (bilinear) chroma
//!   upsampling and YUV to RGB of this crate (`lossy/yuv.rs`, libwebp's).
//!
//! Stage two has two forms: by the vector instructions of x86-64 and 64-bit Arm (`recon`,
//! `edges`, `colour`; P6-N3b), and plain code after libwebp's C, for other processors, for
//! coefficients that no picture has (`MbInfo::wide`), and as the reference that
//! [`checks`] compares the first with.
//!
//! VP8 defines reconstruction exactly, so the pixels are the crate's own
//! whole-frame decode's (`reference_rgb`, kept for the engine's tests) and
//! libwebp's. Unsafe code is there for vector instructions and the engine's rows only (and
//! in `tokens::now`, which does nothing); the engine shares the rows between its threads. [`checks`]
//! holds the tests that need this crate's internals (the engine's tests run them: the
//! crate's own test set needs the dev-dependencies the vendored manifest drops).

#![allow(missing_docs)]

use std::io::Cursor;

mod colour;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
mod edges;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
mod recon;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
mod simd;
mod tokens;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
pub(crate) mod undo;

pub use crate::lossless::{Parts, Spot};
pub use colour::drop_fourth;
use crate::decoder::DecodingError;
use crate::extended::FilteringMethod;
use crate::lossless::LosslessDecoder;
use crate::lossy::common::{
    AC_QUANT, COEFF_PROBS, COEFF_UPDATE_PROBS, DC_QUANT, KEYFRAME_BPRED_MODE_PROBS, ZIGZAG,
};

// -----------------------------------------------------------------------------
// The bool decoder: libwebp's VP8BitReader (src/utils/bit_reader_utils.c,
// bit_reader_inl_utils.h), 64-bit build.

#[derive(Clone)]
struct BoolReader<'a> {
    /// The bits not yet used, `bits + 8` of them meaningful.
    value: u64,
    /// The range less one, 127 to 254.
    range: u32,
    /// Bits in `value` beyond the 8 the next decision needs; below 0: load.
    bits: i32,
    buf: &'a [u8],
    pos: usize,
    /// Set once a load found no byte left (libwebp's `eof_`).
    eof: bool,
}

impl<'a> BoolReader<'a> {
    fn new(buf: &'a [u8]) -> BoolReader<'a> {
        let mut br = BoolReader { value: 0, range: 255 - 1, bits: -8, buf, pos: 0, eof: false };
        br.load_new_bytes();
        br
    }

    #[inline(always)]
    fn load_new_bytes(&mut self) {
        // libwebp reads 8 bytes and keeps 7 while at least 8 are left.
        if let Some(b) = self.buf.get(self.pos..self.pos + 8) {
            let mut word = [0u8; 8];
            word.copy_from_slice(b);
            self.pos += 7;
            self.value = (u64::from_be_bytes(word) >> 8) | (self.value << 56);
            self.bits += 56;
        } else {
            self.load_final_bytes();
        }
    }

    #[cold]
    #[inline(never)]
    fn load_final_bytes(&mut self) {
        if self.pos < self.buf.len() {
            self.bits += 8;
            self.value = u64::from(self.buf[self.pos]) | (self.value << 8);
            self.pos += 1;
        } else if !self.eof {
            self.value <<= 8;
            self.bits += 8;
            self.eof = true;
        } else {
            self.bits = 0;
        }
    }

    /// `VP8GetBit`.
    #[inline(always)]
    fn get_bit(&mut self, prob: u8) -> bool {
        let mut range = self.range;
        if self.bits < 0 {
            self.load_new_bytes();
        }
        let pos = self.bits as u32;
        let split = (range * u32::from(prob)) >> 8;
        let value = (self.value >> pos) as u32;
        let bit = value > split;
        if bit {
            range -= split;
            self.value -= u64::from(split + 1) << pos;
        } else {
            range = split + 1;
        }
        let shift = 7 ^ (31 - range.leading_zeros());
        range <<= shift;
        self.bits -= shift as i32;
        self.range = range - 1;
        bit
    }

    /// `VP8GetSigned`: `v` or `-v`, on an even split.
    #[inline(always)]
    fn get_signed(&mut self, v: i32) -> i32 {
        if self.bits < 0 {
            self.load_new_bytes();
        }
        let pos = self.bits as u32;
        let split = self.range >> 1;
        let value = (self.value >> pos) as u32;
        let mask = (split.wrapping_sub(value) as i32) >> 31;
        self.bits -= 1;
        self.range = self.range.wrapping_add(mask as u32) | 1;
        self.value -= u64::from((split + 1) & mask as u32) << pos;
        (v ^ mask) - mask
    }

    /// `VP8GetValue`: `n` bits, the first the highest.
    fn get_value(&mut self, n: u32) -> u32 {
        let mut v = 0;
        for k in (0..n).rev() {
            v |= u32::from(self.get_bit(0x80)) << k;
        }
        v
    }

    /// `VP8GetSignedValue`.
    fn get_signed_value(&mut self, n: u32) -> i32 {
        let v = self.get_value(n) as i32;
        if self.get_value(1) != 0 {
            -v
        } else {
            v
        }
    }
}

// -----------------------------------------------------------------------------
// Stage one.

/// The loop filter a frame asks for (libwebp's `filter_type_`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filter {
    None,
    Simple,
    Complex,
}

/// Why a VP8 frame can't be decoded: libwebp's words for it (the decode
/// fails as a whole, whatever the reason).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Vp8Error(pub &'static str);

impl std::fmt::Display for Vp8Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

/// What stage two needs of a macroblock.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MbInfo {
    /// The 16 4x4 modes in raster order (VP8's numbers: 0 DC, 1 TM, 2 VE,
    /// 3 HE, 4 LD, 5 RD, 6 VR, 7 VL, 8 HD, 9 HU), or the 16x16 mode in
    /// `modes[0]` (0 DC, 1 TM, 2 V, 3 H).
    pub modes: [u8; 16],
    pub is_i4x4: bool,
    /// 0 DC, 1 TM, 2 V, 3 H.
    pub uv_mode: u8,
    /// libwebp's `non_zero_y_` and `non_zero_uv_`: 2 bits a block, 0 none,
    /// 1 the DC alone, 2 or 3 more.
    pub nz_y: u32,
    pub nz_uv: u32,
    /// libwebp's `VP8FInfo`: `f_limit == 0` is no filtering.
    pub f_limit: u8,
    pub f_ilevel: u8,
    pub f_inner: bool,
    pub hev_thresh: u8,
    /// A coefficient of 2048 or more, which no picture needs: its transforms overflow 16 bits.
    pub wide: bool,
    /// Which of the four quantisers, and whether there are no coefficients.
    segment: u8,
    skip: bool,
}

/// Coefficients a macroblock holds (24 blocks of 16).
pub const MB_COEFFS: usize = 384;

const BANDS: [usize; 17] = [0, 1, 2, 3, 6, 4, 5, 6, 6, 6, 6, 6, 6, 6, 6, 7, 0];

type Proba = [[[[u8; 11]; 3]; 8]; 4];

#[derive(Clone, Copy, Default)]
struct Quant {
    y1: [i32; 2],
    y2: [i32; 2],
    uv: [i32; 2],
}

#[derive(Clone, Copy, Default)]
struct FInfo {
    limit: u8,
    ilevel: u8,
    inner: bool,
    hev: u8,
}

/// Stage one: the frame header, then the macroblock rows in order (`parse_row`), or each of
/// its two halves by itself: a row's modes are read before its coefficients.
pub struct Parser<'a> {
    pub width: u16,
    pub height: u16,
    pub mb_w: usize,
    pub mb_h: usize,
    pub filter: Filter,
    pub modes: Modes<'a>,
    pub tokens: Tokens<'a>,
}

/// The first partition: how each macroblock is predicted.
pub struct Modes<'a> {
    br: BoolReader<'a>,
    update_map: bool,
    seg_probs: [u8; 3],
    use_skip: bool,
    skip_p: u8,
    /// The 4x4 modes along the bottom of the row above (4 a macroblock), and to the left.
    intra_t: Vec<u8>,
    intra_l: [u8; 4],
}

/// The other partitions: the coefficients.
pub struct Tokens<'a> {
    parts: Vec<BoolReader<'a>>,
    filter: Filter,
    proba: Box<Proba>,
    places: Box<tokens::Places>,
    parse: tokens::Parse,
    dqm: [Quant; 4],
    fstrengths: [[FInfo; 2]; 4],
    /// libwebp's `VP8MB` of the row above: (`nz_`, `nz_dc_`), and to the left.
    nz_top: Vec<(u8, u8)>,
    nz_left: (u8, u8),
    mb_y: usize,
}

/// How far a `Parser` has come.
#[derive(Clone)]
pub struct Place {
    /// Of the first partition's reader, then the others'.
    readers: Vec<(u64, u32, i32, usize, bool)>,
    intra_t: Vec<u8>,
    nz_top: Vec<(u8, u8)>,
    mb_y: usize,
}

impl<'a> Parser<'a> {
    /// The frame header (libwebp's `VP8GetHeaders` and `VP8EnterCritical`'s
    /// filter strengths). `data`: the `VP8 ` chunk's payload.
    pub fn new(data: &'a [u8]) -> Result<Parser<'a>, Vp8Error> {
        if data.len() < 4 {
            return Err(Vp8Error("Truncated header."));
        }
        let bits = u32::from(data[0]) | u32::from(data[1]) << 8 | u32::from(data[2]) << 16;
        let key_frame = bits & 1 == 0;
        let profile = (bits >> 1) & 7;
        let show = (bits >> 4) & 1;
        let partition_length = (bits >> 5) as usize;
        if profile > 3 {
            return Err(Vp8Error("Incorrect keyframe parameters."));
        }
        if show == 0 {
            return Err(Vp8Error("Frame not displayable."));
        }
        let mut buf = &data[3..];
        let (mut width, mut height) = (0, 0);
        if key_frame {
            if buf.len() < 7 {
                return Err(Vp8Error("cannot parse picture header"));
            }
            if buf[..3] != [0x9d, 0x01, 0x2a] {
                return Err(Vp8Error("Bad code word"));
            }
            width = (u16::from(buf[4]) << 8 | u16::from(buf[3])) & 0x3fff;
            height = (u16::from(buf[6]) << 8 | u16::from(buf[5])) & 0x3fff;
            buf = &buf[7..];
        }
        if partition_length > buf.len() {
            return Err(Vp8Error("bad partition length"));
        }
        let mut br = BoolReader::new(&buf[..partition_length]);
        buf = &buf[partition_length..];
        if key_frame {
            let _colorspace = br.get_value(1);
            let _clamp_type = br.get_value(1);
        }

        // Segment header (ParseSegmentHeader).
        let use_segment = br.get_value(1) != 0;
        let mut update_map = false;
        let mut absolute_delta = true;
        let mut quantizer = [0i32; 4];
        let mut filter_strength = [0i32; 4];
        let mut seg_probs = [255u8; 3];
        if use_segment {
            update_map = br.get_value(1) != 0;
            if br.get_value(1) != 0 {
                absolute_delta = br.get_value(1) != 0;
                for q in quantizer.iter_mut() {
                    *q = if br.get_value(1) != 0 { br.get_signed_value(7) } else { 0 };
                }
                for f in filter_strength.iter_mut() {
                    *f = if br.get_value(1) != 0 { br.get_signed_value(6) } else { 0 };
                }
            }
            if update_map {
                for p in seg_probs.iter_mut() {
                    *p = if br.get_value(1) != 0 { br.get_value(8) as u8 } else { 255 };
                }
            }
        }
        if br.eof {
            return Err(Vp8Error("cannot parse segment header"));
        }

        // Filter header (ParseFilterHeader).
        let simple = br.get_value(1) != 0;
        let level = br.get_value(6) as i32;
        let sharpness = br.get_value(3) as i32;
        let use_lf_delta = br.get_value(1) != 0;
        let mut ref_lf_delta = [0i32; 4];
        let mut mode_lf_delta = [0i32; 4];
        if use_lf_delta && br.get_value(1) != 0 {
            for d in ref_lf_delta.iter_mut() {
                if br.get_value(1) != 0 {
                    *d = br.get_signed_value(6);
                }
            }
            for d in mode_lf_delta.iter_mut() {
                if br.get_value(1) != 0 {
                    *d = br.get_signed_value(6);
                }
            }
        }
        let filter = if level == 0 {
            Filter::None
        } else if simple {
            Filter::Simple
        } else {
            Filter::Complex
        };
        if br.eof {
            return Err(Vp8Error("cannot parse filter header"));
        }

        // Partitions (ParsePartitions).
        let num_parts = 1usize << br.get_value(2);
        let last = num_parts - 1;
        if buf.len() < 3 * last {
            return Err(Vp8Error("cannot parse partitions"));
        }
        let mut part_start = 3 * last;
        let mut size_left = buf.len() - 3 * last;
        let mut parts = Vec::with_capacity(num_parts);
        for p in 0..last {
            let sz = &buf[3 * p..3 * p + 3];
            let psize = (usize::from(sz[0]) | usize::from(sz[1]) << 8 | usize::from(sz[2]) << 16).min(size_left);
            parts.push(BoolReader::new(&buf[part_start..part_start + psize]));
            part_start += psize;
            size_left -= psize;
        }
        parts.push(BoolReader::new(&buf[part_start..]));
        if part_start >= buf.len() {
            return Err(Vp8Error("cannot parse partitions"));
        }

        // Quantisers (VP8ParseQuant).
        let base_q0 = br.get_value(7) as i32;
        let mut opt4 = || if br.get_value(1) != 0 { br.get_signed_value(4) } else { 0 };
        let dqy1_dc = opt4();
        let dqy2_dc = opt4();
        let dqy2_ac = opt4();
        let dquv_dc = opt4();
        let dquv_ac = opt4();
        let clip = |v: i32, m: i32| v.clamp(0, m) as usize;
        let mut dqm = [Quant::default(); 4];
        for i in 0..4 {
            let q = if use_segment {
                quantizer[i] + if absolute_delta { 0 } else { base_q0 }
            } else if i > 0 {
                dqm[i] = dqm[0];
                continue;
            } else {
                base_q0
            };
            let m = &mut dqm[i];
            m.y1 = [i32::from(DC_QUANT[clip(q + dqy1_dc, 127)]), i32::from(AC_QUANT[clip(q, 127)])];
            m.y2 = [
                i32::from(DC_QUANT[clip(q + dqy2_dc, 127)]) * 2,
                ((i32::from(AC_QUANT[clip(q + dqy2_ac, 127)]) * 101581) >> 16).max(8),
            ];
            m.uv = [i32::from(DC_QUANT[clip(q + dquv_dc, 117)]), i32::from(AC_QUANT[clip(q + dquv_ac, 127)])];
        }

        if !key_frame {
            return Err(Vp8Error("Not a key frame."));
        }
        let _update_proba = br.get_value(1);

        // Token probabilities (VP8ParseProba).
        let mut proba: Box<Proba> = Box::new([[[[0; 11]; 3]; 8]; 4]);
        for t in 0..4 {
            for b in 0..8 {
                for c in 0..3 {
                    for p in 0..11 {
                        proba[t][b][c][p] = if br.get_bit(COEFF_UPDATE_PROBS[t][b][c][p]) {
                            br.get_value(8) as u8
                        } else {
                            COEFF_PROBS[t][b][c][p]
                        };
                    }
                }
            }
        }
        let use_skip = br.get_value(1) != 0;
        let skip_p = if use_skip { br.get_value(8) as u8 } else { 0 };

        // Filter strengths (PrecomputeFilterStrengths).
        let mut fstrengths = [[FInfo::default(); 2]; 4];
        if filter != Filter::None {
            for s in 0..4 {
                let base_level = if use_segment {
                    filter_strength[s] + if absolute_delta { 0 } else { level }
                } else {
                    level
                };
                for i4x4 in 0..2 {
                    let info = &mut fstrengths[s][i4x4];
                    let mut level = base_level;
                    if use_lf_delta {
                        level += ref_lf_delta[0];
                        if i4x4 == 1 {
                            level += mode_lf_delta[0];
                        }
                    }
                    let level = level.clamp(0, 63);
                    if level > 0 {
                        let mut ilevel = level;
                        if sharpness > 0 {
                            ilevel >>= if sharpness > 4 { 2 } else { 1 };
                            ilevel = ilevel.min(9 - sharpness);
                        }
                        let ilevel = ilevel.max(1);
                        info.ilevel = ilevel as u8;
                        info.limit = (2 * level + ilevel) as u8;
                        info.hev = if level >= 40 {
                            2
                        } else if level >= 15 {
                            1
                        } else {
                            0
                        };
                    } else {
                        info.limit = 0;
                    }
                    info.inner = i4x4 == 1;
                }
            }
        }

        let mb_w = usize::from(width).div_ceil(16);
        let mb_h = usize::from(height).div_ceil(16);
        Ok(Parser {
            width,
            height,
            mb_w,
            mb_h,
            filter,
            modes: Modes { br, update_map, seg_probs, use_skip, skip_p, intra_t: vec![0; 4 * mb_w], intra_l: [0; 4] },
            tokens: Tokens {
                parts,
                filter,
                places: tokens::places(&proba),
                parse: tokens::parser(),
                proba,
                dqm,
                fstrengths,
                nz_top: vec![(0, 0); mb_w],
                nz_left: (0, 0),
                mb_y: 0,
            },
        })
    }

    /// How far it has come: all that its next rows need of those before.
    pub fn place(&self) -> Place {
        let at = |r: &BoolReader| (r.value, r.range, r.bits, r.pos, r.eof);
        let readers = std::iter::once(&self.modes.br).chain(&self.tokens.parts).map(at).collect();
        Place { readers, intra_t: self.modes.intra_t.clone(), nz_top: self.tokens.nz_top.clone(), mb_y: self.tokens.mb_y }
    }

    /// Go on from a place that another parser of the same data stood at.
    pub fn go_to(&mut self, to: &Place) {
        for (r, &at) in std::iter::once(&mut self.modes.br).chain(&mut self.tokens.parts).zip(&to.readers) {
            (r.value, r.range, r.bits, r.pos, r.eof) = at;
        }
        (self.modes.intra_t, self.tokens.nz_top) = (to.intra_t.clone(), to.nz_top.clone());
        self.tokens.mb_y = to.mb_y;
    }

    /// The next macroblock row (libwebp's `ParseFrame` for one row): its
    /// modes into `mbs` (`mb_w` long), its coefficients into `coeffs`
    /// (`mb_w * MB_COEFFS`), which must hold zeros where they are written:
    /// a block whose `nz` code is 0 is left as it was. An error when a
    /// partition's data runs out (the frame can't be decoded).
    pub fn parse_row(&mut self, mbs: &mut [MbInfo], coeffs: &mut [i16]) -> Result<(), Vp8Error> {
        let mbs = &mut mbs[..self.mb_w];
        self.modes.row(mbs)?;
        for (x, (mb, dst)) in mbs.iter_mut().zip(coeffs.as_chunks_mut().0).enumerate() {
            self.tokens.mb(x, mb, dst)?;
        }
        Ok(())
    }
}

impl Tokens<'_> {
    /// Macroblock `x` of the next row (they come in order): its coefficients into `dst`, and
    /// what they say into `mb`, which has its modes. Else as `Parser::parse_row`.
    #[inline]
    pub fn mb(&mut self, x: usize, mb: &mut MbInfo, dst: &mut [i16; MB_COEFFS]) -> Result<(), Vp8Error> {
        if x == 0 {
            // VP8InitScanline.
            self.nz_left = (0, 0);
        }
        let p = self.mb_y & (self.parts.len() - 1);
        let token_br = &mut self.parts[p];
        let segment = usize::from(mb.segment);
        let top = &mut self.nz_top[x];
        let left = &mut self.nz_left;
        let skip = if !mb.skip {
            let q = &self.dqm[segment];
            (mb.nz_y, mb.nz_uv, mb.wide) = if tokens::may(token_br) {
                (self.parse)(token_br, &self.places, q, mb.is_i4x4, top, left, dst)
            } else {
                let (nz_y, nz_uv) = parse_residuals(token_br, &self.proba, q, mb.is_i4x4, top, left, dst);
                (nz_y, nz_uv, dst.iter().any(|c| c.unsigned_abs() >= 2048))
            };
            mb.nz_y | mb.nz_uv == 0
        } else {
            left.0 = 0;
            top.0 = 0;
            if !mb.is_i4x4 {
                left.1 = 0;
                top.1 = 0;
            }
            true
        };
        if self.filter != Filter::None {
            let f = self.fstrengths[segment][usize::from(mb.is_i4x4)];
            mb.f_limit = f.limit;
            mb.f_ilevel = f.ilevel;
            mb.hev_thresh = f.hev;
            mb.f_inner = f.inner || !skip;
        }
        if token_br.eof {
            return Err(Vp8Error("Premature end-of-file encountered."));
        }
        if x + 1 == self.nz_top.len() {
            self.mb_y += 1;
        }
        Ok(())
    }
}

impl Modes<'_> {
    /// The next macroblock row's modes. (`mb_w` of them.)
    pub fn row(&mut self, mbs: &mut [MbInfo]) -> Result<(), Vp8Error> {
        self.intra_l = [0; 4];
        for (x, mb) in mbs.iter_mut().enumerate() {
            self.intra_mode(x, mb);
        }
        if self.br.eof {
            return Err(Vp8Error("Premature end-of-partition0 encountered."));
        }
        Ok(())
    }

    /// `ParseIntraMode`.
    fn intra_mode(&mut self, x: usize, mb: &mut MbInfo) {
        let br = &mut self.br;
        let segment = if self.update_map {
            if !br.get_bit(self.seg_probs[0]) {
                u8::from(br.get_bit(self.seg_probs[1]))
            } else {
                u8::from(br.get_bit(self.seg_probs[2])) + 2
            }
        } else {
            0
        };
        let skip = self.use_skip && br.get_bit(self.skip_p);
        *mb = MbInfo { segment, skip, ..MbInfo::default() };
        mb.is_i4x4 = !br.get_bit(145);
        let top = &mut self.intra_t[4 * x..4 * x + 4];
        let left = &mut self.intra_l;
        if !mb.is_i4x4 {
            let ymode = if br.get_bit(156) {
                if br.get_bit(128) {
                    1 // TM
                } else {
                    3 // H
                }
            } else if br.get_bit(163) {
                2 // V
            } else {
                0 // DC
            };
            mb.modes[0] = ymode;
            top.fill(ymode);
            left.fill(ymode);
        } else {
            for y in 0..4 {
                let mut ymode = left[y];
                for x in 0..4 {
                    let prob = &KEYFRAME_BPRED_MODE_PROBS[usize::from(top[x])][usize::from(ymode)];
                    ymode = if !br.get_bit(prob[0]) {
                        0 // DC
                    } else if !br.get_bit(prob[1]) {
                        1 // TM
                    } else if !br.get_bit(prob[2]) {
                        2 // VE
                    } else if !br.get_bit(prob[3]) {
                        if !br.get_bit(prob[4]) {
                            3 // HE
                        } else if !br.get_bit(prob[5]) {
                            5 // RD
                        } else {
                            6 // VR
                        }
                    } else if !br.get_bit(prob[6]) {
                        4 // LD
                    } else if !br.get_bit(prob[7]) {
                        7 // VL
                    } else if !br.get_bit(prob[8]) {
                        8 // HD
                    } else {
                        9 // HU
                    };
                    top[x] = ymode;
                }
                mb.modes[4 * y..4 * y + 4].copy_from_slice(top);
                left[y] = ymode;
            }
        }
        mb.uv_mode = if !br.get_bit(142) {
            0 // DC
        } else if !br.get_bit(114) {
            2 // V
        } else if br.get_bit(183) {
            1 // TM
        } else {
            3 // H
        };
    }
}

/// `GetLargeValue`.
#[inline(always)]
fn large_value(br: &mut BoolReader, p: &[u8; 11]) -> i32 {
    if !br.get_bit(p[3]) {
        if !br.get_bit(p[4]) {
            2
        } else {
            3 + i32::from(br.get_bit(p[5]))
        }
    } else if !br.get_bit(p[6]) {
        if !br.get_bit(p[7]) {
            5 + i32::from(br.get_bit(159))
        } else {
            let v = 7 + 2 * i32::from(br.get_bit(165));
            v + i32::from(br.get_bit(145))
        }
    } else {
        const CAT3456: [&[u8]; 4] = [
            &[173, 148, 140],
            &[176, 155, 140, 135],
            &[180, 157, 141, 134, 130],
            &[254, 254, 243, 230, 196, 177, 153, 140, 133, 130, 129],
        ];
        let bit1 = usize::from(br.get_bit(p[8]));
        let bit0 = usize::from(br.get_bit(p[9 + bit1]));
        let cat = 2 * bit1 + bit0;
        let mut v = 0;
        for &t in CAT3456[cat] {
            v += v + i32::from(br.get_bit(t));
        }
        v + 3 + (8 << cat)
    }
}

/// `GetCoeffsFast`: the block's coefficients from position `n`, dequantised
/// (stored as libwebp's `int16_t`). Gives the position after the last one read.
#[inline(always)]
fn get_coeffs(br: &mut BoolReader, prob: &[[[u8; 11]; 3]; 8], ctx: usize, dq: [i32; 2], mut n: usize, out: &mut [i16]) -> usize {
    let mut p = &prob[BANDS[n]][ctx];
    while n < 16 {
        if !br.get_bit(p[0]) {
            return n;
        }
        while !br.get_bit(p[1]) {
            n += 1;
            if n == 16 {
                return 16;
            }
            p = &prob[BANDS[n]][0];
        }
        let p_ctx = &prob[BANDS[n + 1]];
        let v = if !br.get_bit(p[2]) {
            p = &p_ctx[1];
            1
        } else {
            let v = large_value(br, p);
            p = &p_ctx[2];
            v
        };
        out[usize::from(ZIGZAG[n])] = (br.get_signed(v) * dq[usize::from(n > 0)]) as i16;
        n += 1;
    }
    16
}

#[inline(always)]
fn nz_code_bits(nz_coeffs: u32, nz: usize, dc_nz: bool) -> u32 {
    (nz_coeffs << 2)
        | if nz > 3 {
            3
        } else if nz > 1 {
            2
        } else {
            u32::from(dc_nz)
        }
}

/// libwebp's `TransformWHT_C`.
fn transform_wht(input: &[i16; 16], out: &mut [[i16; 16]]) {
    let mut tmp = [0i32; 16];
    for i in 0..4 {
        let a0 = i32::from(input[i]) + i32::from(input[12 + i]);
        let a1 = i32::from(input[4 + i]) + i32::from(input[8 + i]);
        let a2 = i32::from(input[4 + i]) - i32::from(input[8 + i]);
        let a3 = i32::from(input[i]) - i32::from(input[12 + i]);
        tmp[i] = a0 + a1;
        tmp[8 + i] = a0 - a1;
        tmp[4 + i] = a3 + a2;
        tmp[12 + i] = a3 - a2;
    }
    for i in 0..4 {
        let dc = tmp[i * 4] + 3;
        let a0 = dc + tmp[3 + i * 4];
        let a1 = tmp[1 + i * 4] + tmp[2 + i * 4];
        let a2 = tmp[1 + i * 4] - tmp[2 + i * 4];
        let a3 = dc - tmp[3 + i * 4];
        let o = 4 * i;
        out[o][0] = ((a0 + a1) >> 3) as i16;
        out[o + 1][0] = ((a3 + a2) >> 3) as i16;
        out[o + 2][0] = ((a0 - a1) >> 3) as i16;
        out[o + 3][0] = ((a3 - a2) >> 3) as i16;
    }
}

/// `ParseResiduals`: gives (`non_zero_y`, `non_zero_uv`).
fn parse_residuals(
    br: &mut BoolReader,
    proba: &Proba,
    q: &Quant,
    is_i4x4: bool,
    top: &mut (u8, u8),
    left: &mut (u8, u8),
    dst: &mut [i16; MB_COEFFS],
) -> (u32, u32) {
    let (first, ac) = if !is_i4x4 {
        let mut dc = [0i16; 16];
        let ctx = usize::from(top.1 + left.1);
        let nz = get_coeffs(br, &proba[1], ctx, q.y2, 0, &mut dc);
        let v = u8::from(nz > 0);
        top.1 = v;
        left.1 = v;
        if nz > 1 {
            transform_wht(&dc, dst.as_chunks_mut().0);
        } else {
            let dc0 = ((i32::from(dc[0]) + 3) >> 3) as i16;
            for i in 0..16 {
                dst[16 * i] = dc0;
            }
        }
        (1, &proba[0])
    } else {
        (0, &proba[3])
    };

    let mut non_zero_y = 0u32;
    let mut tnz: u8 = top.0 & 0x0f;
    let mut lnz: u8 = left.0 & 0x0f;
    for y in 0..4 {
        let mut l = lnz & 1;
        let mut nz_coeffs = 0u32;
        for x in 0..4 {
            let ctx = usize::from(l + (tnz & 1));
            let blk = &mut dst[(4 * y + x) * 16..(4 * y + x) * 16 + 16];
            let nz = get_coeffs(br, ac, ctx, q.y1, first, blk);
            l = u8::from(nz > first);
            tnz = (tnz >> 1) | (l << 7);
            nz_coeffs = nz_code_bits(nz_coeffs, nz, blk[0] != 0);
        }
        tnz >>= 4;
        lnz = (lnz >> 1) | (l << 7);
        non_zero_y = (non_zero_y << 8) | nz_coeffs;
    }
    let mut out_t_nz = u32::from(tnz);
    let mut out_l_nz = u32::from(lnz >> 4);

    let mut non_zero_uv = 0u32;
    for ch in [0usize, 2] {
        let mut nz_coeffs = 0u32;
        let mut tnz: u8 = top.0 >> (4 + ch);
        let mut lnz: u8 = left.0 >> (4 + ch);
        for y in 0..2 {
            let mut l = lnz & 1;
            for x in 0..2 {
                let ctx = usize::from(l + (tnz & 1));
                let b = 16 + 2 * ch + 2 * y + x;
                let blk = &mut dst[b * 16..b * 16 + 16];
                let nz = get_coeffs(br, &proba[2], ctx, q.uv, 0, blk);
                l = u8::from(nz > 0);
                tnz = (tnz >> 1) | (l << 3);
                nz_coeffs = nz_code_bits(nz_coeffs, nz, blk[0] != 0);
            }
            tnz >>= 2;
            lnz = (lnz >> 1) | (l << 5);
        }
        non_zero_uv |= nz_coeffs << (4 * ch);
        out_t_nz |= (u32::from(tnz) << 4) << ch;
        out_l_nz |= (u32::from(lnz) & 0xf0) << ch;
    }
    top.0 = out_t_nz as u8;
    left.0 = out_l_nz as u8;
    (non_zero_y, non_zero_uv)
}

// -----------------------------------------------------------------------------
// Stage two: reconstruction (libwebp's ReconstructRow and src/dsp/dec.c).

const BPS: usize = 32;
const Y_OFF: usize = BPS + 8;
const U_OFF: usize = Y_OFF + BPS * 16 + BPS;
const V_OFF: usize = U_OFF + 16;
const YUV_SIZE: usize = BPS * 17 + BPS * 9;

/// A worker's reconstruction buffer for one macroblock row (libwebp's
/// `yuv_b_`): the macroblock with its unfiltered top and left samples.
pub struct Recon {
    ws: Box<[u8; YUV_SIZE]>,
    mb_w: usize,
}

/// The unfiltered bottom rows of the macroblock above (libwebp's
/// `VP8TopSamples`): its 16 luma samples followed by the 4 of the next
/// macroblock (fewer on the right edge), and its 8 + 8 chroma samples.
pub struct Above<'a> {
    pub y: &'a [u8],
    pub u: &'a [u8],
    pub v: &'a [u8],
}

#[inline(always)]
fn clip8(v: i32) -> u8 {
    if v & !0xff == 0 {
        v as u8
    } else if v < 0 {
        0
    } else {
        255
    }
}

#[inline(always)]
fn mul1(a: i32) -> i32 {
    ((a * 20091) >> 16) + a
}

#[inline(always)]
fn mul2(a: i32) -> i32 {
    (a * 35468) >> 16
}

/// `TransformOne_C`: adds the inverse DCT of `src` to the 4x4 at `at`.
#[inline(always)]
fn transform_one(src: &[i16], ws: &mut [u8; YUV_SIZE], at: usize) {
    let src: &[i16; 16] = src.try_into().unwrap();
    let mut c = [0i32; 16];
    for i in 0..4 {
        let (s0, s4, s8, s12) = (i32::from(src[i]), i32::from(src[4 + i]), i32::from(src[8 + i]), i32::from(src[12 + i]));
        let a = s0 + s8;
        let b = s0 - s8;
        let cc = mul2(s4) - mul1(s12);
        let d = mul1(s4) + mul2(s12);
        c[4 * i] = a + d;
        c[4 * i + 1] = b + cc;
        c[4 * i + 2] = b - cc;
        c[4 * i + 3] = a - d;
    }
    for i in 0..4 {
        let dc = c[i] + 4;
        let a = dc + c[8 + i];
        let b = dc - c[8 + i];
        let cc = mul2(c[4 + i]) - mul1(c[12 + i]);
        let d = mul1(c[4 + i]) + mul2(c[12 + i]);
        let row = &mut ws[at + i * BPS..at + i * BPS + 4];
        row[0] = clip8(i32::from(row[0]) + ((a + d) >> 3));
        row[1] = clip8(i32::from(row[1]) + ((b + cc) >> 3));
        row[2] = clip8(i32::from(row[2]) + ((b - cc) >> 3));
        row[3] = clip8(i32::from(row[3]) + ((a - d) >> 3));
    }
}

/// `TransformDC_C`.
#[inline(always)]
fn transform_dc(dc: i16, ws: &mut [u8; YUV_SIZE], at: usize) {
    let v = (i32::from(dc) + 4) >> 3;
    for j in 0..4 {
        for p in &mut ws[at + j * BPS..at + j * BPS + 4] {
            *p = clip8(i32::from(*p) + v);
        }
    }
}

/// One block by its `nz` code (libwebp's `DoTransform`; its AC3 shortcut
/// gives the full transform's result), then the coefficients it used are
/// zeroed again for the next row.
#[inline(always)]
fn do_transform(code: u32, src: &mut [i16], ws: &mut [u8; YUV_SIZE], at: usize) {
    match code {
        0 => {}
        1 => {
            transform_dc(src[0], ws, at);
            src[0] = 0;
        }
        _ => {
            transform_one(src, ws, at);
            src.fill(0);
        }
    }
}

#[inline(always)]
fn avg3(a: u8, b: u8, c: u8) -> u8 {
    ((u32::from(a) + 2 * u32::from(b) + u32::from(c) + 2) >> 2) as u8
}

#[inline(always)]
fn avg2(a: u8, b: u8) -> u8 {
    ((u32::from(a) + u32::from(b) + 1) >> 1) as u8
}

fn true_motion(ws: &mut [u8; YUV_SIZE], at: usize, size: usize) {
    let tl = i32::from(ws[at - BPS - 1]);
    for y in 0..size {
        let l = i32::from(ws[at + y * BPS - 1]) - tl;
        for x in 0..size {
            ws[at + y * BPS + x] = clip8(i32::from(ws[at - BPS + x]) + l);
        }
    }
}

fn vertical(ws: &mut [u8; YUV_SIZE], at: usize, size: usize) {
    for y in 0..size {
        ws.copy_within(at - BPS..at - BPS + size, at + y * BPS);
    }
}

fn horizontal(ws: &mut [u8; YUV_SIZE], at: usize, size: usize) {
    for y in 0..size {
        let l = ws[at + y * BPS - 1];
        ws[at + y * BPS..at + y * BPS + size].fill(l);
    }
}

/// DC with whichever of the top and left samples there are (libwebp's
/// `DC16`, `DC16NoTop`, `DC16NoLeft`, `DC16NoTopLeft` and the `DC8uv` ones).
fn dc_pred(ws: &mut [u8; YUV_SIZE], at: usize, size: usize, top: bool, left: bool) {
    let shift = if size == 16 { 4 } else { 3 };
    let mut sum = 0u32;
    if top {
        sum += ws[at - BPS..at - BPS + size].iter().map(|&v| u32::from(v)).sum::<u32>();
    }
    if left {
        sum += (0..size).map(|y| u32::from(ws[at + y * BPS - 1])).sum::<u32>();
    }
    let dc = match (top, left) {
        (true, true) => (sum + size as u32) >> (shift + 1),
        (false, false) => 0x80,
        _ => (sum + (size as u32 >> 1)) >> shift,
    } as u8;
    for y in 0..size {
        ws[at + y * BPS..at + y * BPS + size].fill(dc);
    }
}

/// A 16x16 or 8x8 prediction (`CheckMode`: DC by the edges).
fn predict_block(ws: &mut [u8; YUV_SIZE], at: usize, size: usize, mode: u8, mb_x: usize, mb_y: usize) {
    match mode {
        0 => dc_pred(ws, at, size, mb_y > 0, mb_x > 0),
        1 => true_motion(ws, at, size),
        2 => vertical(ws, at, size),
        _ => horizontal(ws, at, size),
    }
}

/// A 4x4 prediction (libwebp's `VP8PredLuma4`, by VP8's mode numbers).
fn predict4(ws: &mut [u8; YUV_SIZE], at: usize, mode: u8) {
    let t = |ws: &[u8; YUV_SIZE], i: usize| ws[at - BPS + i];
    let l = |ws: &[u8; YUV_SIZE], j: usize| ws[at + j * BPS - 1];
    let x = ws[at - BPS - 1];
    let (a, b, c, d) = (t(ws, 0), t(ws, 1), t(ws, 2), t(ws, 3));
    let (e, f, g, h) = (t(ws, 4), t(ws, 5), t(ws, 6), t(ws, 7));
    let (i, j, k, ll) = (l(ws, 0), l(ws, 1), l(ws, 2), l(ws, 3));
    let mut out = [[0u8; 4]; 4]; // [y][x]
    match mode {
        0 => {
            let mut dc = 4u32;
            for n in 0..4 {
                dc += u32::from(t(ws, n)) + u32::from(l(ws, n));
            }
            out = [[(dc >> 3) as u8; 4]; 4];
        }
        1 => {
            for (y, row) in out.iter_mut().enumerate() {
                let lv = i32::from(l(ws, y)) - i32::from(x);
                for (xx, o) in row.iter_mut().enumerate() {
                    *o = clip8(i32::from(t(ws, xx)) + lv);
                }
            }
        }
        2 => {
            let vals = [avg3(x, a, b), avg3(a, b, c), avg3(b, c, d), avg3(c, d, e)];
            out = [vals; 4];
        }
        3 => {
            out[0] = [avg3(x, i, j); 4];
            out[1] = [avg3(i, j, k); 4];
            out[2] = [avg3(j, k, ll); 4];
            out[3] = [avg3(k, ll, ll); 4];
        }
        4 => {
            // LD
            out[0][0] = avg3(a, b, c);
            let v = avg3(b, c, d);
            out[0][1] = v;
            out[1][0] = v;
            let v = avg3(c, d, e);
            out[0][2] = v;
            out[1][1] = v;
            out[2][0] = v;
            let v = avg3(d, e, f);
            out[0][3] = v;
            out[1][2] = v;
            out[2][1] = v;
            out[3][0] = v;
            let v = avg3(e, f, g);
            out[1][3] = v;
            out[2][2] = v;
            out[3][1] = v;
            let v = avg3(f, g, h);
            out[2][3] = v;
            out[3][2] = v;
            out[3][3] = avg3(g, h, h);
        }
        5 => {
            // RD
            out[3][0] = avg3(j, k, ll);
            let v = avg3(i, j, k);
            out[3][1] = v;
            out[2][0] = v;
            let v = avg3(x, i, j);
            out[3][2] = v;
            out[2][1] = v;
            out[1][0] = v;
            let v = avg3(a, x, i);
            out[3][3] = v;
            out[2][2] = v;
            out[1][1] = v;
            out[0][0] = v;
            let v = avg3(b, a, x);
            out[2][3] = v;
            out[1][2] = v;
            out[0][1] = v;
            let v = avg3(c, b, a);
            out[1][3] = v;
            out[0][2] = v;
            out[0][3] = avg3(d, c, b);
        }
        6 => {
            // VR
            let v = avg2(x, a);
            out[0][0] = v;
            out[2][1] = v;
            let v = avg2(a, b);
            out[0][1] = v;
            out[2][2] = v;
            let v = avg2(b, c);
            out[0][2] = v;
            out[2][3] = v;
            out[0][3] = avg2(c, d);
            out[3][0] = avg3(k, j, i);
            out[2][0] = avg3(j, i, x);
            let v = avg3(i, x, a);
            out[1][0] = v;
            out[3][1] = v;
            let v = avg3(x, a, b);
            out[1][1] = v;
            out[3][2] = v;
            let v = avg3(a, b, c);
            out[1][2] = v;
            out[3][3] = v;
            out[1][3] = avg3(b, c, d);
        }
        7 => {
            // VL
            out[0][0] = avg2(a, b);
            let v = avg2(b, c);
            out[0][1] = v;
            out[2][0] = v;
            let v = avg2(c, d);
            out[0][2] = v;
            out[2][1] = v;
            let v = avg2(d, e);
            out[0][3] = v;
            out[2][2] = v;
            out[1][0] = avg3(a, b, c);
            let v = avg3(b, c, d);
            out[1][1] = v;
            out[3][0] = v;
            let v = avg3(c, d, e);
            out[1][2] = v;
            out[3][1] = v;
            let v = avg3(d, e, f);
            out[1][3] = v;
            out[3][2] = v;
            out[2][3] = avg3(e, f, g);
            out[3][3] = avg3(f, g, h);
        }
        8 => {
            // HD
            let v = avg2(i, x);
            out[0][0] = v;
            out[1][2] = v;
            let v = avg2(j, i);
            out[1][0] = v;
            out[2][2] = v;
            let v = avg2(k, j);
            out[2][0] = v;
            out[3][2] = v;
            out[3][0] = avg2(ll, k);
            out[0][3] = avg3(a, b, c);
            out[0][2] = avg3(x, a, b);
            let v = avg3(i, x, a);
            out[0][1] = v;
            out[1][3] = v;
            let v = avg3(j, i, x);
            out[1][1] = v;
            out[2][3] = v;
            let v = avg3(k, j, i);
            out[2][1] = v;
            out[3][3] = v;
            out[3][1] = avg3(ll, k, j);
        }
        _ => {
            // HU
            out[0][0] = avg2(i, j);
            let v = avg2(j, k);
            out[0][2] = v;
            out[1][0] = v;
            let v = avg2(k, ll);
            out[1][2] = v;
            out[2][0] = v;
            out[0][1] = avg3(i, j, k);
            let v = avg3(j, k, ll);
            out[0][3] = v;
            out[1][1] = v;
            let v = avg3(k, ll, ll);
            out[1][3] = v;
            out[2][1] = v;
            out[2][2] = ll;
            out[2][3] = ll;
            out[3] = [ll; 4];
        }
    }
    for (y, row) in out.iter().enumerate() {
        ws[at + y * BPS..at + y * BPS + 4].copy_from_slice(row);
    }
}

impl Recon {
    pub fn new(mb_w: usize) -> Recon {
        Recon { ws: Box::new([0; YUV_SIZE]), mb_w }
    }

    /// Before the first macroblock of row `mb_y` ("Initialize left-most block").
    pub fn begin_row(&mut self, mb_y: usize) {
        let ws = &mut self.ws;
        for j in 0..16 {
            ws[Y_OFF + j * BPS - 1] = 129;
        }
        for j in 0..8 {
            ws[U_OFF + j * BPS - 1] = 129;
            ws[V_OFF + j * BPS - 1] = 129;
        }
        if mb_y > 0 {
            ws[Y_OFF - 1 - BPS] = 129;
            ws[U_OFF - 1 - BPS] = 129;
            ws[V_OFF - 1 - BPS] = 129;
        } else {
            ws[Y_OFF - BPS - 1..Y_OFF - BPS - 1 + 21].fill(127);
            ws[U_OFF - BPS - 1..U_OFF - BPS - 1 + 9].fill(127);
            ws[V_OFF - BPS - 1..V_OFF - BPS - 1 + 9].fill(127);
        }
    }

    /// Reconstructs macroblock (`mb_x`, `mb_y`) of the row begun last; its
    /// coefficients are zeroed as they are used. `above`: None in the top row.
    pub fn mb(&mut self, mb_x: usize, mb_y: usize, info: &MbInfo, coeffs: &mut [i16], above: Option<Above>) {
        let coeffs: &mut [i16; MB_COEFFS] = coeffs.try_into().unwrap();
        self.beside(mb_x, above.as_ref());
        #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
        if !info.wide {
            recon::mb(&mut self.ws, self.mb_w, mb_x, mb_y, info, coeffs, above.as_ref());
            return;
        }
        self.mb_plain(mb_x, mb_y, info, coeffs, above);
    }

    /// The samples left of and above macroblock `mb_x`.
    #[inline(always)]
    fn beside(&mut self, mb_x: usize, above: Option<&Above>) {
        let ws = &mut self.ws;
        if mb_x > 0 {
            // Rotate in the left samples (and the top-left one).
            for j in 0..17 {
                let r = Y_OFF + j * BPS - BPS;
                ws.copy_within(r + 12..r + 16, r - 4);
            }
            for j in 0..9 {
                let r = U_OFF + j * BPS - BPS;
                ws.copy_within(r + 4..r + 8, r - 4);
                let r = V_OFF + j * BPS - BPS;
                ws.copy_within(r + 4..r + 8, r - 4);
            }
        }
        if let Some(a) = above {
            ws[Y_OFF - BPS..Y_OFF - BPS + 16].copy_from_slice(&a.y[..16]);
            ws[U_OFF - BPS..U_OFF - BPS + 8].copy_from_slice(&a.u[..8]);
            ws[V_OFF - BPS..V_OFF - BPS + 8].copy_from_slice(&a.v[..8]);
        }
    }

    /// `mb` as libwebp's C does it, when `beside` is done.
    fn mb_plain(&mut self, mb_x: usize, mb_y: usize, info: &MbInfo, coeffs: &mut [i16; MB_COEFFS], above: Option<Above>) {
        let ws = &mut self.ws;
        let mut bits = info.nz_y;
        if info.is_i4x4 {
            let tr = Y_OFF - BPS + 16;
            if let Some(a) = &above {
                if mb_x + 1 >= self.mb_w {
                    ws[tr..tr + 4].fill(a.y[15]);
                } else {
                    ws[tr..tr + 4].copy_from_slice(&a.y[16..20]);
                }
            }
            for r in [4, 8, 12] {
                ws.copy_within(tr..tr + 4, tr + r * BPS);
            }
            for n in 0..16 {
                let at = Y_OFF + (n & 3) * 4 + (n >> 2) * 4 * BPS;
                predict4(ws, at, info.modes[n]);
                do_transform(bits >> 30, &mut coeffs[n * 16..n * 16 + 16], ws, at);
                bits <<= 2;
            }
        } else {
            predict_block(ws, Y_OFF, 16, info.modes[0], mb_x, mb_y);
            if bits != 0 {
                for n in 0..16 {
                    let at = Y_OFF + (n & 3) * 4 + (n >> 2) * 4 * BPS;
                    do_transform(bits >> 30, &mut coeffs[n * 16..n * 16 + 16], ws, at);
                    bits <<= 2;
                }
            }
        }
        predict_block(ws, U_OFF, 8, info.uv_mode, mb_x, mb_y);
        predict_block(ws, V_OFF, 8, info.uv_mode, mb_x, mb_y);
        for (plane, off, first) in [(info.nz_uv & 0xff, U_OFF, 16), ((info.nz_uv >> 8) & 0xff, V_OFF, 20)] {
            if plane != 0 {
                // libwebp's DoUVTransform: the full transform for every block
                // when any has more than its DC, else the DC ones.
                let full = plane & 0xaa != 0;
                for k in 0..4 {
                    let at = off + (k & 1) * 4 + (k >> 1) * 4 * BPS;
                    let src = &mut coeffs[(first + k) * 16..(first + k) * 16 + 16];
                    let code = (plane >> (6 - 2 * k)) & 3;
                    if full {
                        transform_one(src, ws, at);
                        if code != 0 {
                            src.fill(0);
                        }
                    } else if src[0] != 0 {
                        transform_dc(src[0], ws, at);
                        src[0] = 0;
                    }
                }
            }
        }
    }

    /// Row `j` (0..16) of the reconstructed luma.
    pub fn y_row(&self, j: usize) -> &[u8] {
        &self.ws[Y_OFF + j * BPS..Y_OFF + j * BPS + 16]
    }

    /// Row `j` (0..8) of the reconstructed U and V.
    pub fn uv_rows(&self, j: usize) -> (&[u8], &[u8]) {
        (&self.ws[U_OFF + j * BPS..U_OFF + j * BPS + 8], &self.ws[V_OFF + j * BPS..V_OFF + j * BPS + 8])
    }

    /// The macroblock through the loop filter, into the caller's rows. `above`: the
    /// one above it there, of no meaning if `mb_y` is 0.
    ///
    /// # Safety
    /// At `to` are 16 rows of 16 pixels, and 8 of 8 twice, with 4 more to their left if `mb_x` > 0;
    /// at `above`, if `mb_y` > 0, as many. Of these the macroblock and the 4 columns left of it, and
    /// of the one above the last 4 rows, are nobody else's meanwhile.
    #[allow(unsafe_code)]
    #[inline]
    pub unsafe fn finish(&self, info: &MbInfo, filter: Filter, mb_x: usize, mb_y: usize, to: Pixels, above: Pixels) {
        #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
        unsafe {
            edges::finish(&self.ws, info, filter, mb_x, mb_y, to, above)
        }
        #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
        unsafe {
            self.finish_plain(info, filter, mb_x, mb_y, to, above)
        }
    }

    /// `finish` a pixel at a time, by `filter_mb` on a window.
    ///
    /// # Safety
    /// As `finish`.
    #[allow(unsafe_code, dead_code)]
    unsafe fn finish_plain(&self, info: &MbInfo, filter: Filter, mb_x: usize, mb_y: usize, to: Pixels, above: Pixels) {
        // Each plane: its rows and columns, the window and where it begins in it, the bytes from row to row.
        let mut w = FilterWin::default();
        let (left, up) = (if mb_x > 0 { 4 } else { 0 }, if mb_y > 0 { 4 } else { 0 });
        for (p, n, off) in [(0, 16, Y_OFF), (1, 8, U_OFF), (2, 8, V_OFF)] {
            let (at, to, above, stride, above_stride) = plane(p, &to, &above);
            let (win, ws) = w.plane(p);
            // SAFETY: inside of what the caller gives.
            unsafe {
                for j in 0..n {
                    let row = &mut win[at + j * ws - 4..][..4 + n];
                    std::ptr::copy_nonoverlapping(to.add(j * stride).wrapping_sub(left), row[4 - left..].as_mut_ptr(), left);
                    row[4..].copy_from_slice(&self.ws[off + j * BPS..][..n]);
                }
                for j in 0..up {
                    std::ptr::copy_nonoverlapping(above.add((n - 4 + j) * above_stride), win[at - (4 - j) * ws..][..n].as_mut_ptr(), n);
                }
            }
        }
        filter_mb(&mut w, info, mb_x, mb_y, filter);
        for (p, n) in [(0, 16), (1, 8), (2, 8)] {
            let (at, to, above, stride, above_stride) = plane(p, &to, &above);
            let (win, ws) = w.plane(p);
            // SAFETY: as above.
            unsafe {
                for j in 0..n {
                    std::ptr::copy_nonoverlapping(win[at + j * ws - left..][..left + n].as_ptr(), to.add(j * stride).wrapping_sub(left), left + n);
                }
                for j in 0..up {
                    std::ptr::copy_nonoverlapping(win[at - (4 - j) * ws..][..n].as_ptr(), above.add((n - 4 + j) * above_stride), n);
                }
            }
        }
    }
}

/// Plane `p`: where the macroblock begins in its window, its pixels, those above, and from row to row.
#[allow(dead_code)]
fn plane(p: usize, to: &Pixels, above: &Pixels) -> (usize, *mut u8, *mut u8, usize, usize) {
    match p {
        0 => (FY_AT, to.y, above.y, to.y_stride, above.y_stride),
        1 => (FUV_AT, to.u, above.u, to.uv_stride, above.uv_stride),
        _ => (FUV_AT, to.v, above.v, to.uv_stride, above.uv_stride),
    }
}

/// Where the caller keeps a macroblock's pixels: its first ones, and the bytes from row to row.
#[derive(Clone, Copy)]
pub struct Pixels {
    pub y: *mut u8,
    pub u: *mut u8,
    pub v: *mut u8,
    pub y_stride: usize,
    pub uv_stride: usize,
}

// -----------------------------------------------------------------------------
// Stage two: the loop filter (libwebp's DoFilter and src/dsp/dec.c filters),
// on a window around one macroblock.

/// Stride of the filter window's luma (20 columns used).
const FY_STRIDE: usize = 32;
/// Stride of its U and V (12 columns used).
const FUV_STRIDE: usize = 16;
/// Where the macroblock starts in the window: 4 rows and 4 columns in.
const FY_AT: usize = 4 * FY_STRIDE + 4;
const FUV_AT: usize = 4 * FUV_STRIDE + 4;

/// The pixels the loop filter of one macroblock reads and writes: its own
/// 16x16 (8x8), the 4 columns to its left and the 4 rows above it.
struct FilterWin {
    y: [u8; 20 * FY_STRIDE],
    u: [u8; 12 * FUV_STRIDE],
    v: [u8; 12 * FUV_STRIDE],
}

impl Default for FilterWin {
    fn default() -> Self {
        FilterWin { y: [0; 20 * FY_STRIDE], u: [0; 12 * FUV_STRIDE], v: [0; 12 * FUV_STRIDE] }
    }
}

impl FilterWin {
    /// Plane `p` and the bytes from row to row.
    fn plane(&mut self, p: usize) -> (&mut [u8], usize) {
        match p {
            0 => (&mut self.y, FY_STRIDE),
            1 => (&mut self.u, FUV_STRIDE),
            _ => (&mut self.v, FUV_STRIDE),
        }
    }
}

#[inline(always)]
fn sclip1(v: i32) -> i32 {
    v.clamp(-128, 127)
}

#[inline(always)]
fn sclip2(v: i32) -> i32 {
    v.clamp(-16, 15)
}

#[inline(always)]
fn clip1(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

#[inline(always)]
fn px(p: &[u8], i: usize) -> i32 {
    i32::from(p[i])
}

/// `DoFilter2_C`: 4 pixels in, 2 out.
#[inline(always)]
fn do_filter2(p: &mut [u8], i: usize, s: usize) {
    let (p1, p0, q0, q1) = (px(p, i - 2 * s), px(p, i - s), px(p, i), px(p, i + s));
    let a = 3 * (q0 - p0) + sclip1(p1 - q1);
    let a1 = sclip2((a + 4) >> 3);
    let a2 = sclip2((a + 3) >> 3);
    p[i - s] = clip1(p0 + a2);
    p[i] = clip1(q0 - a1);
}

/// `DoFilter4_C`: 4 pixels in, 4 out.
#[inline(always)]
fn do_filter4(p: &mut [u8], i: usize, s: usize) {
    let (p1, p0, q0, q1) = (px(p, i - 2 * s), px(p, i - s), px(p, i), px(p, i + s));
    let a = 3 * (q0 - p0);
    let a1 = sclip2((a + 4) >> 3);
    let a2 = sclip2((a + 3) >> 3);
    let a3 = (a1 + 1) >> 1;
    p[i - 2 * s] = clip1(p1 + a3);
    p[i - s] = clip1(p0 + a2);
    p[i] = clip1(q0 - a1);
    p[i + s] = clip1(q1 - a3);
}

/// `DoFilter6_C`: 6 pixels in, 6 out.
#[inline(always)]
fn do_filter6(p: &mut [u8], i: usize, s: usize) {
    let (p2, p1, p0) = (px(p, i - 3 * s), px(p, i - 2 * s), px(p, i - s));
    let (q0, q1, q2) = (px(p, i), px(p, i + s), px(p, i + 2 * s));
    let a = sclip1(3 * (q0 - p0) + sclip1(p1 - q1));
    let a1 = (27 * a + 63) >> 7;
    let a2 = (18 * a + 63) >> 7;
    let a3 = (9 * a + 63) >> 7;
    p[i - 3 * s] = clip1(p2 + a3);
    p[i - 2 * s] = clip1(p1 + a2);
    p[i - s] = clip1(p0 + a1);
    p[i] = clip1(q0 - a1);
    p[i + s] = clip1(q1 - a2);
    p[i + 2 * s] = clip1(q2 - a3);
}

#[inline(always)]
fn hev(p: &[u8], i: usize, s: usize, thresh: i32) -> bool {
    (px(p, i - 2 * s) - px(p, i - s)).abs() > thresh || (px(p, i + s) - px(p, i)).abs() > thresh
}

#[inline(always)]
fn needs_filter(p: &[u8], i: usize, s: usize, t: i32) -> bool {
    let (p1, p0, q0, q1) = (px(p, i - 2 * s), px(p, i - s), px(p, i), px(p, i + s));
    4 * (p0 - q0).abs() + (p1 - q1).abs() <= t
}

#[inline(always)]
fn needs_filter2(p: &[u8], i: usize, s: usize, t: i32, it: i32) -> bool {
    let (p3, p2, p1, p0) = (px(p, i - 4 * s), px(p, i - 3 * s), px(p, i - 2 * s), px(p, i - s));
    let (q0, q1, q2, q3) = (px(p, i), px(p, i + s), px(p, i + 2 * s), px(p, i + 3 * s));
    if 4 * (p0 - q0).abs() + (p1 - q1).abs() > t {
        return false;
    }
    (p3 - p2).abs() <= it
        && (p2 - p1).abs() <= it
        && (p1 - p0).abs() <= it
        && (q3 - q2).abs() <= it
        && (q2 - q1).abs() <= it
        && (q1 - q0).abs() <= it
}

/// `SimpleVFilter16_C` (`s` the stride: across a horizontal edge) or
/// `SimpleHFilter16_C` (`s` 1, `v` the stride), 16 pixels along the edge.
fn simple_filter(p: &mut [u8], mut i: usize, s: usize, v: usize, thresh: i32) {
    let t = 2 * thresh + 1;
    for _ in 0..16 {
        if needs_filter(p, i, s, t) {
            do_filter2(p, i, s);
        }
        i += v;
    }
}

/// `FilterLoop26_C` (macroblock edges).
fn filter_loop26(p: &mut [u8], mut i: usize, hs: usize, vs: usize, size: usize, thresh: i32, ithresh: i32, hev_t: i32) {
    let t = 2 * thresh + 1;
    for _ in 0..size {
        if needs_filter2(p, i, hs, t, ithresh) {
            if hev(p, i, hs, hev_t) {
                do_filter2(p, i, hs);
            } else {
                do_filter6(p, i, hs);
            }
        }
        i += vs;
    }
}

/// `FilterLoop24_C` (inner edges).
fn filter_loop24(p: &mut [u8], mut i: usize, hs: usize, vs: usize, size: usize, thresh: i32, ithresh: i32, hev_t: i32) {
    let t = 2 * thresh + 1;
    for _ in 0..size {
        if needs_filter2(p, i, hs, t, ithresh) {
            if hev(p, i, hs, hev_t) {
                do_filter2(p, i, hs);
            } else {
                do_filter4(p, i, hs);
            }
        }
        i += vs;
    }
}

/// libwebp's `DoFilter` for macroblock (`mb_x`, `mb_y`) on its window, a
/// pixel at a time as libwebp's C (`edges` does it 16 at a time).
fn filter_mb(w: &mut FilterWin, info: &MbInfo, mb_x: usize, mb_y: usize, filter: Filter) {
    let limit = i32::from(info.f_limit);
    if limit == 0 || filter == Filter::None {
        return;
    }
    const S: usize = FY_STRIDE;
    if filter == Filter::Simple {
        if mb_x > 0 {
            simple_filter(&mut w.y, FY_AT, 1, S, limit + 4);
        }
        if info.f_inner {
            for k in 1..4 {
                simple_filter(&mut w.y, FY_AT + 4 * k, 1, S, limit);
            }
        }
        if mb_y > 0 {
            simple_filter(&mut w.y, FY_AT, S, 1, limit + 4);
        }
        if info.f_inner {
            for k in 1..4 {
                simple_filter(&mut w.y, FY_AT + 4 * k * S, S, 1, limit);
            }
        }
        return;
    }
    const U: usize = FUV_STRIDE;
    let ilevel = i32::from(info.f_ilevel);
    let hev_t = i32::from(info.hev_thresh);
    if mb_x > 0 {
        filter_loop26(&mut w.y, FY_AT, 1, S, 16, limit + 4, ilevel, hev_t);
        filter_loop26(&mut w.u, FUV_AT, 1, U, 8, limit + 4, ilevel, hev_t);
        filter_loop26(&mut w.v, FUV_AT, 1, U, 8, limit + 4, ilevel, hev_t);
    }
    if info.f_inner {
        for k in 1..4 {
            filter_loop24(&mut w.y, FY_AT + 4 * k, 1, S, 16, limit, ilevel, hev_t);
        }
        filter_loop24(&mut w.u, FUV_AT + 4, 1, U, 8, limit, ilevel, hev_t);
        filter_loop24(&mut w.v, FUV_AT + 4, 1, U, 8, limit, ilevel, hev_t);
    }
    if mb_y > 0 {
        filter_loop26(&mut w.y, FY_AT, S, 1, 16, limit + 4, ilevel, hev_t);
        filter_loop26(&mut w.u, FUV_AT, U, 1, 8, limit + 4, ilevel, hev_t);
        filter_loop26(&mut w.v, FUV_AT, U, 1, 8, limit + 4, ilevel, hev_t);
    }
    if info.f_inner {
        for k in 1..4 {
            filter_loop24(&mut w.y, FY_AT + 4 * k * S, S, 1, 16, limit, ilevel, hev_t);
        }
        filter_loop24(&mut w.u, FUV_AT + 4 * U, U, 1, 8, limit, ilevel, hev_t);
        filter_loop24(&mut w.v, FUV_AT + 4 * U, U, 1, 8, limit, ilevel, hev_t);
    }
}

/// The best instructions that may be used of those x86 processors differ in, as dfv_core
/// numbers them (1 SSE2, 2 SSE4.1, 3 AVX2).
static HELD: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(3);

/// Hold this module to level 1 or 2; any other: to nothing.
pub fn hold_simd(level: i32) {
    HELD.store(if (1..=2).contains(&level) { level } else { 3 }, std::sync::atomic::Ordering::Relaxed);
}

// -----------------------------------------------------------------------------
// YUV to RGB: this crate's fancy upsampling (lossy/yuv.rs), a row at a time.

/// RGB row `y` (0..height) of a frame `height` rows tall from its luma row
/// and the chroma rows it uses ([`chroma_rows`]): `u2`/`v2` None for the rows
/// that take one chroma row. `out`: `3 * width` bytes, `width` the luma row's
/// length; the chroma rows at least `width.div_ceil(2)` long.
pub fn rgb_row(y: &[u8], u1: &[u8], v1: &[u8], u2: Option<&[u8]>, v2: Option<&[u8]>, out: &mut [u8]) {
    row_of::<3>(y, u1, v1, u2, v2, out);
}

/// As `rgb_row`, for RGBA (`4 * width` bytes): each pixel's fourth byte is of no meaning.
pub fn rgba_row(y: &[u8], u1: &[u8], v1: &[u8], u2: Option<&[u8]>, v2: Option<&[u8]>, out: &mut [u8]) {
    row_of::<4>(y, u1, v1, u2, v2, out);
}

#[inline(always)]
fn row_of<const BPP: usize>(y: &[u8], u1: &[u8], v1: &[u8], u2: Option<&[u8]>, v2: Option<&[u8]>, out: &mut [u8]) {
    let cw = y.len().div_ceil(2);
    let out = &mut out[..BPP * y.len()];
    if let Some(block) = colour::block::<BPP>() {
        colour::row::<BPP>(block, y, [u1, v1, u2.unwrap_or(u1), v2.unwrap_or(v1)], out);
        return;
    }
    match (u2, v2) {
        (Some(u2), Some(v2)) => {
            crate::lossy::yuv::fill_row_fancy_with_2_uv_rows::<BPP>(out, y, &u1[..cw], &u2[..cw], &v1[..cw], &v2[..cw])
        }
        _ => crate::lossy::yuv::fill_row_fancy_with_1_uv_row::<BPP>(out, y, &u1[..cw], &v1[..cw]),
    }
}

/// RGB of samples that are as many of each: nothing is upsampled.
pub fn rgb_each(y: &[u8], u: &[u8], v: &[u8], out: &mut [u8]) {
    for (((out, &y), &u), &v) in out.as_chunks_mut::<3>().0.iter_mut().zip(y).zip(u).zip(v) {
        *out = crate::lossy::yuv::rgb_of(y, u, v);
    }
}

/// The chroma rows luma row `y` of a frame `height` tall is made from, as
/// `fill_rgb_buffer_fancy` takes them: (the main one, the other or None).
pub fn chroma_rows(y: usize, height: usize) -> (usize, Option<usize>) {
    if y == 0 {
        (0, None)
    } else if y == height - 1 && height % 2 == 0 {
        (height / 2 - 1, None)
    } else if y % 2 == 1 {
        let k = (y + 1) / 2;
        (k - 1, Some(k))
    } else {
        let k = y / 2;
        (k, Some(k - 1))
    }
}

// -----------------------------------------------------------------------------
// The other bitstreams, whole, for the engine's still pictures and first
// frames (this crate's own decoders).

/// A `VP8L` payload decoded to RGBA (`4 * width * height` bytes), all of it at once:
/// quicker than by `Parts` into memory that is there already.
pub fn decode_lossless(data: &[u8], width: u32, height: u32, rgba: &mut [u8]) -> Result<(), DecodingError> {
    LosslessDecoder::new(Cursor::new(data)).decode_frame(width, height, false, rgba)
}

/// An `ALPH` payload: one alpha byte a pixel, a few rows at a time.
pub struct Opacity {
    /// None: the plane as it is.
    packed: Option<Parts>,
    method: FilteringMethod,
    width: usize,
}

/// How far an `Opacity` is read.
pub struct OpacitySpot {
    packed: Option<Spot>,
    pub row: usize,
}

impl OpacitySpot {
    pub fn copy(&self) -> Result<OpacitySpot, DecodingError> {
        Ok(OpacitySpot { packed: self.packed.as_ref().map(Spot::copy).transpose()?, row: self.row })
    }
}

impl Opacity {
    /// As libwebp's `ALPHInit`, the reserved bits must be 0.
    pub fn new(data: &[u8], width: u32, height: u32) -> Result<Opacity, DecodingError> {
        let (&head, rest) = data.split_first().ok_or(DecodingError::InvalidChunkSize)?;
        if head >> 5 != 0 {
            return Err(DecodingError::InvalidAlphaPreprocessing);
        }
        let packed = match head & 3 {
            0 if rest.len() < width as usize * height as usize => return Err(DecodingError::InvalidChunkSize),
            0 => None,
            1 => Some(Parts::new(rest, width, height, true)?),
            _ => return Err(DecodingError::InvalidCompressionMethod),
        };
        let method = match (head >> 2) & 3 {
            0 => FilteringMethod::None,
            1 => FilteringMethod::Horizontal,
            2 => FilteringMethod::Vertical,
            _ => FilteringMethod::Gradient,
        };
        Ok(Opacity { packed, method, width: width as usize })
    }

    /// Before the first row.
    pub fn start(&self) -> OpacitySpot {
        OpacitySpot { packed: self.packed.as_ref().map(Parts::start), row: 0 }
    }

    /// The rows from where `at` stands up to `to` into `out`, their filtering undone.
    /// Unless they are the first, `out` begins with the row before them. False if
    /// `going_on` said so. `data` is `new`'s.
    pub fn rows(
        &self,
        data: &[u8],
        at: &mut OpacitySpot,
        to: usize,
        out: &mut [u8],
        going_on: &dyn Fn() -> bool,
    ) -> Result<bool, DecodingError> {
        let (w, first) = (self.width, at.row);
        let above = usize::from(first > 0);
        let mut done = |y: usize, n: usize, put: &dyn Fn(&mut [u8])| {
            let from = (y - first + above) * w;
            put(&mut out[from..from + n * w]);
            unfilter(&mut out[from - if y > 0 { w } else { 0 }..from + n * w], w, self.method, y == 0);
            going_on()
        };
        at.row = to;
        match (&self.packed, &mut at.packed) {
            (Some(parts), Some(spot)) => parts.rows(&data[1..], spot, to, &mut |y, rows| {
                done(y, rows.len() / 4 / w, &|to| to.iter_mut().zip(rows.chunks_exact(4)).for_each(|(a, p)| *a = p[1]))
            }),
            _ => {
                let plane = &data[1..];
                Ok((first..to).step_by(64).all(|y| {
                    let n = (to - y).min(64);
                    done(y, n, &|to| to.copy_from_slice(&plane[y * w..(y + n) * w]))
                }))
            }
        }
    }
}

/// Undo an alpha plane's filtering (rows of `w`): the first row counts from
/// the left, the first column from above. Unless it `begins` here, the first
/// row is one that is done.
fn unfilter(a: &mut [u8], w: usize, method: FilteringMethod, begins: bool) {
    fn from_left(row: &mut [u8]) {
        let mut left = 0u8;
        for v in row {
            left = left.wrapping_add(*v);
            *v = left;
        }
    }
    if matches!(method, FilteringMethod::None) || w == 0 {
        return;
    }
    if begins {
        from_left(&mut a[..w]);
    }
    for at in (w..a.len()).step_by(w) {
        let (above, row) = a.split_at_mut(at);
        let (above, row) = (&above[at - w..], &mut row[..w]);
        match method {
            FilteringMethod::Vertical => {
                for (v, &up) in row.iter_mut().zip(above) {
                    *v = v.wrapping_add(up);
                }
            }
            FilteringMethod::Gradient => {
                let mut left = i16::from(row[0].wrapping_add(above[0]));
                row[0] = left as u8;
                for (v, up) in row[1..].iter_mut().zip(above.windows(2)) {
                    let pred = (left + i16::from(up[1]) - i16::from(up[0])).clamp(0, 255) as u8;
                    *v = v.wrapping_add(pred);
                    left = i16::from(*v);
                }
            }
            _ => {
                row[0] = row[0].wrapping_add(above[0]);
                from_left(row);
            }
        }
    }
}

/// The crate's own whole-frame decode of a `VP8 ` payload to RGB: the
/// reference the engine's two stages are tested against.
pub fn reference_rgb(data: &[u8]) -> Result<(u16, u16, Vec<u8>), DecodingError> {
    let frame = crate::lossy::Vp8Decoder::decode_frame(Cursor::new(data))?;
    let mut rgb = vec![0; usize::from(frame.width) * usize::from(frame.height) * 3];
    frame.fill_rgb(&mut rgb, crate::decoder::UpsamplingMethod::Bilinear);
    Ok((frame.width, frame.height, rgb))
}

/// Checks of this module that need the crate's internals, run by
/// dfv_engine's tests (the crate's own tests need the dev-dependencies the
/// vendored manifest drops).
#[doc(hidden)]
pub mod checks {
    use super::*;

    /// A small deterministic generator (xorshift).
    fn noise(seed: &mut u64) -> u64 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        *seed
    }

    /// The filters by `edges` against `filter_mb`, on `cases` random macroblocks and what is around them.
    #[allow(unsafe_code)]
    pub fn filters(cases: usize) -> Result<(), String> {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut recon = Recon::new(3);
        for n in 0..cases {
            // Smooth-ish pixels (so that the filters fire), now and then rough.
            let (base, spread) = ((noise(&mut seed) % 256) as i32, [3, 12, 40, 256][n % 4]);
            let mut pixel = |b: &mut u8| *b = (base + (noise(&mut seed) % spread as u64) as i32 - spread / 2).clamp(0, 255) as u8;
            // Two rows of three macroblocks; each time the one in the middle below.
            let (mut y, mut uv) = (vec![0u8; 48 * 32], vec![0u8; 24 * 32]);
            recon.ws.iter_mut().chain(&mut y).chain(&mut uv).for_each(&mut pixel);
            let info = MbInfo {
                f_limit: (noise(&mut seed) % 136) as u8,
                f_ilevel: (noise(&mut seed) % 64) as u8,
                f_inner: noise(&mut seed) % 2 == 0,
                hev_thresh: (noise(&mut seed) % 3) as u8,
                ..MbInfo::default()
            };
            let (mb_x, mb_y) = ((noise(&mut seed) % 2) as usize, (noise(&mut seed) % 2) as usize);
            for filter in [Filter::None, Filter::Simple, Filter::Complex] {
                let go = |plain: bool| {
                    let (mut y, mut uv) = (y.clone(), uv.clone());
                    let (py, pu) = (y.as_mut_ptr(), uv.as_mut_ptr());
                    // SAFETY: the places of that macroblock, with one above and beside it.
                    unsafe {
                        let at = |r: usize| Pixels { y: py.add(r * 16 * 48 + 16), u: pu.add(r * 8 * 24 + 8), v: pu.add(r * 8 * 24 + 8 + 16 * 24), y_stride: 48, uv_stride: 24 };
                        if plain {
                            recon.finish_plain(&info, filter, mb_x, mb_y, at(1), at(0));
                        } else {
                            recon.finish(&info, filter, mb_x, mb_y, at(1), at(0));
                        }
                    }
                    (y, uv)
                };
                if go(true) != go(false) {
                    return Err(format!("case {n}, {filter:?}, {info:?}, mb ({mb_x}, {mb_y})"));
                }
            }
        }
        Ok(())
    }

    /// `Recon::mb` against `mb_plain` on `cases` random macroblocks: every way to predict, every kind of block.
    pub fn blocks(cases: usize) -> Result<(), String> {
        let mut seed = 0x1234_5678_9abc_def1u64;
        let (mut a, mut b) = (Recon::new(3), Recon::new(3));
        for n in 0..cases {
            let mut any = |k: u64| (noise(&mut seed) >> 20) % k;
            let mut info = MbInfo { is_i4x4: any(2) == 0, uv_mode: any(4) as u8, ..MbInfo::default() };
            for m in &mut info.modes {
                *m = any(if info.is_i4x4 { 10 } else { 4 }) as u8;
            }
            let most = [4, 60, 700, 2047, 32767][any(5) as usize];
            info.wide = most > 2047;
            let mut coeffs = [0i16; MB_COEFFS];
            for (k, block) in coeffs.chunks_exact_mut(16).enumerate() {
                let kind = any(4) as u32;
                let many = [0, 1, 3, 16][kind as usize];
                for c in &mut block[..many] {
                    *c = (any(2 * most + 1) as i64 - most as i64) as i16;
                }
                // (A block said to have none has none.)
                let kind = if kind == 1 { u32::from(block[0] != 0) } else { kind };
                if k < 16 {
                    info.nz_y = info.nz_y << 2 | kind;
                } else if k < 20 {
                    info.nz_uv |= kind << (6 - 2 * (k - 16));
                } else {
                    info.nz_uv |= kind << (14 - 2 * (k - 20));
                }
            }
            let line: Vec<u8> = (0..36).map(|_| any(256) as u8).collect();
            let (mb_x, mb_y) = (any(3) as usize, any(2) as usize);
            if mb_x == 0 {
                a.begin_row(mb_y);
                b.begin_row(mb_y);
            }
            let above = || (mb_y > 0).then(|| Above { y: &line[..20], u: &line[20..28], v: &line[28..] });
            let (mut x, mut y) = (coeffs, coeffs);
            a.mb(mb_x, mb_y, &info, &mut x, above());
            b.beside(mb_x, above().as_ref());
            b.mb_plain(mb_x, mb_y, &info, &mut y, above());
            if a.ws != b.ws || x != y || x != [0; MB_COEFFS] {
                return Err(format!("case {n}, {info:?}, mb ({mb_x}, {mb_y})"));
            }
        }
        Ok(())
    }

    /// `tokens::parse` against `parse_residuals`, on `cases` macroblocks out of random bytes.
    pub fn coefficients(cases: usize) -> Result<(), String> {
        let mut seed = 0x0f1e_2d3c_4b5a_6978u64;
        let mut bytes = vec![0u8; tokens::ROOM + 5000];
        for n in 0..cases {
            bytes.iter_mut().for_each(|b| *b = noise(&mut seed) as u8);
            let mut proba: Proba = COEFF_PROBS;
            let sway = noise(&mut seed) % 3;
            for p in proba.as_flattened_mut().as_flattened_mut().as_flattened_mut() {
                match (sway, noise(&mut seed) >> 9 & 7) {
                    (0, _) | (1, 1..) => {}
                    (_, 0) => *p = 0,
                    _ => *p = noise(&mut seed) as u8,
                }
            }
            let (places, parse) = (tokens::places(&proba), tokens::parser());
            let q = |s: &mut u64| [(noise(s) % 157 + 1) as i32, (noise(s) % 440 + 1) as i32];
            let q = Quant { y1: q(&mut seed), y2: q(&mut seed), uv: q(&mut seed) };
            let (mut a, mut b) = (BoolReader::new(&bytes), BoolReader::new(&bytes));
            let (mut top, mut left) = ([(0, 0); 2], [(0, 0); 2]);
            for k in 0..8 {
                if !tokens::may(&a) {
                    break;
                }
                let i4 = noise(&mut seed) >> 7 & 1 == 0;
                let (mut x, mut y) = ([0; MB_COEFFS], [0; MB_COEFFS]);
                let (ny, nuv, wide) = parse(&mut a, &places, &q, i4, &mut top[0], &mut left[0], &mut x);
                let want = parse_residuals(&mut b, &proba, &q, i4, &mut top[1], &mut left[1], &mut y);
                // (What isn't read yet, and the range.)
                let stands = |r: &mut BoolReader| (r.clone().get_value(24), r.range, 8 * r.pos as i64 - i64::from(r.bits));
                if (ny, nuv) != want || x != y || top[0] != top[1] || left[0] != left[1] || stands(&mut a) != stands(&mut b) {
                    return Err(format!("case {n}, macroblock {k}: {:?}, not {want:?}", (ny, nuv)));
                }
                if wide != y.iter().any(|c| c.unsigned_abs() >= 2048) && !y.iter().any(|&c| c == i16::MIN) && !wide {
                    return Err(format!("case {n}, macroblock {k}: its largest wasn't seen"));
                }
            }
        }
        Ok(())
    }

    /// The transforms of lossless pictures by `undo` against the crate's.
    pub fn transforms(cases: usize) -> Result<(), String> {
        let mut seed = 0x0123_4567_89ab_cdefu64;
        crate::lossless::check(cases, || noise(&mut seed) >> 8)
    }

    /// `rgb_row` and `rgba_row` against `lossy/yuv.rs`, at every width up to `most`.
    pub fn colours(most: usize) -> Result<(), String> {
        let mut seed = 0x7777_1234_abcd_0001u64;
        let mut line = |n: usize| -> Vec<u8> {
            let rough = noise(&mut seed) % 2 == 0;
            (0..n).map(|_| noise(&mut seed) as u8).map(|b| if rough { b } else { [0, 255][usize::from(b & 1)] }).collect()
        };
        for w in 1..=most {
            let cw = w.div_ceil(2);
            let (y, c) = (line(w), [line(cw), line(cw), line(cw), line(cw)]);
            for one in [false, true] {
                let other = |k: usize| (!one).then_some(&c[k][..]);
                let (mut a, mut b) = (vec![0u8; 3 * w], vec![0u8; 3 * w]);
                rgb_row(&y, &c[0], &c[1], other(2), other(3), &mut a);
                if one {
                    crate::lossy::yuv::fill_row_fancy_with_1_uv_row::<3>(&mut b, &y, &c[0], &c[1]);
                } else {
                    crate::lossy::yuv::fill_row_fancy_with_2_uv_rows::<3>(&mut b, &y, &c[0], &c[2], &c[1], &c[3]);
                }
                let mut four = vec![0u8; 4 * w];
                rgba_row(&y, &c[0], &c[1], other(2), other(3), &mut four);
                let mut three = vec![0u8; 3 * w];
                drop_fourth(&four, &mut three);
                if a != b || three != b || !four.chunks_exact(4).zip(b.chunks_exact(3)).all(|(a, b)| a[..3] == *b) {
                    return Err(format!("{w} pixels, one row of chroma: {one}"));
                }
            }
        }
        Ok(())
    }

    /// The bool decoder reads back what this crate's encoder wrote (`n`
    /// decisions at many probabilities), without reading past the end.
    pub fn bool_reader(n: u32) -> Result<(), String> {
        let mut e = crate::lossy::arithmetic_encoder::ArithmeticEncoder::new();
        let probs: Vec<u8> = (0..n).map(|i| (i * 37 % 254 + 1) as u8).collect();
        let bits: Vec<bool> = (0..n).map(|i| (i * 7919 % 13) < 6).collect();
        for (&p, &b) in probs.iter().zip(&bits) {
            e.write_bool(b, p);
        }
        let data = e.flush_and_get_buffer();
        let mut br = BoolReader::new(&data);
        for (k, (&p, &b)) in probs.iter().zip(&bits).enumerate() {
            if br.get_bit(p) != b {
                return Err(format!("decision {k}"));
            }
        }
        if br.eof {
            return Err("read past the end".into());
        }
        Ok(())
    }
}
