//! A WebP in a strip or tile of a TIFF (P6-F6): its red, green and blue, and
//! the opacity when the page has one, as they are.

use std::sync::atomic::AtomicI32;

use super::{colours, decode_vp8_into, demux, lossless, Demuxed, Laid, Lay};
use crate::anim::Rect;
use crate::error::Error;

/// The picture's width and height; None when there is none, or a moving one.
pub(crate) fn size(data: &[u8]) -> Option<(u32, u32)> {
    still(data).map(|d| (d.width, d.height))
}

fn still(data: &[u8]) -> Option<Demuxed> {
    demux(data).filter(|d| !d.animated)
}

/// The bytes it takes to decode one of `w` x `h` pixels, beside its samples.
pub(crate) fn memory(w: usize, h: usize) -> u128 {
    // (The two stages' rows; the opacity, and the pixels that a lossless one is made of.)
    w as u128 * h as u128 + (9 << 20) + super::on_the_way(w) as u128
}

/// The picture into `out`, `size`'s pixels of 3 or 4 bytes (`channels`).
pub(crate) fn samples(data: &[u8], out: &mut [u8], channels: usize, cancel: &AtomicI32, workers: usize) -> Result<(), Error> {
    let Some(d) = still(data) else { return Err(super::cant_read()) };
    let (w, h, image) = (d.width as usize, d.height as usize, &d.first);
    if out.len() != w * h * channels || (image.width, image.height) != (d.width, d.height) {
        return Err(super::cant_read());
    }
    let bits = &data[image.data.clone()];
    if image.lossless {
        let opaque = !image.has_alpha;
        return lossless(bits, image.width, image.height, cancel, &mut |y, rgba| {
            let out = &mut out[y * w * channels..][..rgba.len() / 4 * channels];
            if channels == 3 {
                colours(rgba, out);
                return;
            }
            out.copy_from_slice(rgba);
            if opaque {
                out.chunks_exact_mut(4).for_each(|p| p[3] = 255);
            }
        });
    }
    if channels == 3 {
        return decode_vp8_into(bits, out, Lay::Page(None), cancel, workers, &|_| {});
    }
    let alpha = match &image.alpha {
        Some(r) => Some(super::alpha_plane(&data[r.clone()], w, h, cancel)?),
        None => None,
    };
    let at = Rect { x: 0, y: 0, w: d.width, h: d.height };
    let laid = Laid { at, cw: w, alpha: alpha.as_deref(), over: false, cleared: Rect::default() };
    decode_vp8_into(bits, out, Lay::Canvas(&laid), cancel, workers, &|_| {})
}
