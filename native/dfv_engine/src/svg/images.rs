//! The pictures inside a drawing (`data:` addresses), read with the viewer's
//! own decoders. One that can't be read is left out; one named by a file or a
//! web address never gets here (`read.rs`).

use std::sync::atomic::AtomicI32;

use dfv_core::api;
use usvg::ImageKind;

use super::draw::there_is_ram;
use crate::error::{Error, ErrorKind};
use crate::jpeg::turbo::{Layout, Turbo};
use crate::jpeg::whole::decode_stored;
use crate::messages;
use crate::room::Room;
use crate::small::webp;

/// A picture, RGBA and premultiplied.
pub(super) struct Raster {
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// The file inside, for its place in memory.
pub(super) fn bytes(kind: &ImageKind) -> &Vec<u8> {
    static NONE: Vec<u8> = Vec::new();
    match kind {
        ImageKind::PNG(data) | ImageKind::JPEG(data) | ImageKind::GIF(data) | ImageKind::WEBP(data) => data,
        ImageKind::SVG(_) => &NONE,
    }
}

/// None: it can't be read. An error: there is no memory for it, or `stop`.
pub(super) fn decode(kind: &ImageKind, stop: &AtomicI32) -> Result<Option<Raster>, Error> {
    let data = &bytes(kind)[..];
    let read = match kind {
        ImageKind::PNG(_) => png(data, stop),
        ImageKind::JPEG(_) => jpeg(data),
        ImageKind::GIF(_) => gif(data),
        ImageKind::WEBP(_) => webp(data, stop),
        ImageKind::SVG(_) => Ok(None),
    };
    match read {
        Err(e) if matches!(e.kind, ErrorKind::Memory | ErrorKind::Cancelled) => Err(e),
        Ok(Some(raster)) => Ok(Some(raster)),
        // (A picture that couldn't be read for want of memory isn't one that can't be: P6-L11.)
        _ => {
            crate::work::next_reader();
            Ok(None)
        }
    }
}

/// The bytes a picture takes as long as it is kept and those it takes to be
/// decoded, by its header. (0, 0): it can't be read.
pub(super) fn takes(kind: &ImageKind) -> (u64, u64) {
    let data = &bytes(kind)[..];
    let size = match kind {
        ImageKind::PNG(_) => api::png_probe(data).ok().map(|head| (head.width, head.height, PNG)),
        ImageKind::JPEG(_) => Turbo::new().ok().and_then(|mut turbo| turbo.header(data).ok()).map(|head| (head.width, head.height, JPEG)),
        ImageKind::GIF(_) => gif_of(data).map(|(_, width, height)| (width, height, GIF)),
        ImageKind::WEBP(_) => webp::demux(data).map(|d| (d.width, d.height, WEBP)),
        ImageKind::SVG(_) => None,
    };
    let Some((width, height, per)) = size else { return (0, 0) };
    let pixels = width as u64 * height as u64;
    (pixels.saturating_mul(4), pixels.saturating_mul(per))
}

/// Bytes a pixel takes while its picture is decoded: a PNG that is clear in
/// places is read twice.
const PNG: u64 = 8;
const PNG_OPAQUE: u64 = 5;
const JPEG: u64 = 6;
const GIF: u64 = 5;
const WEBP: u64 = 12;

/// Room for `width` x `height` pixels of `per` bytes while they are decoded,
/// and the first of the buffers for them, of `first` bytes a pixel.
fn room(width: u32, height: u32, per: u64, first: u64) -> Result<(Room, Vec<u8>), Error> {
    let pixels = width as u64 * height as u64;
    let room = there_is_ram(pixels.saturating_mul(per))?;
    let n = usize::try_from(pixels * first).map_err(|_| Error::memory(messages::NO_MEMORY_TO_READ))?;
    let mut buf = Vec::new();
    // (What it grows to, `opaque`.)
    let most = usize::try_from(pixels * 4).map_err(|_| Error::memory(messages::NO_MEMORY_TO_READ))?;
    buf.try_reserve_exact(most).map_err(|_| Error::memory(messages::NO_MEMORY_TO_READ))?;
    buf.resize(n, 0);
    Ok((room, buf))
}

/// The reader that decodes any PNG lays it on a colour. Laid on black it is
/// `c * a / 255`, which is what is wanted; laid on white it is that and `255 -
/// a` more, both exactly.
fn png(data: &[u8], stop: &AtomicI32) -> Result<Option<Raster>, Error> {
    let head = match api::png_probe(data) {
        Ok(head) => head,
        Err(e) if e.code == dfv_core::ERR_MEMORY => return Err(Error::memory(messages::NO_MEMORY_TO_READ)),
        Err(_) => return Ok(None),
    };
    let (width, height) = (head.width, head.height);
    let clear = head.has_trns != 0 || matches!(head.color_type, 4 | 6);
    let on = |page: u8, out: &mut [u8]| {
        let mut going_on = |_: u32, _: u32| false;
        let row = width as usize * 3;
        match api::png_decode(data, out, row, width, height, [page; 3], 1, height.min(1 << 20) as i32, stop, &mut going_on) {
            Ok(_) => Ok(true),
            Err((e, _)) if e.code == dfv_core::CANCELLED => Err(Error::cancelled()),
            Err((e, _)) if e.code == dfv_core::ERR_MEMORY => Err(Error::memory(messages::NO_MEMORY_TO_READ)),
            // (Cut short or damaged: the rows there are.)
            Err((_, rows)) => Ok(rows > 0),
        }
    };
    let (_room, mut black) = room(width, height, if clear { PNG } else { PNG_OPAQUE }, 3)?;
    if !on(0, &mut black)? {
        return Ok(None);
    }
    if !clear {
        return Ok(Some(Raster { data: opaque(black), width, height }));
    }
    let mut white = Vec::new();
    white.try_reserve_exact(black.len()).map_err(|_| Error::memory(messages::NO_MEMORY_TO_READ))?;
    white.resize(black.len(), 0);
    if !on(255, &mut white)? {
        return Ok(None);
    }
    let pixels = black.len() / 3;
    black.resize(pixels * 4, 0);
    for i in (0..pixels).rev() {
        let [r, g, b] = [black[3 * i], black[3 * i + 1], black[3 * i + 2]];
        let a = 255u8.wrapping_add(r).wrapping_sub(white[3 * i]);
        black[4 * i..4 * i + 4].copy_from_slice(&[r, g, b, a]);
    }
    Ok(Some(Raster { data: black, width, height }))
}

/// RGB made RGBA, in place.
fn opaque(mut rgb: Vec<u8>) -> Vec<u8> {
    let pixels = rgb.len() / 3;
    rgb.resize(pixels * 4, 0);
    for i in (0..pixels).rev() {
        let [r, g, b] = [rgb[3 * i], rgb[3 * i + 1], rgb[3 * i + 2]];
        rgb[4 * i..4 * i + 4].copy_from_slice(&[r, g, b, 255]);
    }
    rgb
}

fn jpeg(data: &[u8]) -> Result<Option<Raster>, Error> {
    let Ok(mut turbo) = Turbo::new() else { return Ok(None) };
    let Ok(head) = turbo.header(data) else { return Ok(None) };
    let (width, height) = (head.width, head.height);
    let (_room, mut rgb) = room(width, height, JPEG, 3)?;
    if turbo.decode8(data, &mut rgb, width as usize * 3, Layout::Rgb).is_err() {
        // (Four colours, as printers have them.)
        let Ok((w, h, pixels)) = decode_stored(data) else { return Ok(None) };
        if (w, h) != (width, height) {
            return Ok(None);
        }
        rgb = pixels;
    }
    Ok(Some(Raster { data: opaque(rgb), width, height }))
}

/// A GIF's first picture, at its own size.
fn gif(data: &[u8]) -> Result<Option<Raster>, Error> {
    let Some((mut decoder, width, height)) = gif_of(data) else { return Ok(None) };
    let (_room, mut rgba) = room(width, height, GIF, 4)?;
    if decoder.read_into_buffer(&mut rgba).is_err() {
        return Ok(None);
    }
    premultiply(&mut rgba);
    Ok(Some(Raster { data: rgba, width, height }))
}

/// A GIF read up to its first picture, and the size of that.
fn gif_of(data: &[u8]) -> Option<(gif::Decoder<&[u8]>, u32, u32)> {
    let mut options = gif::DecodeOptions::new();
    options.set_color_output(gif::ColorOutput::RGBA);
    options.set_memory_limit(gif::MemoryLimit::Unlimited); // (`room`)
    let mut decoder = options.read_info(data).ok()?;
    let frame = decoder.next_frame_info().ok()??;
    let (width, height) = (u32::from(frame.width), u32::from(frame.height));
    Some((decoder, width, height))
}

/// A WebP's (first) picture.
fn webp(data: &[u8], stop: &AtomicI32) -> Result<Option<Raster>, Error> {
    let Some(demuxed) = webp::demux(data) else { return Ok(None) };
    let (width, height) = (demuxed.width, demuxed.height);
    let (_room, mut pixels) = room(width, height, WEBP, 4)?;
    webp::first_frame(data, &demuxed, &mut pixels, stop)?;
    premultiply(&mut pixels);
    Ok(Some(Raster { data: pixels, width, height }))
}

/// `c * a / 255`, rounded.
fn premultiply(rgba: &mut [u8]) {
    for p in rgba.chunks_exact_mut(4) {
        let a = p[3] as u32;
        if a != 255 {
            for c in &mut p[..3] {
                *c = ((*c as u32 * a * 2 + 255) / 510) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_are_multiplied_as_resvg_has_it() {
        for a in 0..=255u8 {
            let mut all: Vec<u8> = (0..=255u8).flat_map(|c| [c, c, c, a]).collect();
            premultiply(&mut all);
            for c in 0..=255u8 {
                let theirs = (c as f64 * (a as f64 / 255.0) + 0.5) as u8;
                assert_eq!(all[4 * c as usize], theirs, "{c} at {a}");
            }
        }
    }
}
