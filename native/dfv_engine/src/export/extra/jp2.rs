//! JPEG 2000 (PHASE6_DESIGN W4), 8 or 16 bits, with opacity or without. That
//! is a fourth component, which the channel definition box says it is, and it
//! is always coded without loss: a file with loss has two wavelets then.
//!
//! The encoder is the engine's own: OpenJPEG's takes two to six times as long,
//! as it goes through its memory for every step, codes the bit planes that are
//! then thrown away, and changes the colours on one thread. What is written
//! is what OpenJPEG writes as Python asks for it (`formats.jp2_settings`): one
//! tile, five splits, blocks of 64 x 64, the same quantiser and the same rule
//! for where blocks are cut off, so that a quality gives the same file size
//! and the same loss. Other than Python's:
//!
//! - lossless files have their colours mixed (T.800's reversible transform)
//!   where that makes them smaller: photos by 5 to 30 %. (Pictures of a few
//!   plain colours and very dark ones are larger so.) Python can't: OpenJPEG
//!   gives the mixed colours too few bits, and some pictures came back wrong.
//! - the profile, the resolution, EXIF, XMP and IPTC are written.
//!
//! With loss the colours of pixels that can't be seen would show in those beside
//! them: `rich::change::calm_unseen` has been over the picture before.

/// Makes `$name` run `$any` compiled for the instructions of CPUs since 2013
/// where there are such.
macro_rules! newer {
    ($name:ident, $newer:ident, $any:ident, <$($g:ident $(: $b:ident)?),*> $(const $c:ident)?, ($($a:ident: $t:ty),*) $(-> $r:ty)?) => {
        fn $name<$($g $(: $b)?,)* $(const $c: bool)?>($($a: $t),*) $(-> $r)? {
            #[cfg(target_arch = "x86_64")]
            {
                #[target_feature(enable = "avx2,bmi1,bmi2,lzcnt")]
                unsafe fn $newer<$($g $(: $b)?,)* $(const $c: bool)?>($($a: $t),*) $(-> $r)? {
                    $any::<$($g,)* $($c)?>($($a),*)
                }
                if dfv_core::api::cpu_level() >= 3 && is_x86_feature_detected!("bmi1") && is_x86_feature_detected!("bmi2") && is_x86_feature_detected!("lzcnt") {
                    // SAFETY: the CPU has them, as just asked.
                    return unsafe { $newer::<$($g,)* $($c)?>($($a),*) };
                }
            }
            $any::<$($g,)* $($c)?>($($a),*)
        }
    };
}

mod block;
pub mod loss;
mod packets;
mod tile;
mod wave;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

use super::pnm::start;
use super::{Out, Page, Pixels, io_refusal};
use crate::error::Error;
use crate::export::geometry::View;
use crate::export::tiff::Shape;
use crate::export::{jpeg, Refusal};
use crate::messages;
use crate::meta::wrap;
use crate::rare::jp2::wave::SPARE;
use crate::work::spread;
use tile::{Band, Coded, Order, Stop};
use wave::{Exact, How, Smooth, REGION_H, REGION_W};

pub const READY: bool = true;

/// Splits at most (OpenJPEG's 6 resolutions).
const LEVELS: usize = 5;
/// Bits above a band's own range (table A.28).
const GUARD: u32 = 2;

/// The L2 norms of the 9/7 wavelet's bands by how often the picture was split
/// (`opj_dwt_norms_real`; LL's begins with no split).
#[rustfmt::skip]
const NORMS: [[f64; 6]; 4] = [
    [1.000, 1.965, 4.177, 8.403, 16.90, 33.84],
    [0.0, 2.022, 3.989, 8.355, 17.04, 34.27],
    [0.0, 2.022, 3.989, 8.355, 17.04, 34.27],
    [0.0, 2.080, 3.865, 8.307, 17.18, 34.71],
];
/// Those of the irreversible colour transform (`opj_mct_norms_real`).
const COLOUR_NORMS: [f64; 3] = [1.732, 1.805, 1.573];

/// The quantiser's step for a band: 11 bits after the point and the power of
/// two (equation E-3), as `opj_dwt_encode_stepsize` rounds them.
fn step(band: (usize, usize)) -> (u32, i32) {
    let fixed = (8192.0 / NORMS[band.1][band.0]) as u32;
    let power = fixed.ilog2() as i32;
    let bits = if power > 11 { fixed >> (power - 11) } else { fixed << (11 - power) };
    (bits & 0x7FF, power - 13)
}

/// The pixels, or a part of them, read in place.
#[derive(Clone, Copy)]
pub struct Area<'a> {
    data: &'a [u8],
    stride: usize,
    w: u32,
    h: u32,
    shape: Shape,
}

impl<'a> Area<'a> {
    fn of(pixels: Pixels<'a>) -> Result<Area<'a>, Refusal> {
        Ok(match pixels {
            Pixels::Plain(v) => Area { data: v.data, stride: v.stride, w: v.w, h: v.h, shape: Shape::RGB8 },
            Pixels::Rich(p) if p.bits() <= 16 => {
                let shape = Shape { channels: p.channels(), bits: p.bits() as u16 };
                Area { data: p.samples.bytes(), stride: p.width as usize * shape.size(), w: p.width, h: p.height, shape }
            }
            Pixels::Rich(_) => return Err(Refusal::Words(Error::internal("this format takes no floats"))),
        })
    }

    fn crop(&self, x: u32, y: u32, w: u32, h: u32) -> Area<'a> {
        Area { data: &self.data[y as usize * self.stride + x as usize * self.shape.size()..], w, h, ..*self }
    }

    /// Its colours in 8 bits, made in `room` where they aren't.
    fn plain<'b>(&self, room: &'b mut Vec<u8>) -> View<'b>
    where
        'a: 'b,
    {
        let (w, size) = (self.w as usize, self.shape.size());
        if self.shape == Shape::RGB8 {
            return View { data: self.data, stride: self.stride, w: self.w, h: self.h };
        }
        for row in self.data.chunks(self.stride).take(self.h as usize) {
            for p in row[..w * size].chunks_exact(size) {
                room.extend(match self.shape.bits {
                    8 => [p[0], p[1], p[2]],
                    _ => [0, 1, 2].map(|c| wave::sample16(p, c) as u32).map(|v| ((v * 255 + 32_768) >> 16) as u8),
                });
            }
        }
        View { data: room, stride: w * 3, w: self.w, h: self.h }
    }

    fn deep(&self) -> bool {
        self.shape.bits > 8
    }
}

/// How the colours are coded, or the opacity.
#[derive(Clone, Copy, PartialEq)]
enum Way {
    /// The 9/7 wavelet, its colours mixed.
    Smooth,
    /// The 5/3 wavelet, exact, for so many bits, with the colours mixed or as
    /// they are.
    Exact { mixed: bool, bits: u32 },
}

impl Way {
    /// The exponent of a band (A.6.4): for the 5/3 wavelet its range, where
    /// mixed colours have a bit more than the picture; for the other how many
    /// steps make the whole range, whatever its bits.
    fn exponent(self, level: usize, orient: usize) -> u32 {
        match self {
            Way::Exact { mixed, bits } => bits + mixed as u32 + (orient as u32).count_ones(),
            Way::Smooth => (8 - step((level, orient)).1) as u32,
        }
    }

    /// The quantiser's marker from its style on (A.6.4).
    fn quantiser(self, levels: usize) -> Vec<u8> {
        let lossless = self != Way::Smooth;
        let mut quantiser = vec![(GUARD << 5) as u8 | if lossless { 0 } else { 2 }];
        for (level, orient) in [(levels, 0)].into_iter().chain((1..=levels).rev().flat_map(|l| [(l, 1), (l, 2), (l, 3)])) {
            let exponent = self.exponent(level, orient);
            if lossless {
                quantiser.push((exponent << 3) as u8);
            } else {
                quantiser.extend(((exponent << 11 | step((level, orient)).0) as u16).to_be_bytes());
            }
        }
        quantiser
    }
}

/// The picture coded without loss, in the numbers its depth needs.
fn exactly(order: &Order) -> Result<Coded, Stop> {
    if order.view.deep() {
        tile::encode::<Exact<i32>, false>(order, 0.0)
    } else {
        tile::encode::<Exact<i16>, false>(order, 0.0)
    }
}

pub fn write(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    write_with(page, None, out)
}

/// `write` for a picture put together of parts of another (`export::piece`): with
/// the error that a JPEG of that one has, `error`.
pub fn write_with(page: &Page, error: Option<f64>, out: &mut dyn Out) -> Result<(), Refusal> {
    let view = Area::of(page.pixels)?;
    let (w, h) = (view.w as usize, view.h as usize);
    if w == 0 || h == 0 {
        return Err(Refusal::Words(Error::internal("the picture has no pixels")));
    }
    if !crate::sys::room_for(0, SPARE) {
        return Err(refusal(Stop::Memory));
    }
    let lossless = page.lossless || page.quality >= 100;
    let levels = (w.min(h).ilog2() as usize).clamp(1, LEVELS);
    let bands = tile::bands(w, h, levels, if lossless { &|_, _| (1.0, [1.0; 3]) } else { &quantiser });
    let alpha = view.shape.channels == 4;
    // (The opacity comes last, a fourth of the work.)
    let colours_done = |rows: u32| (page.rows_done)(if alpha { (rows as u64 * 3 / 4) as u32 } else { rows });
    let order = Order { view, how: How::Mixed, levels, bands: &bands, threads: page.threads, cancel: page.cancel, rows_done: &colours_done };
    let (way, mut coded, steep) = if lossless { exact(&order).map_err(refusal)? } else { lossy(&order, page, error)? };
    if alpha {
        let rows_done = |rows: u32| (page.rows_done)((h as u64 * 3 / 4) as u32 + rows.div_ceil(4).min(view.h.div_ceil(4)));
        let order = Order { how: How::Cover, rows_done: &rows_done, ..order };
        let cover = exactly(&order).map_err(refusal)?.blocks;
        coded.blocks.try_reserve_exact(cover.len()).map_err(|_| refusal(Stop::Memory))?;
        coded.blocks.extend(cover);
    }
    let ways = [way, Way::Exact { mixed: false, bits: view.shape.bits as u32 }];
    let planes = |b: &Band, component: usize| ways[component / 3].exponent(b.level, b.orient) + GUARD - 1;
    let packets = packets::packets(&coded, &bands, (w, h), levels, &planes, steep).map_err(refusal)?;
    let bytes: u64 = packets.iter().map(|p| p.header.len() as u64 + p.blocks.iter().map(|b| b.1 as u64).sum::<u64>()).sum();
    let head = codestream(&view, levels, ways, bytes);
    let [before, after, last] = boxes(page, &view, head.len() as u64 + bytes + 2);
    start(out, &before)?;
    start(out, page.icc.unwrap_or_default())?;
    start(out, &after)?;
    for (head, block) in wrap::jp2(page.meta) {
        start(out, &head)?;
        start(out, block)?;
    }
    start(out, &last)?;
    start(out, &head)?;
    for packet in &packets {
        if jpeg::is_cancelled(page.cancel) {
            return Err(Refusal::Cancelled);
        }
        start(out, &packet.header)?;
        for &(at, n) in &packet.blocks {
            if let Some(b) = coded.blocks[at as usize].get() {
                out.write_all(&b.bytes[..n as usize]).map_err(io_refusal)?;
            }
        }
    }
    start(out, &[0xFF, 0xD9])
}

/// What a coefficient of a band is multiplied by for the 9/7 wavelet, and the
/// error in the picture, squared, that a step makes in each component.
fn quantiser(level: usize, orient: usize) -> (f32, [f64; 3]) {
    let (mantissa, power) = step((level, orient));
    let step = (1.0 + mantissa as f64 / 2048.0) * 2f64.powi(power);
    // (LL is what is left of LL, unscaled, after every split.)
    let scale = (1 << block::FINE) as f64 / step * wave::SCALES[orient] as f64 * (wave::SCALES[0] as f64).powi(level as i32 - 1);
    (scale as f32, COLOUR_NORMS.map(|c| (c * NORMS[orient][level] * step).powi(2)))
}

/// Coded without loss, the colours mixed or not, whichever makes the smaller
/// file: of a small picture both are made, of a large one an eighth at most,
/// here and there, is coded in both ways first.
fn exact(order: &Order) -> Result<(Way, Coded, Option<f64>), Stop> {
    let sizes = [AtomicU64::new(0), AtomicU64::new(0)];
    let coded = |order: &Order, k: usize| -> Result<Coded, Stop> {
        let coded = exactly(&Order { how: [How::Mixed, How::Apart][k], ..*order })?;
        let bytes = coded.blocks.iter().filter_map(OnceLock::get).map(|b| b.bytes.len() as u64).sum();
        sizes[k].fetch_add(bytes, Ordering::Relaxed);
        Ok(coded)
    };
    let better = || (sizes[1].load(Ordering::Relaxed) < sizes[0].load(Ordering::Relaxed)) as usize;
    let quiet = Order { rows_done: &|_| (), ..*order };
    let pixels = order.view.w as usize * order.view.h as usize;
    let parts = parts(&order.view, (pixels / (8 * PART.0 as usize * PART.1 as usize)).isqrt().min(4) as u32);
    let (k, coded) = if parts.len() < 4 {
        let both = [coded(order, 0)?, coded(&quiet, 1)?];
        (better(), both.into_iter().nth(better()))
    } else {
        let failed = OnceLock::new();
        spread(2 * parts.len(), order.threads, |k| {
            let part = parts[k / 2];
            let bands = tile::bands(part.w as usize, part.h as usize, order.levels, &|_, _| (1.0, [1.0; 3]));
            if let Err(stop) = coded(&Order { view: part, bands: &bands, threads: 1, ..quiet }, k % 2) {
                let _ = failed.set(stop);
            }
        });
        if let Some(stop) = failed.into_inner() {
            return Err(stop);
        }
        (better(), Some(coded(order, better())?))
    };
    let coded = coded.ok_or_else(|| Stop::Words(Error::internal("nothing was coded")))?;
    Ok((Way::Exact { mixed: k == 0, bits: order.view.shape.bits as u32 }, coded, None))
}

/// Coded with the `error` of a JPEG of the page's quality, less 2 dB
/// (`formats.jp2_level`), and how steep a block's last piece must be for it.
///
/// Most bit planes are not needed for that, and they are the ones that take
/// the time. So a small part of the picture is coded first: how steep its
/// last pieces are says which planes needn't be coded in the whole.
fn lossy(order: &Order, page: &Page, error: Option<f64>) -> Result<(Way, Coded, Option<f64>), Refusal> {
    let view = &order.view;
    let few = (view.w as u64 * view.h as u64) < 64 * PART.0 as u64 * PART.1 as u64;
    let tiles = if error.is_none() { loss::tiles(view) } else { Vec::new() };
    let parts = parts(view, if few { 0 } else { 4 });
    let errors: Vec<OnceLock<f64>> = tiles.iter().map(|_| OnceLock::new()).collect();
    let tried: Vec<OnceLock<Result<Coded, Stop>>> = parts.iter().map(|_| OnceLock::new()).collect();
    spread(tiles.len() + parts.len(), page.threads, |k| match k.checked_sub(tiles.len()) {
        None => {
            let _ = errors[k].set(loss::jpeg_error(&tiles[k].plain(&mut Vec::new()), page.quality.clamp(1, 100)));
        }
        Some(k) => {
            let part = parts[k];
            let bands = tile::bands(part.w as usize, part.h as usize, order.levels, &quantiser);
            let order = Order { view: part, bands: &bands, threads: 1, rows_done: &|_| (), ..*order };
            let _ = tried[k].set(tile::encode::<Smooth, true>(&order, 0.0));
        }
    });
    let mse = error.unwrap_or_else(|| errors.iter().filter_map(OnceLock::get).sum::<f64>() / tiles.len() as f64);
    let mse = (mse / 10f64.powf(0.2)).max(255.0 * 255.0 / 1e7);
    let allowed = |view: &Area| mse * 3.0 * view.w as f64 * view.h as f64;
    let mut coded = Vec::with_capacity(parts.len());
    for t in tried {
        coded.extend(t.into_inner().transpose().map_err(refusal)?);
    }
    let coded: Vec<_> = coded.iter().map(|c| &c.blocks[..]).collect();
    // (Of the smallest pieces that are needed photos' give 30 times the mean
    // error a byte or more, and plain noise's 10 times.)
    let guess = packets::steepness(&coded, parts.iter().map(allowed).sum()).map_err(refusal)?;
    let guess = guess.filter(|s| s.is_finite()).map(|s| s / 2.0);
    for (again, enough) in [guess, Some(5.0 * mse), Some(0.0)].into_iter().flatten().enumerate() {
        let order = if again == 0 { *order } else { Order { rows_done: &|_| (), ..*order } };
        let coded = tile::encode::<Smooth, true>(&order, enough).map_err(refusal)?;
        let steep = packets::steepness(&[&coded.blocks], allowed(view)).map_err(refusal)?;
        // (Else some that weren't coded may be needed.)
        if enough == 0.0 || steep.is_some_and(|s| s >= enough) {
            return Ok((Way::Smooth, coded, steep));
        }
    }
    unreachable!("the last one takes everything")
}

/// The size of a part that is tried first.
const PART: (u32, u32) = (REGION_W as u32 / 2, REGION_H as u32);

/// `side` x `side` parts of the picture, evenly spread; none of one too narrow.
fn parts<'a>(view: &Area<'a>, side: u32) -> Vec<Area<'a>> {
    let (w, h) = PART;
    if view.w < w || view.h < h {
        return Vec::new();
    }
    let at = |n: u32, size: u32, k: u32| ((n - size) as u64 * (2 * k as u64 + 1) / (2 * side as u64)) as u32;
    (0..side * side).map(|k| view.crop(at(view.w, w, k % side), at(view.h, h, k / side), w, h)).collect()
}

fn refusal(stop: Stop) -> Refusal {
    match stop {
        Stop::Cancelled => Refusal::Cancelled,
        Stop::Memory => Refusal::Words(Error::memory(messages::NO_MEMORY_SAVE)),
        Stop::Words(e) => Refusal::Words(e),
    }
}

/// The codestream up to the packets (annex A), of which there are `bytes`;
/// `ways`: the colours' and the opacity's.
fn codestream(view: &Area, levels: usize, ways: [Way; 2], bytes: u64) -> Vec<u8> {
    let Area { w, h, shape, .. } = *view;
    let [way, cover] = ways;
    let mut head = vec![0xFF, 0x4F];
    let mut marker = |code: u8, body: &[u8]| {
        head.extend([0xFF, code]);
        head.extend((body.len() as u16 + 2).to_be_bytes());
        head.extend(body);
    };
    // SIZ: the picture, one tile, the components.
    let mut size = vec![0, 0];
    for v in [w, h, 0, 0, w, h, 0, 0] {
        size.extend(v.to_be_bytes());
    }
    size.extend([0, shape.channels as u8]);
    size.extend([shape.bits as u8 - 1, 1, 1].repeat(shape.channels));
    marker(0x51, &size);
    // COD: resolution by resolution, one layer, the colours mixed or not;
    // blocks of 2^(4 + 2) samples on a side.
    let mixed = !matches!(way, Way::Exact { mixed: false, .. });
    marker(0x52, &[0, 2, 0, 1, mixed as u8, levels as u8, 4, 4, 0, (way != Way::Smooth) as u8]);
    marker(0x5C, &way.quantiser(levels));
    if shape.channels == 4 {
        // COC and QCC: the same of the opacity alone.
        marker(0x53, &[3, 0, levels as u8, 4, 4, 0, 1]);
        marker(0x5D, &[&[3], &cover.quantiser(levels)[..]].concat());
    }
    // SOT: the only part of the only tile. (0: up to the end.)
    let len = u32::try_from(bytes + 14).unwrap_or(0).to_be_bytes();
    marker(0x90, &[0, 0, len[0], len[1], len[2], len[3], 0, 1]);
    head.extend([0xFF, 0x93]);
    head
}

/// The boxes before the codestream of `bytes` (annex I): up to the profile, if
/// the page has one, after it, and what begins the codestream's own.
fn boxes(page: &Page, view: &Area, bytes: u64) -> [Vec<u8>; 3] {
    let Area { w, h, shape, .. } = *view;
    /// A box, of which `more` bytes follow elsewhere.
    fn put(name: &[u8; 4], body: &[u8], more: usize) -> Vec<u8> {
        let mut b = ((body.len() + more) as u32 + 8).to_be_bytes().to_vec();
        b.extend(name);
        b.extend(body);
        b
    }
    let profile = page.icc.map_or(0, <[u8]>::len);
    let mut head = put(b"ihdr", &[&h.to_be_bytes()[..], &w.to_be_bytes(), &[0, shape.channels as u8, shape.bits as u8 - 1, 7, 0, 0]].concat(), 0);
    // (sRGB, or the profile that follows.)
    head.extend(put(b"colr", if page.icc.is_none() { &[1, 0, 0, 0, 0, 0, 16] } else { &[2, 0, 0] }, profile));
    let mut after = Vec::new();
    if shape.channels == 4 {
        // What the four are: red, green, blue, and the opacity of all.
        after = put(b"cdef", &[0, 4, 0, 0, 0, 0, 0, 1, 0, 1, 0, 0, 0, 2, 0, 2, 0, 0, 0, 3, 0, 3, 0, 1, 0, 0], 0);
    }
    if let Some(ppi) = Some(page.ppi).filter(|p| p.is_finite() && (1.0..65535.0).contains(p)) {
        // Pixels a metre as a / b * 10^e: an inch is 254 / 10^4 of it.
        let (mut a, mut e) = (ppi, 4);
        while a.fract() != 0.0 && a * 10.0 < 65535.0 {
            (a, e) = (a * 10.0, e - 1);
        }
        let (a, b) = ((a.round() as u16).to_be_bytes(), 254u16.to_be_bytes());
        let v = [a[0], a[1], b[0], b[1], a[0], a[1], b[0], b[1], e as u8, e as u8];
        // Of the original, and for a display.
        after.extend(put(b"res ", &[put(b"resc", &v, 0), put(b"resd", &v, 0)].concat(), 0));
    }
    let mut before = put(b"jP  ", &[0x0D, 0x0A, 0x87, 0x0A], 0);
    before.extend(put(b"ftyp", b"jp2 \0\0\0\0jp2 ", 0));
    before.extend(put(b"jp2h", &head, profile + after.len()));
    let last = match u32::try_from(bytes + 8) {
        Ok(n) => [&n.to_be_bytes()[..], b"jp2c"].concat(),
        Err(_) => [&[0, 0, 0, 1][..], b"jp2c", &(bytes + 16).to_be_bytes()].concat(),
    };
    [before, after, last]
}
