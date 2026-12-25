//! XCF, GIMP's own files, as "devel-docs/xcf.txt" describes them, to the version
//! that GIMP 2.10 writes: the layers that are visible, laid on each other by
//! their opacities, masks and the plain modes (normal, multiply, screen,
//! difference, addition, subtract, darken only, lighten only; the old ones and
//! those of 2.10, in the light the file names). A group is shown by the picture
//! of it that the file has. Anything else is refused, and named.
//!
//! A layer lies in tiles of 64 x 64 pixels that can be read in any order: the
//! picture is made 64 rows at a time by several threads.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, PoisonError};

use libz_rs_sys as z;

use super::super::legacy::rows::{be32, room};
use super::super::tone::srgb_curve;
use super::super::{incomplete, zeroed, Array, Got, Read, Values};
use crate::budget::Budget;
use crate::messages;
use crate::room::or_left_out;
use crate::small::{said, Refused};
use crate::tiff::strips::Inflater;
use crate::work::{spread, workers_for_in, COPY_BYTES};

const NAME: &str = "XCF";
const SIDE: usize = 64;
/// The most pixels a side that GIMP makes.
const MOST: usize = 1 << 19;

pub fn is(head: &[u8]) -> bool {
    head.starts_with(b"gimp xcf ")
}

/// The numbers of a property list that matter here.
const END: usize = 0;
const COLOUR_MAP: usize = 1;
const FLOATING: usize = 5;
const OPACITY: usize = 6;
const MODE: usize = 7;
const VISIBLE: usize = 8;
const APPLY_MASK: usize = 11;
const OFFSETS: usize = 15;
const COMPRESSION: usize = 17;
const PARASITES: usize = 21;
const ITEM_PATH: usize = 30;
const FLOAT_OPACITY: usize = 33;
const COMPOSITE_MODE: usize = 35;
const COMPOSITE_SPACE: usize = 36;
const BLEND_SPACE: usize = 37;

/// Numbers and places, one after the other.
struct Walk<'a> {
    data: &'a [u8],
    at: usize,
    /// Places take 64 bits.
    long: bool,
}

impl<'a> Walk<'a> {
    fn number(&mut self) -> Result<usize, Refused> {
        let v = be32(self.data, self.at).ok_or_else(cut)?;
        self.at += 4;
        Ok(v)
    }

    /// 0: there is none, or no more.
    fn place(&mut self) -> Result<usize, Refused> {
        let high = if self.long { self.number()? } else { 0 };
        Ok(high << 32 | self.number()?)
    }

    fn bytes(&mut self, n: usize) -> Result<&'a [u8], Refused> {
        let v = self.data.get(self.at..self.at.saturating_add(n)).ok_or_else(cut)?;
        self.at += n;
        Ok(v)
    }

    fn there(&self, at: usize) -> Walk<'a> {
        Walk { at, ..*self }
    }

    /// The next of the properties: its number, and what it says.
    fn property(&mut self) -> Result<Option<(usize, &'a [u8])>, Refused> {
        let (what, len) = (self.number()?, self.number()?);
        // (GIMP once wrote a wrong length here.)
        let len = if what == COLOUR_MAP { 4 + be32(self.data, self.at).ok_or_else(cut)?.min(256) * 3 } else { len };
        let says = self.bytes(len)?;
        Ok((what != END).then_some((what, says)))
    }
}

fn cut() -> Refused {
    said("it ends too soon")
}

/// How the colours of a layer meet those below it.
#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Normal,
    Multiply,
    Screen,
    Difference,
    Add,
    Subtract,
    Darken,
    Lighten,
}

/// What is left of the two where they don't both cover: GIMP's names.
#[derive(Clone, Copy, PartialEq)]
enum Keep {
    Union,
    Below,
    Layer,
    Both,
    /// As GIMP did before 2.10 in all modes but the normal one.
    Old,
}

struct Layer {
    width: usize,
    height: usize,
    x: isize,
    y: isize,
    /// Samples a pixel in the file.
    channels: usize,
    opacity: f32,
    mode: Mode,
    keep: Keep,
    /// The colours are mixed, and laid on each other, as light.
    mix_light: bool,
    lay_light: bool,
    tiles: Vec<usize>,
    mask: Option<Vec<usize>>,
}

/// What all layers of a file share.
struct File<'a> {
    data: &'a [u8],
    /// 0: grey, 1: a table of colours, 3: RGB.
    base: usize,
    table: &'a [[u8; 3]],
    sample: Sample,
    /// The numbers count light.
    light: bool,
    packed: u8,
}

#[derive(Clone, Copy, PartialEq)]
enum Sample {
    U8,
    U16,
    U32,
    Half,
    Float,
}

impl Sample {
    fn size(self) -> usize {
        match self {
            Sample::U8 => 1,
            Sample::U16 | Sample::Half => 2,
            Sample::U32 | Sample::Float => 4,
        }
    }

    /// The first of `b`, 1.0 being all there is.
    #[inline(always)]
    fn of(self, b: &[u8]) -> f32 {
        match self {
            Sample::U8 => b[0] as f32 / 255.0,
            Sample::U16 => u16::from_be_bytes([b[0], b[1]]) as f32 / 65535.0,
            Sample::U32 => (u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as f64 / u32::MAX as f64) as f32,
            Sample::Half => super::super::tone::half_to_f64(u16::from_be_bytes([b[0], b[1]])) as f32,
            Sample::Float => f32::from_be_bytes([b[0], b[1], b[2], b[3]]),
        }
    }
}

pub fn read(data: &[u8], budget: Budget) -> Read {
    let version = match data.get(9..14) {
        Some(b"file\0") => 0,
        Some([b'v', digits @ .., 0]) => std::str::from_utf8(digits).ok().and_then(|d| d.parse().ok()).unwrap_or(usize::MAX),
        _ => usize::MAX,
    };
    if version > 19 {
        return Err(said("it was written by a newer GIMP, whose files aren't read yet"));
    }
    let mut walk = Walk { data, at: 14, long: version >= 11 };
    let (width, height, base) = (walk.number()?, walk.number()?, walk.number()?);
    let base = *[3, 0, 1].get(base).ok_or_else(|| said("colours of an unknown kind"))?;
    let (sample, light) = precision(version, if version >= 4 { walk.number()? } else { 0 })?;
    let (mut table, mut packed, mut icc) = (&[][..], 0, None);
    while let Some((what, says)) = walk.property()? {
        match what {
            COLOUR_MAP => table = says[4..].as_chunks::<3>().0,
            COMPRESSION => packed = says.first().copied().unwrap_or(0),
            PARASITES => icc = icc.or(profile(says)),
            _ => {}
        }
    }
    if packed > 2 {
        return Err(said(format!("its tiles are packed in the way {packed}")));
    }
    if width.max(height) > MOST {
        return Err(said(format!("{width} x {height} pixels, more than GIMP makes")));
    }
    let deep = sample != Sample::U8;
    let channels = if base == 0 { 2 } else { 4 };
    // (And the rows that every thread is at.)
    let workers = workers_for_in(width.saturating_mul(height).saturating_mul(4), COPY_BYTES, budget.workers);
    room(width, height, channels << deep as usize, budget, NAME, data.len(), 0)?;
    let work = width as u128 * (SIDE * 32) as u128 * workers as u128;
    let workers = if work > budget.ram as u128 / 4 { 1 } else { workers };

    let file = File { data, base, table, sample, light, packed };
    let mut layers = Vec::new();
    // What has been read of the layers' heads, what their tiles take at the least,
    // and how much of the page they lie on. (Places may all be the same one.)
    let (mut walked, mut least, mut covered) = (0, 0, 0);
    loop {
        let at = walk.place()?;
        if at == 0 {
            break;
        }
        let layer = file.layer(walk.there(at), &mut walked)?;
        if let Some(layer) = &layer {
            least += file.least(layer);
            covered += layer.on_page(width, height);
        }
        if walked > data.len() || least > data.len() {
            return Err(said("its layers are damaged"));
        }
        layers.extend(layer);
    }
    // A canvas may be larger than what is on it, but not a huge one in a file of a few bytes.
    if (width * height).saturating_sub(covered) > (32 * data.len()).max(1 << 25) {
        return Err(incomplete(NAME, data.len() as u64, (width as u128 * height as u128 - covered as u128) / 32));
    }
    // There is nothing below the last one: it is shown by itself, as GIMP does.
    if let Some(last) = layers.last_mut() {
        (last.mode, last.keep) = (Mode::Normal, Keep::Union);
    }

    let (line, whole) = (width * channels, AtomicBool::new(true));
    let make = |first: usize, out: &mut dyn FnMut(usize, &[[f32; 4]])| {
        if !file.rows(&layers, width, first, (height - first).min(SIDE), out) {
            whole.store(false, Relaxed);
        }
    };
    let values = if deep {
        let mut px = zeroed::<u16>(line * height)?;
        parts(&mut px, line, workers, &|first, part| make(first, &mut |y, row| put(row, &mut part[y * line..][..line], channels, |v| (v * 65535.0 + 0.5) as u16)));
        Values::U16(px)
    } else {
        let mut px = zeroed::<u8>(line * height)?;
        parts(&mut px, line, workers, &|first, part| make(first, &mut |y, row| put(row, &mut part[y * line..][..line], channels, |v| (v * 255.0 + 0.5) as u8)));
        Values::U8(px)
    };
    let mut got = Got::new(Array { width, height, channels, values });
    got.tone.rounded = true;
    (got.icc, got.warning) = (icc, (!whole.into_inner()).then(|| messages::DAMAGED_PART.to_string()));
    Ok(got)
}

fn parts<T: Send>(px: &mut [T], line: usize, workers: usize, make: &(dyn Fn(usize, &mut [T]) + Sync)) {
    let parts: Vec<_> = px.chunks_mut(line * SIDE).map(Mutex::new).collect();
    spread(parts.len(), workers, |i| make(i * SIDE, &mut parts[i].lock().unwrap_or_else(PoisonError::into_inner)));
}

fn put<T>(row: &[[f32; 4]], out: &mut [T], channels: usize, number: impl Fn(f32) -> T) {
    for (px, v) in out.chunks_exact_mut(channels).zip(row) {
        let opacity = px.len() - 1;
        for (o, v) in px[..opacity].iter_mut().zip(v) {
            *o = number(v.clamp(0.0, 1.0));
        }
        px[opacity] = number(v[3].clamp(0.0, 1.0));
    }
}

/// What the numbers are, and whether they count light.
fn precision(version: usize, code: usize) -> Result<(Sample, bool), Refused> {
    use Sample::{Float, Half, U16, U32, U8};
    Ok(match (version, code) {
        (0..4, _) | (4, 0) | (5.., 150 | 175) => (U8, false),
        (4, 1) | (5.., 250 | 275) => (U16, false),
        (4, 2) | (5.., 300) => (U32, true),
        (4, 3) | (5..7, 400) | (7.., 500) => (Half, true),
        (4, 4) | (5..7, 500) | (7.., 600) => (Float, true),
        (5.., 100) => (U8, true),
        (5.., 200) => (U16, true),
        (5.., 350 | 375) => (U32, false),
        (5..7, 450) | (7.., 550 | 575) => (Half, false),
        (5..7, 550) | (7.., 650 | 675) => (Float, false),
        _ => return Err(said(format!("numbers of the kind {code}"))),
    })
}

/// The colour profile among the things that are attached to the picture.
fn profile(says: &[u8]) -> Option<Vec<u8>> {
    let mut walk = Walk { data: says, at: 0, long: false };
    loop {
        let len = walk.number().ok()?;
        let name = walk.bytes(len).ok()?;
        let (_, len) = (walk.number().ok()?, walk.number().ok()?);
        let body = walk.bytes(len).ok()?;
        if name == b"icc-profile\0" {
            return Some(crate::room::profile(body));
        }
    }
}

impl File<'_> {
    /// The layer at `walk`; None when nothing of it is seen. `walked` counts the
    /// bytes of its head and its mask's.
    fn layer(&self, mut walk: Walk, walked: &mut usize) -> Result<Option<Layer>, Refused> {
        let begin = walk.at;
        let (width, height, kind) = (walk.number()?, walk.number()?, walk.number()?);
        let name = walk.number()?;
        walk.bytes(name)?;
        let (mut mode, mut seen, mut inside, mut masked) = (0, true, false, true);
        let (mut opacity, mut fine, mut x, mut y) = (1.0, None, 0, 0);
        let (mut keep, mut lay, mut mix) = (0, 0, 0);
        while let Some((what, says)) = walk.property()? {
            let number = be32(says, 0).unwrap_or(0);
            let size = (number as u32 as i32).unsigned_abs();
            match what {
                // (A selection that hovers belongs to a layer below, or to a mask.)
                FLOATING => return Err(said("a selection in it was moved and not anchored")),
                OPACITY => opacity = number.min(255) as f32 / 255.0,
                FLOAT_OPACITY => fine = Some(f32::from_bits(number as u32)).filter(|v| (0.0..=1.0).contains(v)),
                MODE => mode = number,
                VISIBLE => seen = number != 0,
                APPLY_MASK => masked = number != 0,
                OFFSETS => (x, y) = (number as u32 as i32 as isize, be32(says, 4).unwrap_or(0) as u32 as i32 as isize),
                // A path of more than one step: the group it is in shows it.
                ITEM_PATH => inside = says.len() > 4,
                // (Below 0: GIMP's own choice for the mode, which is what the number is.)
                COMPOSITE_MODE => keep = size,
                COMPOSITE_SPACE => lay = size,
                BLEND_SPACE => mix = size,
                _ => {}
            }
        }
        *walked += walk.at - begin;
        let opacity = fine.unwrap_or(opacity);
        if !seen || inside || opacity == 0.0 || width == 0 || height == 0 {
            return Ok(None);
        }
        let old = mode < 23;
        let how = match mode {
            0 | 28 => Mode::Normal,
            3 | 30 => Mode::Multiply,
            4 | 31 => Mode::Screen,
            6 | 32 => Mode::Difference,
            7 | 33 => Mode::Add,
            8 | 34 => Mode::Subtract,
            9 | 35 => Mode::Darken,
            10 | 36 => Mode::Lighten,
            _ => return Err(said(format!("a layer is laid on the others in a mode that isn't read ({mode})"))),
        };
        if !old && (lay == 3 || how != Mode::Normal && (mix == 0 || mix == 3)) {
            return Err(said("its layers are mixed in colours that aren't read"));
        }
        let keep = match (keep, how) {
            _ if old => if how == Mode::Normal { Keep::Union } else { Keep::Old },
            (0, Mode::Normal) | (1, _) => Keep::Union,
            (0 | 2, _) => Keep::Below,
            (3, _) => Keep::Layer,
            _ => Keep::Both,
        };
        let channels = match (kind, self.base) {
            (0 | 1, 3) => 3 + kind,
            (2 | 3, 0) | (4 | 5, 1) => 1 + kind % 2,
            _ => return Err(said("a layer's colours are of another kind than the picture's")),
        };
        let (pixels, mask) = (walk.place()?, walk.place()?);
        let tiles = self.tiles(walk.there(pixels), width, height, channels)?;
        let mask = if mask != 0 && masked {
            let (mut walk, begin) = (walk.there(mask), mask);
            if (walk.number()?, walk.number()?) != (width, height) {
                return Err(said("a mask is of another size than its layer"));
            }
            let name = walk.number()?;
            walk.bytes(name)?;
            while walk.property()?.is_some() {}
            *walked += walk.at - begin;
            let at = walk.place()?;
            Some(self.tiles(walk.there(at), width, height, 1)?)
        } else {
            None
        };
        Ok(Some(Layer { width, height, x, y, channels, opacity, mode: how, keep, mix_light: !old && mix == 1, lay_light: !old && lay < 2, tiles, mask }))
    }

    /// The fewest bytes that the tiles of a sound layer and its mask have, with
    /// their places: a tile of one colour, packed.
    fn least(&self, layer: &Layer) -> usize {
        let whole = (layer.width / SIDE) * (layer.height / SIDE);
        let of = |tiles: &[usize], channels: usize| {
            let runs = if self.packed == 2 { 8 * tiles.len() } else { (self.packed as usize * tiles.len() + tiles.len() + 2 * whole) * channels * self.sample.size() };
            4 * tiles.len() + runs
        };
        of(&layer.tiles, layer.channels) + layer.mask.as_ref().map_or(0, |m| of(m, 1))
    }

    /// Where the tiles of a layer or a mask are.
    fn tiles(&self, mut walk: Walk, width: usize, height: usize, channels: usize) -> Result<Vec<usize>, Refused> {
        if (walk.number()?, walk.number()?, walk.number()?) != (width, height, channels * self.sample.size()) {
            return Err(said("a layer's pixels are of another kind than it says"));
        }
        let at = walk.place()?;
        let mut walk = walk.there(at);
        let (_, _) = (walk.number()?, walk.number()?);
        let n = width.div_ceil(SIDE) as u128 * height.div_ceil(SIDE) as u128;
        if n * 4 > (self.data.len() - walk.at) as u128 {
            return Err(cut());
        }
        let mut tiles = Vec::new();
        crate::room::more(&mut tiles, n as usize)?;
        for _ in 0..n {
            tiles.push(walk.place()?);
        }
        Ok(tiles)
    }

    /// The `n` rows of the picture from `first` on, given to `out` with their
    /// numbers; false when something of them is missing.
    fn rows(&self, layers: &[Layer], width: usize, first: usize, n: usize, out: &mut dyn FnMut(usize, &[[f32; 4]])) -> bool {
        // (Where nothing lies the page is as it was made.)
        if !layers.iter().any(|l| l.x < width as isize && l.x + l.width as isize > 0 && l.y < (first + n) as isize && l.y + l.height as isize > first as isize) {
            return true;
        }
        // (Without room for it there is no picture at all.)
        let Some(mut page) = or_left_out(crate::room::filled::<[f32; 4]>(width * n)) else { return false };
        let mut whole = true;
        let mut raw = vec![0; SIDE * SIDE * 4 * self.sample.size()];
        let mut cover = raw.clone();
        for layer in layers.iter().rev() {
            // What the layer has of these rows and of the columns, in its own pixels.
            let within = |at: isize, size: usize, from: usize, n: usize| {
                let begin = (from as isize - at).clamp(0, size as isize) as usize;
                begin..((from + n) as isize - at).clamp(begin as isize, size as isize) as usize
            };
            let (rows, columns) = (within(layer.y, layer.height, first, n), within(layer.x, layer.width, 0, width));
            if rows.is_empty() || columns.is_empty() {
                continue;
            }
            for ty in rows.start / SIDE..rows.end.div_ceil(SIDE) {
                for tx in columns.start / SIDE..columns.end.div_ceil(SIDE) {
                    let (top, left) = (ty * SIDE, tx * SIDE);
                    let (w, h) = ((layer.width - left).min(SIDE), (layer.height - top).min(SIDE));
                    let i = ty * layer.width.div_ceil(SIDE) + tx;
                    let size = layer.channels * self.sample.size();
                    if !self.tile(layer.tiles[i], w * h, size, &mut raw) {
                        whole = false;
                        continue;
                    }
                    let mask = layer.mask.as_ref().map(|m| self.tile(m[i], w * h, self.sample.size(), &mut cover));
                    whole &= mask != Some(false);
                    for y in rows.start.max(top)..rows.end.min(top + h) {
                        let x = columns.start.max(left)..columns.end.min(left + w);
                        let from = (y - top) * w + x.start - left..(y - top) * w + x.end - left;
                        let to = (y as isize + layer.y) as usize - first;
                        let to = to * width + (x.start as isize + layer.x) as usize;
                        let page = &mut page[to..to + x.len()];
                        for (i, below) in from.zip(page) {
                            let px = self.pixel(&raw[i * size..(i + 1) * size]);
                            let shown = if mask == Some(true) { self.sample.of(&cover[i * self.sample.size()..]) } else { 1.0 };
                            *below = layer.on(*below, px, layer.opacity * shown);
                        }
                    }
                }
            }
        }
        page.chunks_exact(width).enumerate().for_each(|(y, row)| out(y, row));
        whole
    }

    /// A pixel as it is shown, and its opacity.
    #[inline(always)]
    fn pixel(&self, from: &[u8]) -> [f32; 4] {
        let size = self.sample.size();
        let one = |i: usize| self.sample.of(&from[i * size..]);
        let colour = self.base.max(1);
        let ink = match self.base {
            0 => [one(0); 3],
            // (A table is of 8 bits, and so are the numbers of its colours.)
            1 => self.table.get(from[0] as usize).copied().unwrap_or([0; 3]).map(|v| v as f32 / 255.0),
            _ => [one(0), one(1), one(2)],
        };
        let ink = if self.light && self.base != 1 { ink.map(shown) } else { ink };
        let opacity = if from.len() > colour * size { one(colour) } else { 1.0 };
        // (With a table there is no half.)
        [ink[0], ink[1], ink[2], if self.base == 1 { (opacity >= 0.5) as u8 as f32 } else { opacity.clamp(0.0, 1.0) }]
    }

    /// `n` pixels of `size` bytes from the tile at `at`.
    fn tile(&self, at: usize, n: usize, size: usize, out: &mut [u8]) -> bool {
        let Some(mut from) = self.data.get(at..).filter(|_| at != 0) else { return false };
        let out = &mut out[..n * size];
        match self.packed {
            0 => from.get(..out.len()).is_some_and(|from| {
                out.copy_from_slice(from);
                true
            }),
            1 => (0..size).all(|k| {
                // The first bytes of all pixels, then the second ones ...
                let mut x = 0;
                while x < n {
                    let (count, value, rest) = match *from {
                        [c @ 0..=126, v, ref rest @ ..] => (c as usize + 1, Some(v), rest),
                        [127, a, b, v, ref rest @ ..] => ((a as usize) << 8 | b as usize, Some(v), rest),
                        [128, a, b, ref rest @ ..] => ((a as usize) << 8 | b as usize, None, rest),
                        [c, ref rest @ ..] => (256 - c as usize, None, rest),
                        _ => return false,
                    };
                    if count == 0 || count > n - x || value.is_none() && rest.len() < count {
                        return false;
                    }
                    let to = out[x * size + k..].iter_mut().step_by(size).take(count);
                    from = match value {
                        Some(v) => {
                            to.for_each(|o| *o = v);
                            rest
                        }
                        None => {
                            to.zip(rest).for_each(|(o, v)| *o = *v);
                            &rest[count..]
                        }
                    };
                    x += count;
                }
                true
            }),
            _ => {
                let (Ok(mut stream), mut used, mut made) = (Inflater::with_bits(15), 0, 0) else { return false };
                while made < out.len() {
                    let before = used + made;
                    if !matches!(stream.step(from, &mut used, out, &mut made), z::Z_OK | z::Z_STREAM_END) || used + made == before {
                        return false;
                    }
                }
                true
            }
        }
    }
}

/// sRGB's curve and its way back.
fn shown(light: f32) -> f32 {
    srgb_curve(light.clamp(0.0, 1.0) as f64) as f32
}

fn light(shown: f32) -> f32 {
    if shown <= 0.04045 { shown / 12.92 } else { ((shown + 0.055) / 1.055).powf(2.4) }
}

impl Layer {
    /// How many pixels of a page it lies on.
    fn on_page(&self, width: usize, height: usize) -> usize {
        let along = |at: isize, size: usize, page: usize| ((at + size as isize).min(page as isize) - at.max(0)).max(0) as usize;
        along(self.x, self.width, width) * along(self.y, self.height, height)
    }

    /// `px` of this layer, of which `share` is shown, on what is `below`.
    #[inline(always)]
    fn on(&self, below: [f32; 4], px: [f32; 4], share: f32) -> [f32; 4] {
        let ([.., b], [r, g, blue, a]) = (below, px);
        let l = a * share;
        // The two cases there are most of.
        if self.keep == Keep::Union && l == 0.0 {
            return below;
        }
        if self.mode == Mode::Normal && (self.keep == Keep::Union && (l == 1.0 || b == 0.0) || self.keep == Keep::Below && l == 1.0 && b == 1.0) {
            return [r, g, blue, l];
        }
        self.mixed(below, px, share)
    }

    fn mixed(&self, below: [f32; 4], px: [f32; 4], share: f32) -> [f32; 4] {
        let ([.., b], [.., a]) = (below, px);
        let l = a * share;
        let (of_mix, of_layer, of_below, opacity) = match self.keep {
            Keep::Union => (l * b, l * (1.0 - b), (1.0 - l) * b, l + b - l * b),
            Keep::Below => (l * b, 0.0, (1.0 - l) * b, b),
            Keep::Layer => (l * b, l * (1.0 - b), 0.0, l),
            Keep::Both => (l * b, 0.0, 0.0, l * b),
            Keep::Old => {
                let l = a.min(b) * share;
                let all = b + (1.0 - b) * l;
                (l, 0.0, all - l, all)
            }
        };
        if opacity <= 0.0 {
            return [0.0; 4];
        }
        let mut out = [0.0, 0.0, 0.0, if self.keep == Keep::Old { b } else { opacity }];
        for ((o, &below), &px) in out[..3].iter_mut().zip(&below).zip(&px) {
            let mix = |b: f32, l: f32| match self.mode {
                Mode::Normal => l,
                Mode::Multiply => b * l,
                Mode::Screen => 1.0 - (1.0 - b) * (1.0 - l),
                Mode::Difference => (b - l).abs(),
                Mode::Add => (b + l).min(1.0),
                Mode::Subtract => (b - l).max(0.0),
                Mode::Darken => b.min(l),
                Mode::Lighten => b.max(l),
            };
            let mixed = if self.mix_light { shown(mix(light(below), light(px))) } else { mix(below, px) };
            let lay = |mixed: f32, layer: f32, below: f32| (mixed * of_mix + layer * of_layer + below * of_below) / opacity;
            *o = if self.lay_light { shown(lay(light(mixed), light(px), light(below))) } else { lay(mixed, px, below) };
        }
        out
    }
}
