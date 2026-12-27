//! OpenEXR: the `exr` crate (pure Rust, `default-features = false`, read on
//! the calling thread) in place of imagecodecs' OpenEXR 3.5.4, with
//! imagecodecs' channel order and `_codec_exr`'s channel choice
//! (formats.py:671-694): premultiplied colour, shown in linear light.
//!
//! imagecodecs hands the channels back in the file's (alphabetical) order,
//! except plain R, G, B (and A), which it puts in that order, and Y with A,
//! which it gives as Y, A (checked against the .venv's imagecodecs
//! 2026.11.11, 2026-12-21). `_codec_exr` then picks red, green and blue
//! (and A) of the first layer that has all three, else a luminance Y, by
//! their places in the alphabetical list, which for a plain Y and A takes
//! the alpha for the grey and the grey for the alpha: Python's reading,
//! followed. Channels of mixed types come back in float32 when any is
//! float32, else in half floats when any is half.
//!
//! The compressions the crate does not decode (HTJ2K, 10 and 11; and 12
//! and 13, which OpenEXR 3.4 added) are dropped (PHASE5_DESIGN 4.10).

use std::cell::Cell;

use exr::block::chunk::TileCoordinates;
use exr::block::lines::LineRef;
use exr::image::read::any_channels::{ReadAnyChannels, ReadSamples, SamplesReader};
use exr::math::Vec2;
use exr::meta::attribute::{ChannelDescription, SampleType};
use exr::meta::header::Header;
use exr::prelude::{FlatSamples, ReadChannels};

use super::{dropped, slurp_room, Array, Got, Read, Tone, Values};
use crate::budget::Budget;
use crate::small::{decodes, fits_room, said};
use crate::sniff::Kind;
use crate::sys::spare;

/// The first header's attribute `want`: its value's bytes (None: not
/// found before the header ends, or the header is cut).
fn attribute<'a>(data: &'a [u8], want: &[u8]) -> Option<&'a [u8]> {
    let mut at = 8;
    loop {
        let name_end = at + data.get(at..)?.iter().position(|&b| b == 0)?;
        if name_end == at {
            return None; // the end of the header
        }
        let name = &data[at..name_end];
        let type_end = name_end + 1 + data.get(name_end + 1..)?.iter().position(|&b| b == 0)?;
        let size = i32::from_le_bytes(data.get(type_end + 1..type_end + 5)?.try_into().ok()?);
        let value = type_end + 5;
        if size < 0 {
            return None;
        }
        if name == want {
            return data.get(value..value.checked_add(size as usize)?);
        }
        at = value + size as usize;
    }
}

/// The first header's attributes: (name, type, where the value is), and
/// where the header ends (None: it is cut or does not parse).
fn attributes(data: &[u8]) -> Option<(Vec<(&[u8], &[u8], std::ops::Range<usize>)>, usize)> {
    let mut at = 8;
    let mut out = Vec::new();
    loop {
        let name_end = at + data.get(at..)?.iter().position(|&b| b == 0)?;
        if name_end == at {
            return Some((out, at + 1));
        }
        let type_end = name_end + 1 + data.get(name_end + 1..)?.iter().position(|&b| b == 0)?;
        let size = i32::from_le_bytes(data.get(type_end + 1..type_end + 5)?.try_into().ok()?);
        let value = type_end + 5;
        if size < 0 || value + size as usize > data.len() {
            return None;
        }
        out.push((&data[at..name_end], &data[name_end + 1..type_end], value..value + size as usize));
        at = value + size as usize;
    }
}

/// OpenEXR's `exr_start_read` refuses the header (`internal_validate.c`,
/// as the .venv's imagecodecs 2026.11.11 does, found by trying each value
/// on 2026-12-21): a data or display window turned inside out or reaching
/// INT32_MAX / 2, a pixel aspect ratio not a normal number from 1e-6 to
/// 1e6, a negative screen window width. Attributes of another type than
/// their name's are ignored, as OpenEXR ignores them. The `exr` crate reads
/// some of these (GATE1 1.4 item 31).
const OPENEXR_REFUSES: &str = "exr_start_read returned 'Invalid attribute in part header' (14)";

fn openexr_refuses(attrs: &[(&[u8], &[u8], std::ops::Range<usize>)], data: &[u8]) -> bool {
    const MAX: i64 = (i32::MAX / 2) as i64;
    attrs.iter().any(|(name, kind, v)| {
        let b = &data[v.clone()];
        match (*name, *kind, b.len()) {
            (b"dataWindow" | b"displayWindow", b"box2i", 16) => {
                let w: Vec<i64> = b.chunks(4).map(|c| i32::from_le_bytes(c.try_into().unwrap()) as i64).collect();
                w[0] > w[2] || w[1] > w[3] || w.iter().any(|&x| x <= -MAX || x >= MAX)
            }
            (b"pixelAspectRatio", b"float", 4) => {
                let p = f32::from_le_bytes(b.try_into().unwrap());
                !(p.is_normal() && (1e-6..=1e6).contains(&p))
            }
            (b"screenWindowWidth", b"float", 4) => f32::from_le_bytes(b.try_into().unwrap()) < 0.0,
            _ => false,
        }
    })
}

/// The header as the `exr` crate is given it: where OpenEXR reads past a
/// value the crate refuses, and the value does not change the pixels, it
/// is put right in a copy of the header (P5-8 review): a `type` that is
/// none of OpenEXR's four (OpenEXR goes by the version field's tile flag)
/// is renamed out of the crate's way; a line order past 2 is taken as 0
/// (the blocks are found by their offsets either way); a display window
/// whose last pixel is INT32_MAX / 2 - 1 (the crate's limit is one less
/// than OpenEXR's) is taken as the data window; and with no display window
/// (OpenEXR takes one by default, the crate refuses the file), a 16-byte
/// attribute that was one, of type box2i or named within two bytes of
/// `displayWindow`, becomes one: the data window; with no compression
/// attribute, OpenEXR takes ZIP (found by damaging each compression's type,
/// 2026-12-21: only the ZIP file still reads), and so does the copy, in a
/// 1-byte attribute named or typed `compression` whose other half is
/// damaged. None: nothing to change.
fn crate_header(attrs: &[(&[u8], &[u8], std::ops::Range<usize>)], data: &[u8], end: usize) -> Option<Vec<u8>> {
    let mut head: Option<Vec<u8>> = None;
    let mut edit = |at: usize, bytes: &[u8]| {
        let h = head.get_or_insert_with(|| data[..end].to_vec());
        h[at..at + bytes.len()].copy_from_slice(bytes);
    };
    let window = attrs.iter().find(|(n, k, v)| *n == b"dataWindow" && *k == b"box2i" && v.len() == 16).map(|a| a.2.clone());
    for (name, kind, v) in attrs {
        let b = &data[v.clone()];
        match (*name, *kind) {
            (b"type", b"string") if !matches!(b, b"scanlineimage" | b"tiledimage" | b"deepscanline" | b"deeptile") => {
                let at = v.start - 4 - kind.len() - 1 - name.len() - 1;
                edit(at, b"Type");
            }
            (b"lineOrder", b"lineOrder") if b.first().is_some_and(|&o| o > 2) => edit(v.start, &[0]),
            (b"displayWindow", b"box2i") if b.len() == 16 => {
                let w: Vec<i32> = b.chunks(4).map(|c| i32::from_le_bytes(c.try_into().unwrap())).collect();
                if (w[2] == i32::MAX / 2 - 1 || w[3] == i32::MAX / 2 - 1) && window.is_some() {
                    let d = data[window.clone().unwrap()].to_vec();
                    edit(v.start, &d);
                }
            }
            _ => {}
        }
    }
    let has_display = attrs.iter().any(|(n, k, v)| *n == b"displayWindow" && *k == b"box2i" && v.len() == 16);
    if let (false, Some(window)) = (has_display, &window) {
        let damaged = attrs.iter().find(|(n, k, v)| {
            v.len() == 16
                && n.len() == 13
                && k.len() == 5
                && *n != b"dataWindow"
                && (*k == b"box2i" || n.iter().zip(b"displayWindow").filter(|(a, b)| a != b).count() <= 2)
        });
        if let Some((name, kind, v)) = damaged {
            let at = v.start - 4 - kind.len() - 1 - name.len() - 1;
            let d = data[window.clone()].to_vec();
            edit(at, b"displayWindow\0box2i");
            edit(v.start, &d);
        }
    }
    let has_compression = attrs.iter().any(|(n, k, v)| *n == b"compression" && *k == b"compression" && v.len() == 1);
    if !has_compression {
        let damaged = attrs.iter().find(|(n, k, v)| {
            v.len() == 1 && n.len() == 11 && k.len() == 11 && (*n == b"compression" || *k == b"compression")
        });
        if let Some((name, kind, v)) = damaged {
            let at = v.start - 4 - kind.len() - 1 - name.len() - 1;
            edit(at, b"compression\0compression");
            edit(v.start, &[3]);
        }
    }
    head
}

/// The file with its header put right ([`crate_header`]): a reader for the crate.
struct Patched<'a> {
    head: Vec<u8>,
    data: &'a [u8],
    pos: u64,
    /// What the crate asks for at once to read a block, when that can be refused:
    /// it doesn't ask first (P6-W5), so that is done here. 0: it can't.
    block: &'a Cell<usize>,
}

fn no_room<E>(_: E) -> std::io::Error {
    std::io::ErrorKind::OutOfMemory.into()
}

impl std::io::Read for Patched<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        // (A block begins with a few numbers.)
        if self.block.get() > 0 && buf.len() <= 8 {
            std::hint::black_box(&mut Vec::<u8>::new()).try_reserve_exact(self.block.get()).map_err(no_room)?;
        }
        let p = self.pos.min(self.data.len() as u64) as usize;
        let from: &[u8] = if p < self.head.len() { &self.head[p..] } else { &self.data[p..] };
        let n = from.len().min(buf.len());
        buf[..n].copy_from_slice(&from[..n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl std::io::Seek for Patched<'_> {
    fn seek(&mut self, to: std::io::SeekFrom) -> std::io::Result<u64> {
        let at = match to {
            std::io::SeekFrom::Start(n) => n as i128,
            std::io::SeekFrom::End(n) => self.data.len() as i128 + n as i128,
            std::io::SeekFrom::Current(n) => self.pos as i128 + n as i128,
        };
        if at < 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "seek before the start"));
        }
        self.pos = at as u64;
        Ok(self.pos)
    }
}

/// The crate's own reader of a channel (`ReadFlatSamples`), but one that is
/// refused its memory with an error, not with the end of the program.
#[derive(Clone)]
struct Channels;

struct Channel {
    width: usize,
    samples: FlatSamples,
}

impl ReadSamples for Channels {
    type Reader = Channel;

    fn create_sample_reader(&self, header: &Header, channel: &ChannelDescription) -> exr::error::Result<Channel> {
        let (width, n) = (header.layer_size.0, header.layer_size.area());
        let samples = match channel.sample_type {
            SampleType::F16 => FlatSamples::F16(super::zeroed(n).map_err(no_room)?),
            SampleType::F32 => FlatSamples::F32(super::zeroed(n).map_err(no_room)?),
            SampleType::U32 => FlatSamples::U32(super::zeroed(n).map_err(no_room)?),
        };
        Ok(Channel { width, samples })
    }
}

impl SamplesReader for Channel {
    type Samples = FlatSamples;

    fn filter_block(&self, tile: TileCoordinates) -> bool {
        tile.level_index == Vec2(0, 0)
    }

    fn read_line(&mut self, line: LineRef<'_>) -> exr::error::UnitResult {
        let at = line.location.position.1 * self.width + line.location.position.0;
        let row = at..at + line.location.sample_count;
        match &mut self.samples {
            FlatSamples::F16(v) => line.read_samples_into_slice(&mut v[row]),
            FlatSamples::F32(v) => line.read_samples_into_slice(&mut v[row]),
            FlatSamples::U32(v) => line.read_samples_into_slice(&mut v[row]),
        }
    }

    fn into_samples(self) -> FlatSamples {
        self.samples
    }
}

/// The first header's compression byte (None: not found before the header ends).
fn compression(data: &[u8]) -> Option<u8> {
    attribute(data, b"compression")?.first().copied()
}

/// `exr_info`'s shape and dtype as `_codec_header` checks the room for them
/// (width, height, bytes a pixel), read from the header's own dataWindow
/// and channel list (P5-8 review): OpenEXR takes headers the `exr` crate
/// refuses (GATE1 1.4 item 31), and for those Python's answer is this
/// check's. A multi-part file or a header that does not parse: None (the
/// crate's own reading decides).
fn raw_shape(data: &[u8]) -> Option<(usize, usize, usize)> {
    let flags = u32::from_le_bytes(data.get(4..8)?.try_into().ok()?);
    if flags & 0x1000 != 0 {
        return None; // multi-part
    }
    let window = attribute(data, b"dataWindow")?;
    let v: Vec<i64> = window.get(..16)?.chunks(4).map(|b| i32::from_le_bytes(b.try_into().unwrap()) as i64).collect();
    let (width, height) = (v[2] - v[0] + 1, v[3] - v[1] + 1);
    if width < 1 || height < 1 {
        return None;
    }
    let list = attribute(data, b"channels")?;
    let (mut at, mut count, mut half, mut float32) = (0usize, 0usize, false, false);
    while at < list.len() && list[at] != 0 {
        let end = at + list[at..].iter().position(|&b| b == 0)?;
        match i32::from_le_bytes(list.get(end + 1..end + 5)?.try_into().ok()?) {
            1 => half = true,
            2 => float32 = true,
            _ => {}
        }
        count += 1;
        at = end + 1 + 16;
    }
    if count == 0 {
        return None;
    }
    let item = if float32 || !half { 4 } else { 2 };
    Some((width as usize, height as usize, count * item))
}

/// How the blocks of rows, or the tiles, of a one-part file lie in it.
pub(crate) struct Lies {
    pub width: usize,
    pub height: usize,
    /// Bytes a pixel takes.
    pub pixel: usize,
    /// The file's start, up to the table of the blocks' places, for `text`.
    head: Vec<u8>,
    /// Where the data window is in it, its first row, the byte of the tiles'
    /// levels, and the count of the blocks.
    window: usize,
    top: i32,
    levels: Option<usize>,
    count: Option<usize>,
    /// Rows to a block, and blocks beside each other.
    pub rows: usize,
    pub across: usize,
}

impl Lies {
    pub fn tiled(&self) -> bool {
        self.levels.is_some()
    }

    /// Where the table is.
    pub fn table(&self) -> usize {
        self.head.len()
    }

    /// The start of a file of the blocks of rows `y0..y1` only.
    pub fn text(&self, y0: usize, y1: usize) -> Vec<u8> {
        let mut head = self.head.clone();
        let mut put = |at: usize, v: i32| head[at..at + 4].copy_from_slice(&v.to_le_bytes());
        put(self.window + 4, self.top + y0 as i32);
        put(self.window + 12, self.top + y1.min(self.height) as i32 - 1);
        if let Some(at) = self.count {
            put(at, ((y1 - y0).div_ceil(self.rows) * self.across) as i32);
        }
        if let Some(at) = self.levels {
            head[at] = 0;
        }
        head
    }
}

/// None: a file of several parts, of deep data, or one that `read` refuses.
pub(crate) fn lies(data: &[u8]) -> Option<Lies> {
    let flags = u32::from_le_bytes(data.get(4..8)?.try_into().ok()?);
    let (width, height, pixel) = raw_shape(data)?;
    let (attrs, end) = attributes(data)?;
    if flags & 0x800 != 0 || end > 1 << 20 || openexr_refuses(&attrs, data) {
        return None;
    }
    let head = crate_header(&attrs, data, end).unwrap_or_else(|| data[..end].to_vec());
    let (attrs, _) = attributes(&head)?;
    let find = |name: &[u8], len: usize| attrs.iter().find(|(n, _, v)| *n == name && v.len() == len).map(|a| a.2.start);
    let int = |at: usize| crate::rare::le32(&head, at).map(|v| v as i32);
    let window = find(b"dataWindow", 16)?;
    let (levels, count, top) = (find(b"tiles", 9), find(b"chunkCount", 4), int(window + 4)?);
    let levels = if flags & 0x200 != 0 { Some(levels? + 8) } else { None };
    let (rows, across) = match levels {
        Some(at) => {
            let side = |at: usize| int(at).filter(|&n| n > 0).map(|n| n as usize);
            (side(at - 4)?, width.div_ceil(side(at - 8)?))
        }
        None => (match compression(&head)? { 0..=2 => 1, 3 | 5 => 16, 4 | 6..=8 => 32, 9 => 256, _ => return None }, 1),
    };
    Some(Lies { width, height, pixel, window, top, levels, count, rows, across, head })
}

/// `exr_decode` and `_codec_exr`. `release`: lets the file's pages go
/// once the crate has read them (the mapping is let go at the plan's end).
pub fn read(data: &[u8], budget: Budget, release: &dyn Fn()) -> Read {
    use exr::prelude::{f16, ReadLayers};
    slurp_room(data, budget, "OpenEXR")?;
    if let Some(c @ 10..=13) = compression(data) {
        let name = match c {
            10 | 11 => "HTJ2K",
            12 => "LJ2K",
            _ => "Zstandard",
        };
        return Err(dropped(Kind::Exr, &format!("{name}-compressed OpenEXR")));
    }
    let parsed = attributes(data);
    if let Some((attrs, _)) = &parsed {
        if openexr_refuses(attrs, data) {
            return Err(said(OPENEXR_REFUSES));
        }
    }
    if let Some((w, h, per_pixel)) = raw_shape(data) {
        fits_room(w, h, per_pixel, budget, "OpenEXR")?;
    }
    if let Some((attrs, _)) = &parsed {
        // imagecodecs' own refusal, after `exr_info`
        let list = attrs.iter().find(|(n, k, _)| *n == b"channels" && *k == b"chlist").map(|a| &data[a.2.clone()]);
        if list.is_some_and(subsampled) {
            return Err(said("sub-sampled channels are not supported"));
        }
    }
    let head = parsed.as_ref().and_then(|(attrs, end)| crate_header(attrs, data, *end)).unwrap_or_default();
    let at_once = Cell::new(0);
    let file = exr::block::read(Patched { head, data, pos: 0, block: &at_once }, false).map_err(|e| said(words(&e)))?;
    let header = file.headers().first().ok_or_else(|| said("the file holds no picture"))?;
    let size = header.layer_size;
    let kinds: Vec<SampleType> = header.channels.list.iter().map(|c| c.sample_type).collect();
    let float32 = kinds.contains(&SampleType::F32);
    let half = kinds.contains(&SampleType::F16);
    let item = if float32 || !half { 4 } else { 2 };
    let native = kinds.len() * item;
    fits_room(size.0, size.1, native, budget, "OpenEXR")?;
    // (The crate's channels, each of its own type, and the array made of them.)
    let channels: usize = kinds.iter().map(|k| if *k == SampleType::F16 { 2 } else { 4 }).sum();
    decodes(size.0, size.1, size.0 as u128 * size.1 as u128 * (channels + native.max(3)) as u128)?;
    // (As it is stored, as it was before, and the steps between.)
    let block = header.max_block_byte_size().saturating_mul(4);
    let _unasked = (block > spare::LARGEST).then(|| {
        at_once.set(block);
        spare::Unasked::begin()
    });
    let image = ReadAnyChannels { read_samples: Channels }
        .first_valid_layer()
        .all_attributes()
        .non_parallel()
        .from_chunks(file)
        .map_err(|e| said(words(&e)))?;
    // The file is read: its pages leave the working set before the array is
    // filled (P5-8 review: a 6000 x 4000 half RGBA file peaked at 554.3 MB,
    // the mapping, the crate's channels and the array at once).
    release();
    let mut layer = image.layer_data;
    let (width, height) = (layer.size.0, layer.size.1);
    let names: Vec<String> = layer.channel_data.list.iter().map(|c| c.name.to_string()).collect();
    // imagecodecs' order: plain R, G, B(, A) and Y, A put so; the rest alphabetical
    let mut order: Vec<usize> = (0..names.len()).collect();
    let mut sorted = names.clone();
    sorted.sort();
    let at = |n: &str| names.iter().position(|x| x == n).unwrap();
    if sorted == ["B", "G", "R"] {
        order = vec![at("R"), at("G"), at("B")];
    } else if sorted == ["A", "B", "G", "R"] {
        order = vec![at("R"), at("G"), at("B"), at("A")];
    } else if sorted == ["A", "Y"] {
        order = vec![at("Y"), at("A")];
    }
    // `_codec_exr`'s pick, by places in the alphabetical list of names
    let pick: Vec<usize> = if names.len() > 1 && sorted != ["B", "G", "R"] && sorted != ["A", "B", "G", "R"] {
        let mut layers: Vec<(String, Vec<(String, usize)>)> = Vec::new();
        for (i, full) in names.iter().enumerate() {
            let (layer, base) = match full.rfind('.') {
                Some(d) => (&full[..d], &full[d + 1..]),
                None => ("", full.as_str()),
            };
            let base = base.to_uppercase();
            match layers.iter_mut().find(|(l, _)| l == layer) {
                // (a dict: a later channel of the same name takes the place)
                Some((_, found)) => match found.iter_mut().find(|(b, _)| *b == base) {
                    Some(e) => e.1 = i,
                    None => found.push((base, i)),
                },
                None => layers.push((layer.to_string(), vec![(base, i)])),
            }
        }
        let mut pick = vec![0];
        for wanted in [&["R", "G", "B"][..], &["Y"]] {
            let get = |found: &Vec<(String, usize)>, c: &str| found.iter().find(|(b, _)| b == c).map(|e| e.1);
            if let Some((_, found)) = layers.iter().find(|(_, found)| wanted.iter().all(|c| get(found, c).is_some())) {
                pick = wanted.iter().map(|c| get(found, c).unwrap()).collect();
                if let Some(a) = get(found, "A") {
                    pick.push(a);
                }
                break;
            }
        }
        pick
    } else if names.len() > 4 {
        vec![0, 1, 2]
    } else {
        (0..names.len()).collect()
    };
    // The channels Python ends with: places in imagecodecs' output.
    let channels: Vec<usize> = pick.iter().map(|&p| order[p]).collect();
    let n = width * height;
    let c = channels.len();
    // Each channel let go as soon as it is in the array.
    let mut list: Vec<Option<FlatSamples>> = std::mem::take(&mut layer.channel_data.list).into_iter().map(|ch| Some(ch.sample_data)).collect();
    let mut take = |k: usize| list[k].take().unwrap_or(FlatSamples::U32(Vec::new()));
    let values = if float32 {
        let mut v = super::zeroed::<f32>(n * c)?;
        for (j, &k) in channels.iter().enumerate() {
            match take(k) {
                FlatSamples::F32(s) => s.iter().enumerate().for_each(|(i, x)| v[i * c + j] = *x),
                FlatSamples::F16(s) => s.iter().enumerate().for_each(|(i, x)| v[i * c + j] = x.to_f32()),
                FlatSamples::U32(s) => s.iter().enumerate().for_each(|(i, x)| v[i * c + j] = *x as f32),
            }
        }
        Values::F32(v)
    } else if half {
        let mut v = super::zeroed::<u16>(n * c)?;
        for (j, &k) in channels.iter().enumerate() {
            match take(k) {
                FlatSamples::F16(s) => s.iter().enumerate().for_each(|(i, x)| v[i * c + j] = x.to_bits()),
                FlatSamples::U32(s) => s.iter().enumerate().for_each(|(i, x)| v[i * c + j] = f16::from_f32(*x as f32).to_bits()),
                FlatSamples::F32(_) => unreachable!("float32 present"),
            }
        }
        Values::F16(v)
    } else {
        let mut v = super::zeroed::<u32>(n * c)?;
        for (j, &k) in channels.iter().enumerate() {
            if let FlatSamples::U32(s) = take(k) {
                s.iter().enumerate().for_each(|(i, x)| v[i * c + j] = *x);
            }
        }
        Values::U32(v)
    };
    drop(list);
    let mut got = Got::new(Array { width, height, channels: c, values });
    // OpenEXR's colour is premultiplied by its alpha ("associated"), always.
    got.tone = Tone { premultiplied: c == 2 || c == 4, ..Tone::default() };
    Ok(got)
}

/// Whether a channel list (`chlist`) holds a channel sampled other than
/// once a pixel.
fn subsampled(list: &[u8]) -> bool {
    let mut at = 0;
    while at < list.len() && list[at] != 0 {
        let Some(end) = list[at..].iter().position(|&b| b == 0).map(|p| at + p) else { return false };
        let Some(s) = list.get(end + 9..end + 17) else { return false };
        if i32::from_le_bytes(s[..4].try_into().unwrap()) != 1 || i32::from_le_bytes(s[4..].try_into().unwrap()) != 1 {
            return true;
        }
        at = end + 17;
    }
    false
}

/// The crate's error in one line.
fn words(e: &exr::error::Error) -> String {
    let text = e.to_string();
    crate::text::py_strip(text.lines().next().unwrap_or("")).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compression_is_found_in_the_header() {
        let mut h = b"\x76\x2f\x31\x01\x02\0\0\0".to_vec();
        h.extend_from_slice(b"channels\0chlist\0");
        h.extend_from_slice(&1i32.to_le_bytes());
        h.push(0);
        h.extend_from_slice(b"compression\0compression\0");
        h.extend_from_slice(&1i32.to_le_bytes());
        h.push(10);
        h.push(0);
        assert_eq!(compression(&h), Some(10));
        assert_eq!(compression(&h[..20]), None);
    }

    #[test]
    fn the_raw_shape_is_the_data_window_and_channels() {
        let mut h = b"\x76\x2f\x31\x01\x02\0\0\0".to_vec();
        h.extend_from_slice(b"channels\0chlist\0");
        let mut list = Vec::new();
        for (name, t) in [(&b"B"[..], 1i32), (b"G", 1), (b"R", 2)] {
            list.extend_from_slice(name);
            list.push(0);
            list.extend_from_slice(&t.to_le_bytes());
            list.extend_from_slice(&[0; 4]);
            list.extend_from_slice(&1i32.to_le_bytes());
            list.extend_from_slice(&1i32.to_le_bytes());
        }
        list.push(0);
        h.extend_from_slice(&(list.len() as i32).to_le_bytes());
        h.extend_from_slice(&list);
        h.extend_from_slice(b"dataWindow\0box2i\0");
        h.extend_from_slice(&16i32.to_le_bytes());
        for v in [-2i32, 0, 1_000_000, 9] {
            h.extend_from_slice(&v.to_le_bytes());
        }
        h.push(0);
        // a float channel: every channel taken as 4 bytes
        assert_eq!(raw_shape(&h), Some((1_000_003, 10, 12)));
        h[5] |= 0x10; // the version field's bit 12: multi-part
        assert_eq!(raw_shape(&h), None);
    }

    fn header(attrs: &[(&str, &str, Vec<u8>)]) -> Vec<u8> {
        let mut h = b"\x76\x2f\x31\x01\x02\0\0\0".to_vec();
        for (name, kind, value) in attrs {
            h.extend_from_slice(name.as_bytes());
            h.push(0);
            h.extend_from_slice(kind.as_bytes());
            h.push(0);
            h.extend_from_slice(&(value.len() as i32).to_le_bytes());
            h.extend_from_slice(value);
        }
        h.push(0);
        h
    }

    fn ints(v: [i32; 4]) -> Vec<u8> {
        v.iter().flat_map(|x| x.to_le_bytes()).collect()
    }

    #[test]
    fn openexr_s_header_refusals() {
        let refuses = |attrs: &[(&str, &str, Vec<u8>)]| {
            let h = header(attrs);
            let (list, _) = attributes(&h).unwrap();
            openexr_refuses(&list, &h)
        };
        let float = |v: f32| v.to_le_bytes().to_vec();
        assert!(!refuses(&[("pixelAspectRatio", "float", float(1.0)), ("screenWindowWidth", "float", float(f32::NAN))]));
        for p in [-1.0, 0.0, 9e-7, 1.1e6, f32::NAN, f32::INFINITY] {
            assert!(refuses(&[("pixelAspectRatio", "float", float(p))]), "{p}");
        }
        assert!(!refuses(&[("pixelAspectRatio", "float", float(1e-6))]) && !refuses(&[("pixelAspectRatio", "float", float(1e6))]));
        assert!(refuses(&[("screenWindowWidth", "float", float(-1.0))]));
        assert!(refuses(&[("displayWindow", "box2i", ints([5, 5, 2, 2]))]));
        assert!(refuses(&[("dataWindow", "box2i", ints([0, 0, 0x3fff_ffff, 3]))]));
        assert!(!refuses(&[("displayWindow", "box2i", ints([0, 0, 0x3fff_fffe, 3]))]));
        assert!(refuses(&[("displayWindow", "box2i", ints([-0x3fff_ffff, 0, 3, 3]))]));
        // an attribute of another type than its name's is not OpenEXR's
        assert!(!refuses(&[("pixelAspectRatio", "doubl", float(-1.0))]));
    }

    #[test]
    fn values_the_crate_refuses_are_put_right_in_a_copy() {
        let data = ints([0, 0, 52, 36]);
        let fixed = |attrs: &[(&str, &str, Vec<u8>)]| {
            let h = header(attrs);
            let (list, end) = attributes(&h).unwrap();
            crate_header(&list, &h, end).map(|c| attributes(&c).unwrap().0.iter().map(|(n, k, v)| (n.to_vec(), k.to_vec(), c[v.clone()].to_vec())).collect::<Vec<_>>())
        };
        let sound = [
            ("compression", "compression", vec![0]),
            ("dataWindow", "box2i", data.clone()),
            ("displayWindow", "box2i", data.clone()),
            ("lineOrder", "lineOrder", vec![0]),
            ("type", "string", b"scanlineimage".to_vec()),
        ];
        assert_eq!(fixed(&sound), None);
        let mut odd = sound.clone();
        odd[4].2 = b"scanlinXimage".to_vec();
        odd[3].2 = vec![7];
        let got = fixed(&odd).unwrap();
        assert_eq!(got[4].0, b"Type");
        assert_eq!(got[3].2, [0]);
        let mut renamed = sound.clone();
        renamed[2].0 = "displayWindoW";
        let got = fixed(&renamed).unwrap();
        assert_eq!((got[2].0.as_slice(), got[2].1.as_slice(), &got[2].2), (&b"displayWindow"[..], &b"box2i"[..], &data));
        let mut retyped = sound.clone();
        retyped[0].1 = "compresSion";
        let got = fixed(&retyped).unwrap();
        assert_eq!((got[0].1.as_slice(), &got[0].2), (&b"compression"[..], &vec![3]), "OpenEXR's default: ZIP");
        let mut edge = sound.clone();
        edge[2].2 = ints([0, 0, 0x3fff_fffe, 3]);
        assert_eq!(fixed(&edge).unwrap()[2].2, data, "the crate's limit is one less than OpenEXR's");
    }

    #[test]
    fn a_channel_sampled_other_than_once_a_pixel() {
        let entry = |x: i32, y: i32| {
            let mut e = b"Y\0".to_vec();
            e.extend_from_slice(&1i32.to_le_bytes());
            e.extend_from_slice(&[0; 4]);
            e.extend_from_slice(&x.to_le_bytes());
            e.extend_from_slice(&y.to_le_bytes());
            e
        };
        assert!(!subsampled(&[entry(1, 1), vec![0]].concat()));
        assert!(subsampled(&[entry(1, 1), entry(2, 2), vec![0]].concat()));
        assert!(!subsampled(&entry(2, 2)[..10]));
    }
}
