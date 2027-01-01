//! Windows' own JPEG XR codec: the frame copied in the file's own layout, and
//! what `rare/jxr.rs` makes of it. (In two layouts that jxrlib writes, 8-bit
//! RGBA and 32-bit float RGB, it finds no frame: GetFrameCount 0.) And, for
//! what neither reader takes, the frame through Windows' format converter.

use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicI32, Ordering};

use jxr_core::{DecodedSamples, PixelFormat, StorageKind};
use windows::core::{Interface, GUID, PWSTR};
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::StructuredStorage::{IPropertyBag2, PROPBAG2};

use super::super::{Array, Got, Read, Values};
use super::{blob, finish, told, Layout};
use crate::budget::Budget;
use crate::rare::jp2::wave::zeroes;
use crate::small::wic::{self, Failed};
use crate::small::{decodes, said, Refused};

/// What `how` calls it.
pub(crate) const NAME: &str = wic::NAME;

/// The words of a failure of Windows' codec.
fn failed(f: Failed) -> Refused {
    match f {
        Failed::Hresult(..) => said(wic::plain_failed(&f)),
        // a layout that isn't read: Windows' friendly name ("32bpp RGBA1010102")
        Failed::NotPorted(name) if name.contains("bpp") => said(format!("Windows' codec gives its pixels as {name}, which this viewer doesn't read")),
        Failed::NotPorted(why) => said(why),
        f => wic::refused(f),
    }
}

fn layout(g: &GUID) -> Option<Layout> {
    let mut id = [0; 16];
    id[..4].copy_from_slice(&g.data1.to_le_bytes());
    id[4..6].copy_from_slice(&g.data2.to_le_bytes());
    id[6..8].copy_from_slice(&g.data3.to_le_bytes());
    id[8..].copy_from_slice(&g.data4);
    Layout::of(&id)
}

fn bits(g: &GUID) -> Option<usize> {
    let l = layout(g)?;
    Some(if l.format.storage_kind() == StorageKind::BitPacked { 1 } else { l.stored() * 8 })
}

/// What the codec works in, besides the picture, of `w` x `h` pixels of 8-bit
/// colour, as measured from 0.7 to 25 megapixels: a copy of it all when that is no
/// more than 16 MB.
pub(super) fn holds(w: usize, h: usize) -> usize {
    let all = w * h * 3;
    (3 << 20) + 500 * w + if all <= 16 << 20 { all } else { 0 }
}

/// `jpegxr_decode`, by Windows' codec, and `_codec_jxr`.
pub(super) fn read(data: &[u8], budget: Budget) -> Read {
    told(data, budget)?;
    let room = |g: &GUID, w: usize, h: usize| {
        let l = layout(g).expect("bits() named it");
        // (Windows' bytes, and the numbers they are.)
        let as_told = l.stored() * if l.format.storage_kind().element_bytes() > 1 { 2 } else { 1 };
        decodes(w, h, w as u128 * h as u128 * as_told.max(l.peak(false)) as u128 + holds(w, h) as u128).map_err(|_| Failed::Memory)
    };
    let frame = wic::decode_native(data, bits, room, None).map_err(failed)?;
    let l = layout(&frame.native).expect("bits() named it");
    finish(data, &l, frame.width, frame.height, samples(l.format, frame.bytes)?, NAME)
}

/// An 8-bit colour picture into `out`, 8-bit RGB.
pub(super) fn straight(data: &[u8], out: &mut [u8]) -> Result<(), Refused> {
    let size = out.len();
    let room = |_: &GUID, w: usize, h: usize| {
        if w * h * 3 == size { Ok(()) } else { Err(Failed::NotPorted("the picture has another size than its file says".into())) }
    };
    let frame = wic::decode_native(data, |g| bits(g).filter(|_| layout(g).is_some_and(|l| l.straight())), room, Some(out)).map_err(failed)?;
    let l = layout(&frame.native).expect("bits() named it");
    let from = l.stored();
    let kept: [usize; 3] = std::array::from_fn(|k| l.pick()[k]);
    if from == 3 && kept != [0, 1, 2] {
        out.chunks_exact_mut(3).for_each(|p| p.swap(0, 2));
    } else if from > 3 {
        for (to, p) in out.chunks_exact_mut(3).zip(frame.bytes.chunks_exact(from)) {
            to.copy_from_slice(&kept.map(|k| p[k]));
        }
    }
    Ok(())
}

/// The bytes of a frame as what they are.
fn samples(format: PixelFormat, bytes: Vec<u8>) -> Result<DecodedSamples, Refused> {
    fn words<T, const N: usize>(bytes: Vec<u8>, of: impl Fn([u8; N]) -> T) -> Result<Vec<T>, Refused> {
        let mut out = Vec::new();
        out.try_reserve_exact(bytes.len() / N).map_err(|_| wic::refused(Failed::Memory))?;
        out.extend(bytes.chunks_exact(N).map(|b| of(b.try_into().expect("N bytes"))));
        Ok(out)
    }
    Ok(match format {
        PixelFormat::BitPacked(_) => DecodedSamples::BitPacked(bytes),
        PixelFormat::U8(_) => DecodedSamples::U8(bytes),
        PixelFormat::U16(_) => DecodedSamples::U16(words(bytes, u16::from_le_bytes)?),
        PixelFormat::I16(_) => DecodedSamples::I16(words(bytes, i16::from_le_bytes)?),
        PixelFormat::I32(_) => DecodedSamples::I32(words(bytes, i32::from_le_bytes)?),
        PixelFormat::F16(_) => DecodedSamples::F16(words(bytes, u16::from_le_bytes)?),
        PixelFormat::F32(_) => DecodedSamples::F32(words(bytes, f32::from_le_bytes)?),
        PixelFormat::Rgb555 => DecodedSamples::Rgb555(words(bytes, u16::from_le_bytes)?),
        PixelFormat::Rgb565 => DecodedSamples::Rgb565(words(bytes, u16::from_le_bytes)?),
        PixelFormat::Rgb101010 => DecodedSamples::Rgb101010(words(bytes, u32::from_le_bytes)?),
        PixelFormat::Rgbe => DecodedSamples::Rgbe(words(bytes, u32::from_le_bytes)?),
    })
}

/// `_read_wic` after imagecodecs gave up: Windows' codec through its
/// format converter, "JPEG XR via Windows codecs".
pub(super) fn converted(data: &[u8], budget: Budget) -> Read {
    told(data, budget)?;
    let (d, _) = wic::read_wic_words(data, ".jxr", budget)?;
    let values = match d.samples {
        crate::small::Samples::U8(v) => Values::U8(v),
        crate::small::Samples::U16(v) => Values::U16(v),
    };
    Ok(Got::new(Array { width: d.width, height: d.height, channels: d.channels, values }))
}

/// The picture of rows of 8-bit RGB or grey (`v`; its width, height and bytes
/// from row to row) as Windows' encoder codes it at `quality`, 0 to 1, and the
/// layout it says that is in. None when it can't, or `cancel` stopped it, which
/// it asks for between bands of rows; `rows_done` is told of each. (It writes
/// into memory as large as the picture. In a stream that grows, as Windows' own
/// for memory does, all that is there is copied again and again: 100 megapixels
/// of noise took more than six minutes.)
pub(crate) fn encoded(
    v: &[u8],
    [w, h, stride]: [usize; 3],
    grey: bool,
    quality: f32,
    cancel: &AtomicI32,
    rows_done: &(dyn Fn(u32) + Sync),
) -> Option<([u8; 16], Vec<u8>)> {
    /// A VARIANT of one float. (Windows' own type would link oleaut32.dll.)
    #[repr(C)]
    struct Float {
        kind: u16,
        _reserved: [u16; 3],
        value: f32,
        _rest: [u32; 3],
    }
    const VT_R4: u16 = 4;
    const BAND: usize = 256;
    let row = if grey { w } else { w * 3 };
    let made = wic::in_apartment(|ole, _| unsafe {
        let factory = ole.factory()?;
        let mut all = zeroes::<u8>(row * h + (64 << 10)).ok_or(Failed::Memory)?;
        let mut p = null_mut();
        wic::check("CreateStream", (factory.vtable().CreateStream)(factory.as_raw(), &mut p))?;
        let file = IWICStream::from_raw(p);
        let size = u32::try_from(all.len()).map_err(|_| Failed::Memory)?;
        wic::check("InitializeFromMemory", (file.vtable().InitializeFromMemory)(file.as_raw(), all.as_mut_ptr(), size))?;
        let mut p = null_mut();
        wic::check("CreateEncoder", (factory.vtable().CreateEncoder)(factory.as_raw(), &GUID_ContainerFormatWmp, null(), &mut p))?;
        let encoder = IWICBitmapEncoder::from_raw(p);
        let ev = encoder.vtable();
        wic::check("Initialize", (ev.Initialize)(encoder.as_raw(), file.as_raw(), WICBitmapEncoderNoCache))?;
        let (mut p, mut q) = (null_mut(), null_mut());
        wic::check("CreateNewFrame", (ev.CreateNewFrame)(encoder.as_raw(), &mut p, &mut q))?;
        let (frame, bag) = (IWICBitmapFrameEncode::from_raw(p), IPropertyBag2::from_raw(q));
        let mut name: Vec<u16> = "ImageQuality\0".encode_utf16().collect();
        let which = PROPBAG2 { pstrName: PWSTR(name.as_mut_ptr()), ..Default::default() };
        let quality = Float { kind: VT_R4, _reserved: [0; 3], value: quality, _rest: [0; 3] };
        wic::check("Write", (bag.vtable().Write)(bag.as_raw(), 1, &which, (&raw const quality).cast()))?;
        let fv = frame.vtable();
        wic::check("Initialize", (fv.Initialize)(frame.as_raw(), bag.as_raw()))?;
        wic::check("SetSize", (fv.SetSize)(frame.as_raw(), w as u32, h as u32))?;
        let mut layout = if grey { GUID_WICPixelFormat8bppGray } else { GUID_WICPixelFormat24bppRGB };
        let wanted = layout;
        wic::check("SetPixelFormat", (fv.SetPixelFormat)(frame.as_raw(), &mut layout))?;
        if layout != wanted {
            return Err(Failed::NotPorted("Windows' encoder takes no such pixels".into()));
        }
        let mut y = 0;
        while y < h {
            if cancel.load(Ordering::Acquire) != 0 {
                return Err(Failed::NotPorted("stopped".into()));
            }
            // (It wants all of every row's `stride`, and a crop's last row ends with its pixels.)
            let left = &v[y * stride..];
            let rows = BAND.min(h - y).min((left.len() / stride).max(1));
            let stride = stride.min(left.len());
            let part = &left[..rows * stride];
            wic::check("WritePixels", (fv.WritePixels)(frame.as_raw(), rows as u32, stride as u32, part.len() as u32, part.as_ptr()))?;
            y += rows;
            rows_done(y as u32);
        }
        wic::check("Commit", (fv.Commit)(frame.as_raw()))?;
        wic::check("Commit", (ev.Commit)(encoder.as_raw()))?;
        drop((frame, bag, encoder, file));
        Ok(all)
    });
    let mut file = made.ok()?;
    let id = blob(&file, 0xBC01, &[1])?.try_into().ok()?;
    let at = super::picture(&file)?;
    file.truncate(at.end);
    file.drain(..at.start);
    Some((id, file))
}
