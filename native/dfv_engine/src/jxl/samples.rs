//! A JPEG XL picture in a strip or tile of a TIFF (P6-F6): its samples as they
//! are, in the type that the page says.

use std::sync::atomic::{AtomicI32, Ordering};

use super::*;

/// The type of the page's samples.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Type {
    U8,
    U16,
    F16,
    F32,
}

impl Type {
    fn sample(self) -> (Sample, usize) {
        match self {
            Type::U8 => (Sample::U8, 1),
            Type::U16 => (Sample::U16, 2),
            Type::F16 => (Sample::F16, 2),
            Type::F32 => (Sample::F32, 4),
        }
    }
}

/// What reading a header may take.
const HEADER: usize = 16 << 20;

/// The picture's width and height.
pub(crate) fn size(data: &[u8]) -> Result<(u32, u32), Error> {
    with_memory(HEADER, |memory| {
        let dec = Decoder::new(data, DEC_BASIC_INFO, memory.clone(), None)?;
        dec.expect(DEC_BASIC_INFO)?;
        dec.basic_info().map(|info| (info.xsize, info.ysize))
    })
}

/// The bytes it may take to decode one of `samples` samples beside them: what a
/// sound picture asks for (`JxlWhole::decode_marking`).
pub(crate) fn memory(samples: u128) -> u128 {
    samples.saturating_mul(12).saturating_add(16 << 20)
}

/// The picture into `out`: `size`'s pixels, `channels` samples of `of` each.
/// libjxl may take `most` bytes.
pub(crate) fn samples(data: &[u8], out: &mut [u8], channels: usize, of: Type, most: usize, cancel: &AtomicI32, workers: usize) -> Result<(), Error> {
    let workers = Workers { most: workers, cancel, done: None, own: false };
    let got = with_memory(most, |memory| decode(data, out, channels, of, memory, &workers));
    if cancel.load(Ordering::Acquire) != 0 {
        return Err(Error::cancelled());
    }
    got
}

fn decode(data: &[u8], out: &mut [u8], channels: usize, of: Type, memory: &Arc<Memory>, workers: &Workers) -> Result<(), Failed> {
    let runner = workers.runner();
    let dec = Decoder::new(data, DEC_BASIC_INFO | DEC_FULL_IMAGE, memory.clone(), Some(&runner))?;
    let ok = |status: c_int, call: &str| if status == DEC_SUCCESS { Ok(()) } else { Err(returned(call, status)) };
    // SAFETY: a live decoder. (The page says what its colours are multiplied by.)
    ok(unsafe { JxlDecoderSetUnpremultiplyAlpha(dec.dec.dec, 0) }, "JxlDecoderSetUnpremultiplyAlpha")?;
    dec.expect(DEC_BASIC_INFO)?;
    let info = dec.basic_info()?;
    let ((sample, size), colours) = (of.sample(), info.num_color_channels as usize);
    if !(channels == colours || channels == colours + 1) {
        return Err(Failed::Said(format!("it has {colours} colours, and the page {channels} samples a pixel")));
    }
    if out.len() as u128 != info.xsize as u128 * info.ysize as u128 * (channels * size) as u128 {
        return Err(Failed::Said("the picture and the room for it differ in size".into()));
    }
    dec.expect(DEC_NEED_IMAGE_OUT_BUFFER)?;
    let format = lib::PixelFormat { num_channels: channels as u32, data_type: sample.data_type(), endianness: 0, align: 0 };
    // SAFETY: a live decoder, and `out` outlives it and has the size of these samples, as just checked.
    unsafe {
        ok(JxlDecoderSetImageOutBuffer(dec.dec.dec, &format, out.as_mut_ptr() as *mut c_void, out.len()), "JxlDecoderSetImageOutBuffer")?;
        if matches!(of, Type::U8 | Type::U16) {
            let depth = lib::BitDepth { kind: BIT_DEPTH_FROM_CODESTREAM, bits_per_sample: 0, exponent_bits_per_sample: 0 };
            ok(JxlDecoderSetImageOutBitDepth(dec.dec.dec, &depth), "JxlDecoderSetImageOutBitDepth")?;
        }
    }
    dec.expect(DEC_FULL_IMAGE)
}
