//! What a HEIC reader needs to know of an HEVC stream before it is decoded:
//! the sequence parameter set (SPS, ITU-T H.265 7.3.2.2 and annex E), from
//! the parameter sets an `hvcC` box holds (PHASE5_DESIGN 4.2, P5-2b).
//!
//! Only the header is read, never a coded picture. Anything cut short or out
//! of range gives None: the picture then goes through Windows' HEIF codec.

/// The facts of an SPS that say how its pictures are turned into RGB.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sps {
    /// 0 monochrome, 1 4:2:0, 2 4:2:2, 3 4:4:4.
    pub chroma_format: u32,
    /// The coded size, and the conformance window's offsets in luma samples.
    pub width: u32,
    pub height: u32,
    pub left: u32,
    pub right: u32,
    pub top: u32,
    pub bottom: u32,
    pub bit_depth_luma: u32,
    pub bit_depth_chroma: u32,
    /// The VUI's `video_full_range_flag`, when it has a video signal type.
    pub full_range: Option<bool>,
    /// The VUI's `colour_primaries`, `transfer_characteristics` and
    /// `matrix_coeffs`, when it has a colour description.
    pub primaries: Option<u8>,
    pub transfer: Option<u8>,
    pub matrix: Option<u8>,
    /// `chroma_sample_loc_type_top_field`: 0 (which an SPS that says nothing
    /// means, E.3.1) to 5.
    pub chroma_loc: u32,
}

/// The bits of a NAL unit, its emulation prevention bytes taken out.
struct Bits {
    d: Vec<u8>,
    at: usize,
}

impl Bits {
    /// `nal`'s payload after its two header bytes.
    fn new(nal: &[u8]) -> Bits {
        let mut d = Vec::with_capacity(nal.len());
        let mut zeros = 0;
        for &b in nal.get(2..).unwrap_or(&[]) {
            if zeros >= 2 && b == 3 {
                zeros = 0;
                continue;
            }
            zeros = if b == 0 { zeros + 1 } else { 0 };
            d.push(b);
        }
        Bits { d, at: 0 }
    }

    fn u(&mut self, n: usize) -> Option<u32> {
        let mut v = 0u32;
        for _ in 0..n {
            let b = *self.d.get(self.at >> 3)?;
            v = v << 1 | u32::from(b >> (7 - (self.at & 7)) & 1);
            self.at += 1;
        }
        Some(v)
    }

    fn flag(&mut self) -> Option<bool> {
        Some(self.u(1)? == 1)
    }

    fn skip(&mut self, n: usize) -> Option<()> {
        self.at += n;
        (self.at <= self.d.len() * 8).then_some(())
    }

    /// `ue(v)`: at most 32 bits.
    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while !self.flag()? {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        Some((1u32 << zeros) - 1 + self.u(zeros)?)
    }

    /// `ue(v)` that may be at most `most`.
    fn ue_to(&mut self, most: u32) -> Option<u32> {
        self.ue().filter(|&v| v <= most)
    }
}

/// The NAL units of `head`, which has a start code of four bytes before each.
pub(super) fn parameter_sets(head: &[u8]) -> Vec<&[u8]> {
    let starts: Vec<usize> = head.windows(4).enumerate().filter(|(_, w)| *w == [0, 0, 0, 1]).map(|(i, _)| i).collect();
    let ends = starts.iter().skip(1).copied().chain([head.len()]);
    starts.iter().zip(ends).map(|(&from, to)| &head[from + 4..to]).filter(|n| !n.is_empty()).collect()
}

/// The pixels of a picture as it is coded, by the parameter sets `head`: more than
/// it shows where a window cuts some off. The most where they are several.
pub(super) fn coded_pixels(head: &[u8]) -> Option<u64> {
    parameter_sets(head).into_iter().filter_map(sps).map(|s| u64::from(s.width) * u64::from(s.height)).max()
}

/// The SPS in `nal` (a whole NAL unit of type 33).
pub fn sps(nal: &[u8]) -> Option<Sps> {
    if nal.first()? >> 1 & 63 != 33 {
        return None;
    }
    let b = &mut Bits::new(nal);
    b.skip(4)?; // sps_video_parameter_set_id
    let sub_layers = b.u(3)?; // sps_max_sub_layers_minus1
    b.skip(1)?;
    // profile_tier_level(1, sub_layers)
    b.skip(88 + 8)?;
    let mut present = [(false, false); 8];
    for p in present.iter_mut().take(sub_layers as usize) {
        *p = (b.flag()?, b.flag()?);
    }
    if sub_layers > 0 {
        b.skip(2 * (8 - sub_layers as usize))?;
    }
    for p in present.iter().take(sub_layers as usize) {
        b.skip(if p.0 { 88 } else { 0 } + if p.1 { 8 } else { 0 })?;
    }
    b.ue_to(15)?; // sps_seq_parameter_set_id
    let chroma_format = b.ue_to(3)?;
    if chroma_format == 3 {
        b.skip(1)?; // separate_colour_plane_flag
    }
    let (width, height) = (b.ue_to(1 << 16)?, b.ue_to(1 << 16)?);
    let (mut left, mut right, mut top, mut bottom) = (0, 0, 0, 0);
    if b.flag()? {
        let sub_w = if chroma_format == 1 || chroma_format == 2 { 2 } else { 1 };
        let sub_h = if chroma_format == 1 { 2 } else { 1 };
        left = b.ue_to(width)? * sub_w;
        right = b.ue_to(width)? * sub_w;
        top = b.ue_to(height)? * sub_h;
        bottom = b.ue_to(height)? * sub_h;
        if left + right >= width || top + bottom >= height {
            return None;
        }
    }
    let (bit_depth_luma, bit_depth_chroma) = (b.ue_to(8)? + 8, b.ue_to(8)? + 8);
    let poc_bits = b.ue_to(12)? + 4;
    let all_layers = b.flag()?;
    for _ in if all_layers { 0 } else { sub_layers }..=sub_layers {
        b.ue()?;
        b.ue()?;
        b.ue()?;
    }
    for _ in 0..6 {
        b.ue()?; // block and transform sizes, transform depths
    }
    if b.flag()? && b.flag()? {
        scaling_list_data(b)?;
    }
    b.skip(2)?; // amp_enabled_flag, sample_adaptive_offset_enabled_flag
    if b.flag()? {
        b.skip(8)?; // pcm sample bit depths
        b.ue()?;
        b.ue()?;
        b.skip(1)?;
    }
    let sets = b.ue_to(64)? as usize;
    let mut deltas = Vec::with_capacity(sets);
    for i in 0..sets {
        let n = if i > 0 && b.flag()? {
            // Predicted from the set before it.
            b.skip(1)?;
            b.ue()?;
            let mut n = 0;
            for _ in 0..=deltas[i - 1] {
                let used = b.flag()?;
                if used || b.flag()? {
                    n += 1;
                }
            }
            n
        } else {
            let n = b.ue_to(16)? + b.ue_to(16)?;
            for _ in 0..n {
                b.ue()?;
                b.skip(1)?;
            }
            n
        };
        deltas.push(n);
    }
    if b.flag()? {
        for _ in 0..b.ue_to(32)? {
            b.skip(poc_bits as usize + 1)?; // long-term reference pictures
        }
    }
    b.skip(2)?; // sps_temporal_mvp_enabled_flag, strong_intra_smoothing_enabled_flag
    let mut out = Sps {
        chroma_format,
        width,
        height,
        left,
        right,
        top,
        bottom,
        bit_depth_luma,
        bit_depth_chroma,
        full_range: None,
        primaries: None,
        transfer: None,
        matrix: None,
        chroma_loc: 0,
    };
    if b.flag()? {
        // vui_parameters, as far as the chroma's place
        if b.flag()? && b.u(8)? == 255 {
            b.skip(32)?; // the sample aspect ratio
        }
        if b.flag()? {
            b.skip(1)?; // overscan
        }
        if b.flag()? {
            b.skip(3)?; // video_format
            out.full_range = Some(b.flag()?);
            if b.flag()? {
                out.primaries = Some(b.u(8)? as u8);
                out.transfer = Some(b.u(8)? as u8);
                out.matrix = Some(b.u(8)? as u8);
            }
        }
        if b.flag()? {
            out.chroma_loc = b.ue_to(5)?;
        }
    }
    Some(out)
}

/// `scaling_list_data()`, passed over.
fn scaling_list_data(b: &mut Bits) -> Option<()> {
    for size in 0..4u32 {
        for _ in 0..if size == 3 { 2 } else { 6 } {
            if !b.flag()? {
                b.ue()?;
                continue;
            }
            if size > 1 {
                b.ue()?;
            }
            for _ in 0..64.min(1 << (4 + (size << 1))) {
                b.ue()?; // (se(v) takes the bits ue(v) takes)
            }
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bits_and_golomb_codes() {
        let b = &mut Bits::new(&[0, 0, 0b1010_0110, 0b0100_0010, 0b1000_0000]);
        assert_eq!((b.ue(), b.ue(), b.ue(), b.ue()), (Some(0), Some(1), Some(2), Some(3)));
        assert_eq!(b.at, 1 + 3 + 3 + 5);
        // Emulation prevention: 00 00 03 01 is 00 00 01.
        assert_eq!(Bits::new(&[66, 1, 0, 0, 3, 1, 0, 0, 3]).d, [0, 0, 1, 0, 0]);
        // Past the end, and a code too long.
        assert_eq!(Bits::new(&[0, 0, 0xff]).u(9), None);
        assert_eq!(Bits::new(&[0, 0, 0, 1, 0, 1, 0, 1, 0xff]).ue_to(1), None);
        assert_eq!(Bits::new(&[0, 0, 1, 1]).skip(17), None);
    }

    /// An SPS written bit by bit: 4:2:0, 1024 x 768 less a 6 x 4 window at
    /// the right and bottom, two reference picture sets (the second
    /// predicted), a VUI with limited range, BT.709 and chroma at type 1.
    #[test]
    fn a_whole_sps() {
        struct W(Vec<bool>);
        impl W {
            fn u(&mut self, n: usize, v: u32) -> &mut W {
                for i in (0..n).rev() {
                    self.0.push(v >> i & 1 == 1);
                }
                self
            }
            fn ue(&mut self, v: u32) -> &mut W {
                let n = 32 - (v + 1).leading_zeros() as usize;
                self.u(n - 1, 0).u(n, v + 1)
            }
        }
        let make = |vui: bool| {
            let mut w = W(Vec::new());
            w.u(4, 0).u(3, 0).u(1, 1).u(32, 0x0160_0000).u(32, 0x9000_0000).u(24, 0).u(8, 93);
            w.ue(0).ue(1).ue(1024).ue(768);
            w.u(1, 1).ue(0).ue(3).ue(0).ue(2);
            w.ue(0).ue(0).ue(4).u(1, 1).ue(4).ue(0).ue(0);
            w.ue(0).ue(3).ue(0).ue(3).ue(0).ue(0);
            w.u(1, 0).u(2, 0).u(1, 0);
            w.ue(2).ue(1).ue(0).ue(0).u(1, 1); // set 0: one picture
            w.u(1, 1).u(1, 0).ue(0).u(1, 1).u(1, 0).u(1, 1); // set 1, from it
            w.u(1, 0).u(2, 0);
            if vui {
                w.u(1, 1).u(1, 0).u(1, 0).u(1, 1).u(3, 5).u(1, 0).u(1, 1).u(8, 12).u(8, 13).u(8, 1).u(1, 1).ue(1).ue(1);
            } else {
                w.u(1, 0);
            }
            w.u(1, 1);
            let mut nal = vec![66, 1];
            for c in w.0.chunks(8) {
                let b = c.iter().enumerate().fold(0u8, |a, (i, &v)| a | (v as u8) << (7 - i));
                if nal.len() > 3 && nal[nal.len() - 2..] == [0, 0] && b < 4 {
                    nal.push(3);
                }
                nal.push(b);
            }
            nal
        };
        let plain = Sps {
            chroma_format: 1,
            width: 1024,
            height: 768,
            left: 0,
            right: 6,
            top: 0,
            bottom: 4,
            bit_depth_luma: 8,
            bit_depth_chroma: 8,
            full_range: None,
            primaries: None,
            transfer: None,
            matrix: None,
            chroma_loc: 0,
        };
        assert_eq!(sps(&make(false)), Some(plain));
        let nal = make(true);
        assert_eq!(sps(&nal), Some(Sps { full_range: Some(false), primaries: Some(12), transfer: Some(13), matrix: Some(1), chroma_loc: 1, ..plain }));
        // Cut anywhere, never a panic, and None while a field is missing.
        for n in 0..nal.len() - 2 {
            assert_eq!(sps(&nal[..n]), None, "{n} bytes");
        }
        assert_eq!(sps(&[64, 1, 2, 3]), None, "a VPS");
    }
}
