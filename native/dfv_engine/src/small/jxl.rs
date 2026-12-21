//! JPEG XL, as Python reads it (`_codec_jxl`, formats.py:536-566, through
//! imagecodecs' libjxl), for the files whose pixels are fixed by the format
//! itself: lossless (modular, not XYB) 8-bit pictures tagged sRGB (or grey
//! with the sRGB curve), with at most one plain alpha channel, one frame,
//! upright. Their samples are whole numbers in the file, so any conforming
//! decoder gives the same ones; jxl-oxide (pure Rust) decodes them here.
//!
//! Everything else is left for later (needs_fallback): lossy (XYB) files,
//! where libjxl's own colour conversion and rounding make the 8-bit pixels;
//! VarDCT frames that are not XYB (a JPEG recompressed into JPEG XL) and
//! modular ones with filters, upsampling, noise, patches or splines;
//! other bit depths, other colour spaces and ICC profiles (Python passes the
//! profile on); extra channels; animations; turned pictures.

use super::{check_room, later, Decoded, Read, Samples};
use crate::budget::Budget;
use jxl_oxide::color::{ColourEncoding, ColourSpace, Primaries, TransferFunction, WhitePoint};
use jxl_oxide::image::BitDepth;
use jxl_oxide::{ExtraChannelType, JxlImage};

/// `_codec_jxl` for the files described above.
pub fn read(data: &[u8], budget: Budget) -> Read {
    let image = JxlImage::builder().read(data).map_err(|e| later(format!("jxl-oxide: {e}")))?;
    let meta = &image.image_header().metadata;
    if meta.xyb_encoded {
        return Err(later("a lossy (XYB) JPEG XL: libjxl's colour conversion makes its pixels"));
    }
    if !matches!(meta.bit_depth, BitDepth::IntegerSample { bits_per_sample: 8 }) {
        return Err(later("a JPEG XL of other than 8 bits a sample"));
    }
    let grey = match &meta.colour_encoding {
        ColourEncoding::Enum(e) if e.tf == TransferFunction::Srgb => match e.colour_space {
            ColourSpace::Grey => true,
            ColourSpace::Rgb if e.primaries == Primaries::Srgb && e.white_point == WhitePoint::D65 => false,
            _ => return Err(later("a JPEG XL in another colour space than sRGB")),
        },
        _ => return Err(later("a JPEG XL in another colour space than sRGB")),
    };
    let alpha = match meta.ec_info.as_slice() {
        [] => false,
        [ec] if matches!(ec.ty, ExtraChannelType::Alpha { alpha_associated: false })
            && matches!(ec.bit_depth, BitDepth::IntegerSample { bits_per_sample: 8 })
            && ec.dim_shift == 0 =>
        {
            true
        }
        _ => return Err(later("a JPEG XL with extra channels")),
    };
    if meta.animation.is_some() || meta.orientation != 1 {
        return Err(later("an animated or turned JPEG XL"));
    }
    let (w, h) = (image.width() as usize, image.height() as usize);
    let channels = if grey { 1 } else { 3 } + alpha as usize;
    check_room(w, h, channels, budget, "JPEG XL")?;
    if image.num_loaded_keyframes() == 0 {
        return Err(later("jxl-oxide: the file holds no whole frame"));
    }
    // Not XYB is not enough: a JPEG recompressed into JPEG XL is VarDCT in
    // YCbCr, and its pixels come from the decoder's own transforms and
    // rounding (jxl-oxide differs from libjxl by 1 level there). Only plain
    // modular frames, with no filter, upsampling or drawn features, hold the
    // samples themselves.
    for i in 0..image.num_loaded_frames() {
        let Some(frame) = image.frame(i) else { return Err(later("jxl-oxide: a frame is missing")) };
        let fh = frame.header();
        let rf = &fh.restoration_filter;
        if fh.encoding != jxl_oxide::frame::Encoding::Modular
            || fh.do_ycbcr
            || fh.upsampling != 1
            || fh.ec_upsampling.iter().any(|&u| u != 1)
            || rf.gab.enabled()
            || rf.epf.enabled()
            || fh.flags.noise()
            || fh.flags.patches()
            || fh.flags.splines()
        {
            return Err(later("a JPEG XL whose pixels the decoder computes (VarDCT, filters, upsampling or drawn features)"));
        }
    }
    let render = image.render_frame(0).map_err(|e| later(format!("jxl-oxide: {e}")))?;
    let fb = render.image_all_channels();
    if (fb.width(), fb.height(), fb.channels()) != (w, h, channels) {
        return Err(later("jxl-oxide: the frame is not the picture's size"));
    }
    // Whole 8-bit samples, as v / 255 in f32: back to the same whole numbers.
    let pixels = fb.buf().iter().map(|&v| (v * 255.0).round().clamp(0.0, 255.0) as u8).collect();
    Ok(Decoded { width: w, height: h, channels, samples: Samples::U8(pixels), warning: None })
}
