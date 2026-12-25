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
//! - **Stage two**, [`Recon`] and [`FilterWin`]: one macroblock at a time,
//!   intra prediction from unfiltered neighbours and the inverse DCT
//!   (libwebp's `ReconstructRow`, src/dec/frame_dec.c, and its predictors and
//!   transforms, src/dsp/dec.c), then the loop filter (`DoFilter` and the
//!   filters of src/dsp/dec.c) on a small window the caller fills from its
//!   rows and copies back; and [`rgb_row`], the "fancy" (bilinear) chroma
//!   upsampling and YUV to RGB of this crate (`lossy/yuv.rs`, libwebp's).
//!   The loop filter runs on all 16 positions of an edge at once in 16-bit
//!   lanes, branch-free, which the compiler turns into SSE2 (libwebp's
//!   `dec_sse2.c` does the same by hand); the per-pixel C port stays as its
//!   reference ([`checks::lane_filters`] compares the two).
//!
//! VP8 defines reconstruction exactly, so the pixels are the crate's own
//! whole-frame decode's (`reference_rgb`, kept for the engine's tests) and
//! libwebp's. Everything here is safe code; the engine shares the rows
//! between its threads. [`checks`] holds the tests that need this crate's
//! internals (the engine's tests run them: the crate's own test set needs
//! the dev-dependencies the vendored manifest drops).

#![allow(missing_docs)]

use std::io::Cursor;

pub use crate::lossless::{Parts, Spot};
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

/// Stage one: the frame header, then the macroblock rows in order.
pub struct Parser<'a> {
    br: BoolReader<'a>,
    parts: Vec<BoolReader<'a>>,
    pub width: u16,
    pub height: u16,
    pub mb_w: usize,
    pub mb_h: usize,
    pub filter: Filter,
    update_map: bool,
    seg_probs: [u8; 3],
    use_skip: bool,
    skip_p: u8,
    proba: Box<Proba>,
    dqm: [Quant; 4],
    fstrengths: [[FInfo; 2]; 4],
    /// The 4x4 modes along the bottom of the row above (4 a macroblock).
    intra_t: Vec<u8>,
    intra_l: [u8; 4],
    /// libwebp's `VP8MB` of the row above: (`nz_`, `nz_dc_`).
    nz_top: Vec<(u8, u8)>,
    nz_left: (u8, u8),
    /// The row's segments and skip flags, from the first pass over it.
    row_seg: Vec<u8>,
    row_skip: Vec<bool>,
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
            br,
            parts,
            width,
            height,
            mb_w,
            mb_h,
            filter,
            update_map,
            seg_probs,
            use_skip,
            skip_p,
            proba,
            dqm,
            fstrengths,
            intra_t: vec![0; 4 * mb_w],
            intra_l: [0; 4],
            nz_top: vec![(0, 0); mb_w],
            nz_left: (0, 0),
            row_seg: vec![0; mb_w],
            row_skip: vec![false; mb_w],
            mb_y: 0,
        })
    }

    /// How far it has come: all that its next rows need of those before.
    pub fn place(&self) -> Place {
        let at = |r: &BoolReader| (r.value, r.range, r.bits, r.pos, r.eof);
        let readers = std::iter::once(&self.br).chain(&self.parts).map(at).collect();
        Place { readers, intra_t: self.intra_t.clone(), nz_top: self.nz_top.clone(), mb_y: self.mb_y }
    }

    /// Go on from a place that another parser of the same data stood at.
    pub fn go_to(&mut self, to: &Place) {
        for (r, &at) in std::iter::once(&mut self.br).chain(&mut self.parts).zip(&to.readers) {
            (r.value, r.range, r.bits, r.pos, r.eof) = at;
        }
        (self.intra_t, self.nz_top) = (to.intra_t.clone(), to.nz_top.clone());
        self.mb_y = to.mb_y;
    }

    /// The next macroblock row (libwebp's `ParseFrame` for one row): its
    /// modes into `mbs` (`mb_w` long), its coefficients into `coeffs`
    /// (`mb_w * MB_COEFFS`), which must hold zeros where they are written:
    /// a block whose `nz` code is 0 is left as it was. An error when a
    /// partition's data runs out (the frame can't be decoded).
    pub fn parse_row(&mut self, mbs: &mut [MbInfo], coeffs: &mut [i16]) -> Result<(), Vp8Error> {
        let mb_w = self.mb_w;
        assert!(mbs.len() >= mb_w && coeffs.len() >= mb_w * MB_COEFFS);
        for (x, mb) in mbs[..mb_w].iter_mut().enumerate() {
            self.intra_mode(x, mb);
        }
        if self.br.eof {
            return Err(Vp8Error("Premature end-of-partition0 encountered."));
        }
        let p = self.mb_y & (self.parts.len() - 1);
        let token_br = &mut self.parts[p];
        for (x, (mb, dst)) in mbs[..mb_w].iter_mut().zip(coeffs.chunks_exact_mut(MB_COEFFS)).enumerate() {
            let segment = usize::from(self.row_seg[x]);
            let top = &mut self.nz_top[x];
            let left = &mut self.nz_left;
            let skip = if !self.row_skip[x] {
                let q = &self.dqm[segment];
                let (nz_y, nz_uv) = parse_residuals(token_br, &self.proba, q, mb.is_i4x4, top, left, dst.try_into().unwrap());
                mb.nz_y = nz_y;
                mb.nz_uv = nz_uv;
                nz_y | nz_uv == 0
            } else {
                left.0 = 0;
                top.0 = 0;
                if !mb.is_i4x4 {
                    left.1 = 0;
                    top.1 = 0;
                }
                mb.nz_y = 0;
                mb.nz_uv = 0;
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
        }
        // VP8InitScanline.
        self.nz_left = (0, 0);
        self.intra_l = [0; 4];
        self.mb_y += 1;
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
        self.row_seg[x] = segment;
        self.row_skip[x] = self.use_skip && br.get_bit(self.skip_p);
        *mb = MbInfo::default();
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
fn transform_wht(input: &[i16; 16], out: &mut [i16; MB_COEFFS]) {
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
        let o = 64 * i;
        out[o] = ((a0 + a1) >> 3) as i16;
        out[o + 16] = ((a3 + a2) >> 3) as i16;
        out[o + 32] = ((a0 - a1) >> 3) as i16;
        out[o + 48] = ((a3 - a2) >> 3) as i16;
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
            transform_wht(&dc, dst);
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
        if let Some(a) = &above {
            ws[Y_OFF - BPS..Y_OFF - BPS + 16].copy_from_slice(&a.y[..16]);
            ws[U_OFF - BPS..U_OFF - BPS + 8].copy_from_slice(&a.u[..8]);
            ws[V_OFF - BPS..V_OFF - BPS + 8].copy_from_slice(&a.v[..8]);
        }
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
}

// -----------------------------------------------------------------------------
// Stage two: the loop filter (libwebp's DoFilter and src/dsp/dec.c filters),
// on a window around one macroblock.

/// Stride of the filter window's luma (20 columns used).
pub const FY_STRIDE: usize = 32;
/// Stride of its U and V (12 columns used).
pub const FUV_STRIDE: usize = 16;
/// Where the macroblock starts in the window: 4 rows and 4 columns in.
const FY_AT: usize = 4 * FY_STRIDE + 4;
const FUV_AT: usize = 4 * FUV_STRIDE + 4;

/// The pixels the loop filter of one macroblock reads and writes: its own
/// 16x16 (8x8), the 4 columns to its left and the 4 rows above it. The
/// caller fills it, runs [`filter_mb`], and copies back what it changed:
/// the macroblock and the 3 columns to its left (`mb_x > 0`) and the 3
/// rows above it (`mb_y > 0`).
pub struct FilterWin {
    pub y: [u8; 20 * FY_STRIDE],
    pub u: [u8; 12 * FUV_STRIDE],
    pub v: [u8; 12 * FUV_STRIDE],
}

impl Default for FilterWin {
    fn default() -> Self {
        FilterWin { y: [0; 20 * FY_STRIDE], u: [0; 12 * FUV_STRIDE], v: [0; 12 * FUV_STRIDE] }
    }
}

impl FilterWin {
    /// Row `r` of the luma window (`r` 0..20: 4 rows above the macroblock
    /// first), columns -4..16 of the macroblock.
    pub fn y_row(&mut self, r: usize) -> &mut [u8] {
        &mut self.y[r * FY_STRIDE..r * FY_STRIDE + 20]
    }

    /// Row `r` (0..12) of the U or V window, columns -4..8.
    pub fn uv_row(&mut self, r: usize) -> (&mut [u8], &mut [u8]) {
        (&mut self.u[r * FUV_STRIDE..r * FUV_STRIDE + 12], &mut self.v[r * FUV_STRIDE..r * FUV_STRIDE + 12])
    }

    /// The reconstructed macroblock into the window.
    pub fn put(&mut self, r: &Recon) {
        for j in 0..16 {
            let at = FY_AT + j * FY_STRIDE;
            self.y[at..at + 16].copy_from_slice(r.y_row(j));
        }
        for j in 0..8 {
            let at = FUV_AT + j * FUV_STRIDE;
            let (u, v) = r.uv_rows(j);
            self.u[at..at + 8].copy_from_slice(u);
            self.v[at..at + 8].copy_from_slice(v);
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

// The same filters on every position along an edge at once ("lanes": the
// 16 pixels of a luma edge, or the 8 of U beside the 8 of V), branch-free,
// so that the compiler vectorises them (plain SSE2 suffices: 16-bit lanes).
// Each position along an edge is filtered on its own, so the result is the
// scalar code's, position by position.

/// 16 lanes of 16-bit values, with element-wise operations written so that
/// the compiler's SLP vectoriser turns each into a pair of SSE2 operations.
#[derive(Clone, Copy)]
struct V([i16; 16]);

impl V {
    #[inline(always)]
    fn splat(v: i16) -> V {
        V([v; 16])
    }
    #[inline(always)]
    fn zip(self, o: V, f: impl Fn(i16, i16) -> i16) -> V {
        let mut r = [0i16; 16];
        for i in 0..16 {
            r[i] = f(self.0[i], o.0[i]);
        }
        V(r)
    }
    #[inline(always)]
    fn map(self, f: impl Fn(i16) -> i16) -> V {
        let mut r = [0i16; 16];
        for i in 0..16 {
            r[i] = f(self.0[i]);
        }
        V(r)
    }
    #[inline(always)]
    fn add(self, o: V) -> V {
        self.zip(o, |a, b| a.wrapping_add(b))
    }
    #[inline(always)]
    fn sub(self, o: V) -> V {
        self.zip(o, |a, b| a.wrapping_sub(b))
    }
    #[inline(always)]
    fn absdiff(self, o: V) -> V {
        self.zip(o, |a, b| a.wrapping_sub(b).wrapping_abs())
    }
    #[inline(always)]
    fn clamp(self, lo: i16, hi: i16) -> V {
        self.map(|a| a.max(lo).min(hi))
    }
    #[inline(always)]
    fn shr(self, n: u32) -> V {
        self.map(|a| a >> n)
    }
    #[inline(always)]
    fn mul(self, k: i16) -> V {
        self.map(|a| a.wrapping_mul(k))
    }
    /// -1 where `self <= t`, else 0.
    #[inline(always)]
    fn le(self, t: V) -> V {
        self.zip(t, |a, b| -i16::from(a <= b))
    }
    /// -1 where `self > t`, else 0.
    #[inline(always)]
    fn gt(self, t: V) -> V {
        self.zip(t, |a, b| -i16::from(a > b))
    }
    #[inline(always)]
    fn and(self, o: V) -> V {
        self.zip(o, |a, b| a & b)
    }
    #[inline(always)]
    fn or(self, o: V) -> V {
        self.zip(o, |a, b| a | b)
    }
    /// `self` where `m` is -1, `other` where it is 0.
    #[inline(always)]
    fn select(m: V, a: V, b: V) -> V {
        m.zip(a, |m, a| m & a).or(m.zip(b, |m, b| !m & b))
    }
}

/// p3, p2, p1, p0, q0, q1, q2, q3 across an edge, a lane per position.
type Lanes = [V; 8];

/// The positions to filter (libwebp's `NeedsFilter2_C`, or `NeedsFilter_C`
/// when `simple`): -1 lanes.
#[inline(always)]
fn needs(l: &Lanes, t2: i16, it: i16, simple: bool) -> V {
    let [p3, p2, p1, p0, q0, q1, q2, q3] = *l;
    let edge = p0.absdiff(q0).mul(4).add(p1.absdiff(q1)).le(V::splat(t2));
    if simple {
        return edge;
    }
    // The largest of the six inner differences, against `it`.
    let inner = p3
        .absdiff(p2)
        .zip(p2.absdiff(p1), i16::max)
        .zip(p1.absdiff(p0), i16::max)
        .zip(q3.absdiff(q2), i16::max)
        .zip(q2.absdiff(q1), i16::max)
        .zip(q1.absdiff(q0), i16::max)
        .le(V::splat(it));
    edge.and(inner)
}

/// High edge variance (`Hev`): -1 lanes.
#[inline(always)]
fn hev_mask(l: &Lanes, hev_t: i16) -> V {
    l[2].absdiff(l[3]).zip(l[5].absdiff(l[4]), i16::max).gt(V::splat(hev_t))
}

/// `DoFilter2_C`'s new p0 and q0.
#[inline(always)]
fn f2(l: &Lanes) -> (V, V) {
    let (p1, p0, q0, q1) = (l[2], l[3], l[4], l[5]);
    let a = q0.sub(p0).mul(3).add(p1.sub(q1).clamp(-128, 127));
    let a1 = a.add(V::splat(4)).shr(3).clamp(-16, 15);
    let a2 = a.add(V::splat(3)).shr(3).clamp(-16, 15);
    (p0.add(a2).clamp(0, 255), q0.sub(a1).clamp(0, 255))
}

/// `SimpleVFilter16_C` / `SimpleHFilter16_C` on 16 lanes.
// (Not inlined: inlined into the loads around it, it is left scalar.)
#[inline(never)]
fn lanes_simple(l: &mut Lanes, thresh: i16) {
    let m = needs(l, 2 * thresh + 1, 0, true);
    let (np0, nq0) = f2(l);
    l[3] = V::select(m, np0, l[3]);
    l[4] = V::select(m, nq0, l[4]);
}

/// `FilterLoop26_C` (a macroblock edge) on 16 lanes.
// (Not inlined: inlined into the loads around it, it is left scalar.)
#[inline(never)]
fn lanes26(l: &mut Lanes, thresh: i16, ithresh: i16, hev_t: i16) {
    let m = needs(l, 2 * thresh + 1, ithresh, false);
    let h = hev_mask(l, hev_t);
    let two = m.and(h);
    let six = m.and(h.map(|x| !x));
    let (f2p0, f2q0) = f2(l);
    let [_, p2, p1, p0, q0, q1, q2, _] = *l;
    // DoFilter6_C.
    let a = q0.sub(p0).mul(3).add(p1.sub(q1).clamp(-128, 127)).clamp(-128, 127);
    let a1 = a.mul(27).add(V::splat(63)).shr(7);
    let a2 = a.mul(18).add(V::splat(63)).shr(7);
    let a3 = a.mul(9).add(V::splat(63)).shr(7);
    l[1] = V::select(six, p2.add(a3).clamp(0, 255), p2);
    l[2] = V::select(six, p1.add(a2).clamp(0, 255), p1);
    l[3] = V::select(six, p0.add(a1).clamp(0, 255), V::select(two, f2p0, p0));
    l[4] = V::select(six, q0.sub(a1).clamp(0, 255), V::select(two, f2q0, q0));
    l[5] = V::select(six, q1.sub(a2).clamp(0, 255), q1);
    l[6] = V::select(six, q2.sub(a3).clamp(0, 255), q2);
}

/// `FilterLoop24_C` (an inner edge) on 16 lanes.
// (Not inlined: inlined into the loads around it, it is left scalar.)
#[inline(never)]
fn lanes24(l: &mut Lanes, thresh: i16, ithresh: i16, hev_t: i16) {
    let m = needs(l, 2 * thresh + 1, ithresh, false);
    let h = hev_mask(l, hev_t);
    let two = m.and(h);
    let four = m.and(h.map(|x| !x));
    let (f2p0, f2q0) = f2(l);
    let [_, _, p1, p0, q0, q1, _, _] = *l;
    // DoFilter4_C.
    let a = q0.sub(p0).mul(3);
    let a1 = a.add(V::splat(4)).shr(3).clamp(-16, 15);
    let a2 = a.add(V::splat(3)).shr(3).clamp(-16, 15);
    let a3 = a1.add(V::splat(1)).shr(1);
    l[2] = V::select(four, p1.add(a3).clamp(0, 255), p1);
    l[3] = V::select(four, p0.add(a2).clamp(0, 255), V::select(two, f2p0, p0));
    l[4] = V::select(four, q0.sub(a1).clamp(0, 255), V::select(two, f2q0, q0));
    l[5] = V::select(four, q1.sub(a3).clamp(0, 255), q1);
}

/// Which filter an edge gets.
#[derive(Clone, Copy)]
enum Edge {
    Simple,
    Loop26,
    Loop24,
}

#[inline(always)]
fn run_edge(l: &mut Lanes, e: Edge, thresh: i16, ithresh: i16, hev_t: i16) {
    match e {
        Edge::Simple => lanes_simple(l, thresh),
        Edge::Loop26 => lanes26(l, thresh, ithresh, hev_t),
        Edge::Loop24 => lanes24(l, thresh, ithresh, hev_t),
    }
}

/// A horizontal edge (filtered across rows) of a luma window: row `r` is
/// the first below the edge, the lanes the macroblock's 16 columns.
#[inline(always)]
fn h_edge_y(y: &mut [u8], r: usize, e: Edge, t: i16, it: i16, hev_t: i16) {
    let mut l: Lanes = [V::splat(0); 8];
    for (k, lane) in l.iter_mut().enumerate() {
        let row = &y[(r + k - 4) * FY_STRIDE + 4..][..16];
        for i in 0..16 {
            lane.0[i] = i16::from(row[i]);
        }
    }
    run_edge(&mut l, e, t, it, hev_t);
    for (k, lane) in l.iter().enumerate().take(7).skip(1) {
        let row = &mut y[(r + k - 4) * FY_STRIDE + 4..][..16];
        for i in 0..16 {
            row[i] = lane.0[i] as u8;
        }
    }
}

/// A vertical edge (filtered across columns) of a luma window: column `c`
/// is the first right of the edge, the lanes the macroblock's 16 rows.
#[inline(always)]
fn v_edge_y(y: &mut [u8], c: usize, e: Edge, t: i16, it: i16, hev_t: i16) {
    let mut l: Lanes = [V::splat(0); 8];
    for i in 0..16 {
        let px = &y[(4 + i) * FY_STRIDE + c - 4..][..8];
        for k in 0..8 {
            l[k].0[i] = i16::from(px[k]);
        }
    }
    run_edge(&mut l, e, t, it, hev_t);
    for i in 0..16 {
        let px = &mut y[(4 + i) * FY_STRIDE + c - 4..][..8];
        for k in 1..7 {
            px[k] = l[k].0[i] as u8;
        }
    }
}

/// A horizontal edge of the U and V windows together (U the first 8 lanes).
#[inline(always)]
fn h_edge_uv(u: &mut [u8], v: &mut [u8], r: usize, e: Edge, t: i16, it: i16, hev_t: i16) {
    let mut l: Lanes = [V::splat(0); 8];
    for (k, lane) in l.iter_mut().enumerate() {
        let at = (r + k - 4) * FUV_STRIDE + 4;
        let (ur, vr) = (&u[at..at + 8], &v[at..at + 8]);
        for i in 0..8 {
            lane.0[i] = i16::from(ur[i]);
            lane.0[8 + i] = i16::from(vr[i]);
        }
    }
    run_edge(&mut l, e, t, it, hev_t);
    for (k, lane) in l.iter().enumerate().take(7).skip(1) {
        let at = (r + k - 4) * FUV_STRIDE + 4;
        for i in 0..8 {
            u[at + i] = lane.0[i] as u8;
            v[at + i] = lane.0[8 + i] as u8;
        }
    }
}

/// A vertical edge of the U and V windows together.
#[inline(always)]
fn v_edge_uv(u: &mut [u8], v: &mut [u8], c: usize, e: Edge, t: i16, it: i16, hev_t: i16) {
    let mut l: Lanes = [V::splat(0); 8];
    for i in 0..8 {
        let at = (4 + i) * FUV_STRIDE + c - 4;
        let (up, vp) = (&u[at..at + 8], &v[at..at + 8]);
        for k in 0..8 {
            l[k].0[i] = i16::from(up[k]);
            l[k].0[8 + i] = i16::from(vp[k]);
        }
    }
    run_edge(&mut l, e, t, it, hev_t);
    for i in 0..8 {
        let at = (4 + i) * FUV_STRIDE + c - 4;
        for k in 1..7 {
            u[at + k] = l[k].0[i] as u8;
            v[at + k] = l[k].0[8 + i] as u8;
        }
    }
}

/// libwebp's `DoFilter` for macroblock (`mb_x`, `mb_y`) on its window: the
/// left edge, the inner vertical edges, the top edge, the inner horizontal
/// edges, in that order (the pixels are the scalar code's).
pub fn filter_mb(w: &mut FilterWin, info: &MbInfo, mb_x: usize, mb_y: usize, filter: Filter) {
    let limit = i16::from(info.f_limit);
    if limit == 0 || filter == Filter::None {
        return;
    }
    let (it, hev_t) = (i16::from(info.f_ilevel), i16::from(info.hev_thresh));
    let (edge, inner) = if filter == Filter::Simple { (Edge::Simple, Edge::Simple) } else { (Edge::Loop26, Edge::Loop24) };
    let chroma = filter == Filter::Complex;
    if mb_x > 0 {
        v_edge_y(&mut w.y, 4, edge, limit + 4, it, hev_t);
        if chroma {
            v_edge_uv(&mut w.u, &mut w.v, 4, edge, limit + 4, it, hev_t);
        }
    }
    if info.f_inner {
        for k in 1..4 {
            v_edge_y(&mut w.y, 4 + 4 * k, inner, limit, it, hev_t);
        }
        if chroma {
            v_edge_uv(&mut w.u, &mut w.v, 8, inner, limit, it, hev_t);
        }
    }
    if mb_y > 0 {
        h_edge_y(&mut w.y, 4, edge, limit + 4, it, hev_t);
        if chroma {
            h_edge_uv(&mut w.u, &mut w.v, 4, edge, limit + 4, it, hev_t);
        }
    }
    if info.f_inner {
        for k in 1..4 {
            h_edge_y(&mut w.y, 4 + 4 * k, inner, limit, it, hev_t);
        }
        if chroma {
            h_edge_uv(&mut w.u, &mut w.v, 8, inner, limit, it, hev_t);
        }
    }
}


/// libwebp's `DoFilter` for macroblock (`mb_x`, `mb_y`) on its window, a
/// pixel at a time as libwebp's C (the reference for [`filter_mb`]).
fn filter_mb_scalar(w: &mut FilterWin, info: &MbInfo, mb_x: usize, mb_y: usize, filter: Filter) {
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

// -----------------------------------------------------------------------------
// YUV to RGB: this crate's fancy upsampling (lossy/yuv.rs), a row at a time.

/// RGB row `y` (0..height) of a frame `height` rows tall from its luma row
/// and the chroma rows it uses ([`chroma_rows`]): `u2`/`v2` None for the rows
/// that take one chroma row. `out`: `3 * width` bytes, `width` the luma row's
/// length; the chroma rows at least `width.div_ceil(2)` long.
pub fn rgb_row(y: &[u8], u1: &[u8], v1: &[u8], u2: Option<&[u8]>, v2: Option<&[u8]>, out: &mut [u8]) {
    row_of::<3>(y, u1, v1, u2, v2, out);
}

/// As `rgb_row`, for RGBA (`4 * width` bytes): each pixel's fourth byte is left as it is.
pub fn rgba_row(y: &[u8], u1: &[u8], v1: &[u8], u2: Option<&[u8]>, v2: Option<&[u8]>, out: &mut [u8]) {
    row_of::<4>(y, u1, v1, u2, v2, out);
}

#[inline(always)]
fn row_of<const BPP: usize>(y: &[u8], u1: &[u8], v1: &[u8], u2: Option<&[u8]>, v2: Option<&[u8]>, out: &mut [u8]) {
    let cw = y.len().div_ceil(2);
    let out = &mut out[..BPP * y.len()];
    match (u2, v2) {
        (Some(u2), Some(v2)) => {
            crate::lossy::yuv::fill_row_fancy_with_2_uv_rows::<BPP>(out, y, &u1[..cw], &u2[..cw], &v1[..cw], &v2[..cw])
        }
        _ => crate::lossy::yuv::fill_row_fancy_with_1_uv_row::<BPP>(out, y, &u1[..cw], &v1[..cw]),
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

    /// The lane filters against the scalar ones on `cases` random windows.
    pub fn lane_filters(cases: usize) -> Result<(), String> {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        for n in 0..cases {
            let mut w = FilterWin::default();
            // Smooth-ish windows (so that the filters fire), now and then rough.
            let (base, spread) = ((noise(&mut seed) % 256) as i32, [3, 12, 40, 256][n % 4]);
            for b in w.y.iter_mut().chain(w.u.iter_mut()).chain(w.v.iter_mut()) {
                *b = (base + (noise(&mut seed) % spread as u64) as i32 - spread / 2).clamp(0, 255) as u8;
            }
            let info = MbInfo {
                f_limit: (noise(&mut seed) % 136) as u8,
                f_ilevel: (noise(&mut seed) % 64) as u8,
                f_inner: noise(&mut seed) % 2 == 0,
                hev_thresh: (noise(&mut seed) % 3) as u8,
                ..MbInfo::default()
            };
            let (mb_x, mb_y) = ((noise(&mut seed) % 2) as usize, (noise(&mut seed) % 2) as usize);
            for filter in [Filter::Simple, Filter::Complex] {
                let (mut a, mut b) = (FilterWin { ..w }, FilterWin { ..w });
                filter_mb(&mut a, &info, mb_x, mb_y, filter);
                filter_mb_scalar(&mut b, &info, mb_x, mb_y, filter);
                if a.y != b.y || a.u != b.u || a.v != b.v {
                    return Err(format!("case {n}, {filter:?}, {info:?}, mb ({mb_x}, {mb_y})"));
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
