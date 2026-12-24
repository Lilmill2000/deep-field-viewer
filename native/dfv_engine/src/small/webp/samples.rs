//! A WebP in a strip or tile of a TIFF (P6-F6): its red, green and blue, and
//! the opacity when the page has one, as they are.

use std::sync::atomic::AtomicI32;

use super::{decode_vp8_into, demux, dfv, undecoded, Demuxed, Laid, Lay};
use crate::anim::{self, Rect};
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
    // (The two stages' rows; an opacity is unpacked in RGBA, or a lossless RGB is.)
    w as u128 * h as u128 * 4 + super::on_the_way(w) as u128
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
        if channels == 4 {
            dfv::decode_lossless(bits, image.width, image.height, out).map_err(undecoded)?;
            if opaque {
                out.chunks_exact_mut(4).for_each(|p| p[3] = 255);
            }
            return Ok(());
        }
        let mut rgba = anim::zeroed(w * h * 4)?;
        dfv::decode_lossless(bits, image.width, image.height, &mut rgba).map_err(undecoded)?;
        out.chunks_exact_mut(3).zip(rgba.chunks_exact(4)).for_each(|(o, p)| o.copy_from_slice(&p[..3]));
        return Ok(());
    }
    if channels == 3 {
        return decode_vp8_into(bits, out, Lay::Page(None), cancel, workers, &|_| {});
    }
    let alpha = match &image.alpha {
        Some(r) => Some(super::alpha_plane(&data[r.clone()], w, h)?),
        None => None,
    };
    let at = Rect { x: 0, y: 0, w: d.width, h: d.height };
    let laid = Laid { at, cw: w, alpha: alpha.as_deref(), over: false, cleared: Rect::default() };
    decode_vp8_into(bits, out, Lay::Canvas(&laid), cancel, workers, &|_| {})
}
