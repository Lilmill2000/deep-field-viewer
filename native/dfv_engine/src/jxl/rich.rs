//! A JPEG XL picture for the rich road (`Whole::rich`, P6-E6): with its
//! opacity, whole numbers over 8 bits in 16, floats as they are for a target
//! that takes them, else as display values of 16 bits. libjxl gives the
//! samples as it does for the frame; other extra channels than the opacity are
//! left, as there.

use std::ffi::c_void;
use std::marker::PhantomData;
use std::sync::atomic::AtomicI32;

use super::{across, Head, Ink, JxlWhole, Sample, Taker};
use crate::budget::{or_with_fewer, Budget};
use crate::colour::nclx::Light;
use crate::error::Error;
use crate::rare::tone::{srgb_curve, Tone};
use crate::rich::read::blank;
use crate::rich::resize::to_srgb16;
use crate::rich::{Got, More};
use crate::room;
use crate::sniff::Kind;

/// What `read` gives of the picture.
pub(super) fn more(head: &Head) -> Option<More> {
    let bits = match head.sample {
        // (HDR of 8 bits becomes more, but isn't saved with more for that.)
        Sample::U16 if head.own.is_some() && head.shown_bits <= 8 && !head.alpha => 8,
        Sample::U8 => 8,
        Sample::U16 => 16,
        // (Light of other primaries comes in floats, whatever the file has.)
        Sample::F32 if head.depth <= 16 && head.whole => 16,
        Sample::F16 | Sample::F32 => 32,
    };
    (head.alpha || bits > 8).then_some(More { alpha: head.alpha, bits, brightened: false, measured: Some(false) })
}

pub(super) fn read(file: &JxlWhole, more: More, floats: bool, budget: Budget, cancel: &AtomicI32) -> Result<Got, Error> {
    let head = &file.head;
    let bits = if more.bits == 32 && !floats { 16 } else { more.bits };
    let mut picture = blank(Kind::JpegXl, 1, (head.width, head.height), more.alpha, bits, 0, budget)?;
    let px = picture.channels();
    let to = picture.samples.bytes_mut();
    let left = file.left(head.width as usize * head.height as usize * px, to.len());
    let sheet = Sheet {
        width: head.width as usize,
        height: head.height as usize,
        channels: if head.grey { 1 } else { 3 } + head.alpha as usize,
        px,
        made: match more.bits {
            _ if head.own.is_some() => {
                let (corners, curve) = head.own.expect("just seen");
                Made::Own(Box::new(Light::between(corners, curve)))
            }
            16 if head.across.is_some() => Made::Shown(true),
            8 => Made::Bytes(bytes(Ink::of(head, head.tone())), bytes(Ink::of(head, Tone { linear: Some(false), ..head.tone() }))),
            16 => Made::Words(words(head.depth, head.linear)?, words(head.depth, false)?),
            _ if floats => Made::Floats,
            _ => Made::Shown(head.linear),
        },
        across: head.across,
        size: px * bits as usize / 8,
        out: to.as_mut_ptr(),
        _out: PhantomData,
    };
    let sample = if more.bits == 32 || head.across.is_some() { Sample::F32 } else { head.sample };
    let taker = Taker { channels: sheet.channels, sample, run: sheet_run, user: &sheet as *const Sheet as *mut c_void };
    // SAFETY: the sheet outlives the call; its callback writes to a run's own pixels alone.
    or_with_fewer(budget.workers, cancel, |workers| unsafe { file.decode(&taker, left, cancel, workers) }, || ())?;
    Ok(Got { picture, light: floats && more.bits == 32 && head.linear, mixes_light: false })
}

/// What each sample of 8 bits becomes.
fn bytes(ink: Ink) -> Vec<u8> {
    match ink {
        Ink::Table(t) => t,
        _ => (0..=255).collect(),
    }
}

/// What each whole number of `depth` bits becomes in 16; `light`: by sRGB's curve.
fn words(depth: u32, light: bool) -> Result<Vec<u16>, Error> {
    let most = (1u32 << depth) - 1;
    let shown = |x: f64| if light { srgb_curve(x) } else { x };
    room::collected(1 << 16, (0..=65535u32).map(|v| (shown(v.min(most) as f64 / most as f64) * 65535.0 + 0.5) as u16))
}

/// What becomes of the samples: of the colours, and of the opacity.
enum Made {
    Bytes(Vec<u8>, Vec<u8>),
    Words(Vec<u16>, Vec<u16>),
    /// As they are.
    Floats,
    /// Display values; true: they count light.
    Shown(bool),
    /// `Head::own`'s numbers of 16 bits.
    Own(Box<Light>),
}

/// The picture that libjxl's runs go into.
struct Sheet<'a> {
    width: usize,
    height: usize,
    /// Samples a pixel as they come, and in the picture (whose pixels have `size` bytes).
    channels: usize,
    px: usize,
    size: usize,
    made: Made,
    /// Of floats: `Head::across`.
    across: Option<[[f32; 3]; 3]>,
    out: *mut u8,
    _out: PhantomData<&'a mut [u8]>,
}

impl Sheet<'_> {
    /// Pixels of light in the file's primaries, in sRGB's.
    fn to_srgb(&self, line: &mut [f32]) {
        if let Some(m) = &self.across {
            for px in line.chunks_exact_mut(self.px) {
                let light = across(m, [px[0], px[1], px[2]]);
                px[..3].copy_from_slice(&light);
            }
        }
    }
}

/// One run of `count` pixels from (`x`, `y`) on.
unsafe extern "C" fn sheet_run(run: *mut c_void, _thread: usize, x: usize, y: usize, count: usize, pixels: *const c_void) {
    // SAFETY: as `canvas_run`: `run` is the `Sheet` given with the callback, the
    // `count` pixels are of the format asked for, and no two runs share any. The
    // picture's samples lie as their kind wants it.
    unsafe {
        let sheet = &*(run as *const Sheet);
        if y >= sheet.height || x >= sheet.width || count > sheet.width - x {
            return;
        }
        let (c, px, samples) = (sheet.channels, sheet.px, count * sheet.channels);
        let out = sheet.out.add((y * sheet.width + x) * sheet.size);
        match &sheet.made {
            Made::Bytes(ink, cover) => {
                let v = std::slice::from_raw_parts(pixels as *const u8, samples);
                arrange(v, c, std::slice::from_raw_parts_mut(out, count * px), px, |v| ink[v as usize], |v| cover[v as usize]);
            }
            Made::Words(ink, cover) => {
                let v = std::slice::from_raw_parts(pixels as *const u16, samples);
                let out = std::slice::from_raw_parts_mut(out as *mut u16, count * px);
                arrange(v, c, out, px, |v| ink[v as usize], |v| cover[v as usize]);
            }
            Made::Own(light) => {
                let v = std::slice::from_raw_parts(pixels as *const u16, samples);
                let out = std::slice::from_raw_parts_mut(out as *mut u16, count * px);
                arrange(v, c, out, px, |v| v, |v| v);
                for px in out.chunks_exact_mut(px) {
                    let shown = light.one_deep([px[0], px[1], px[2]]);
                    px[..3].copy_from_slice(&shown);
                }
            }
            Made::Floats => {
                let v = std::slice::from_raw_parts(pixels as *const f32, samples);
                let out = std::slice::from_raw_parts_mut(out as *mut f32, count * px);
                arrange(v, c, out, px, |v| v, |v| v);
                sheet.to_srgb(out);
            }
            Made::Shown(light) => {
                let v = std::slice::from_raw_parts(pixels as *const f32, samples);
                let out = std::slice::from_raw_parts_mut(out as *mut u16, count * px);
                if !light {
                    let level = |v: f32| (v.clamp(0.0, 1.0) * 65535.0 + 0.5) as u16;
                    return arrange(v, c, out, px, level, level);
                }
                let mut line = [0f32; 256 * 4];
                for (v, out) in v.chunks(256 * c).zip(out.chunks_mut(256 * px)) {
                    let line = &mut line[..out.len()];
                    arrange(v, c, line, px, |v| v, |v| v);
                    sheet.to_srgb(line);
                    to_srgb16(line, px == 4, out);
                }
            }
        }
    }
}

/// Pixels of `c` samples each as RGB or RGBA (`px` 3 or 4).
#[inline(always)]
fn arrange<T: Copy, D: Copy>(from: &[T], c: usize, to: &mut [D], px: usize, ink: impl Fn(T) -> D, cover: impl Fn(T) -> D) {
    match (c, px) {
        (3, 3) => to.iter_mut().zip(from).for_each(|(d, s)| *d = ink(*s)),
        (4, 4) => to.chunks_exact_mut(4).zip(from.chunks_exact(4)).for_each(|(d, s)| d.copy_from_slice(&[ink(s[0]), ink(s[1]), ink(s[2]), cover(s[3])])),
        (2, 4) => to.chunks_exact_mut(4).zip(from.chunks_exact(2)).for_each(|(d, s)| d.copy_from_slice(&[ink(s[0]), ink(s[0]), ink(s[0]), cover(s[1])])),
        _ => to.chunks_exact_mut(px).zip(from.chunks_exact(c)).for_each(|(d, s)| d[..3].fill(ink(s[0]))),
    }
}
