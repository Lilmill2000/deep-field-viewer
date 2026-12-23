//! What a JPEG 2000 file says of its picture before any of it is decoded:
//! the boxes of a .jp2 (T.800, annex I; .jpx: T.801, annex M), and the size
//! marker (SIZ) of the codestream in them, or of a bare one.

use std::ops::Range;

/// The colours the channels stand for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Space {
    /// The file doesn't say: by the number of channels.
    Unsaid,
    Grey,
    Rgb,
    /// Luminance and two colour differences.
    Ycc,
    Cmyk,
    /// CIELab (T.801, M.11.7.4).
    Lab,
}

/// A component's samples.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sampling {
    pub precision: u32,
    pub signed: bool,
    /// Every how many-th column and row of the reference grid has a sample.
    pub dx: u32,
    pub dy: u32,
}

impl Sampling {
    /// The component's first sample of the picture on its own grid, column and
    /// row, and how many there are across and down.
    pub fn grid(&self, size: &Size) -> [u32; 4] {
        let (x0, y0) = (size.x0.div_ceil(self.dx), size.y0.div_ceil(self.dy));
        [x0, y0, size.x1.div_ceil(self.dx) - x0, size.y1.div_ceil(self.dy) - y0]
    }
}

/// SIZ: the picture and its tiles on the reference grid.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Size {
    pub x0: u32,
    pub y0: u32,
    pub x1: u32,
    pub y1: u32,
    pub tile_w: u32,
    pub tile_h: u32,
    pub tile_x0: u32,
    pub tile_y0: u32,
    pub comps: Vec<Sampling>,
}

impl Size {
    /// The marker's contents, from its length on.
    fn read(d: &[u8]) -> Option<Size> {
        let v = |i: usize| be32(d, 4 + 4 * i);
        let count = be16(d, 36)? as usize;
        let comps = (0..count).map(|i| {
            let c = d.get(38 + 3 * i..41 + 3 * i)?;
            Some(Sampling { precision: (c[0] & 0x7F) as u32 + 1, signed: c[0] & 0x80 != 0, dx: c[1] as u32, dy: c[2] as u32 })
        });
        let size = Size {
            x1: v(0)?,
            y1: v(1)?,
            x0: v(2)?,
            y0: v(3)?,
            tile_w: v(4)?,
            tile_h: v(5)?,
            tile_x0: v(6)?,
            tile_y0: v(7)?,
            comps: comps.collect::<Option<_>>()?,
        };
        let sound = size.x0 < size.x1
            && size.y0 < size.y1
            && size.x1 <= i32::MAX as u32
            && size.y1 <= i32::MAX as u32
            && size.tile_w > 0
            && size.tile_h > 0
            && size.tile_x0 <= size.x0
            && size.tile_y0 <= size.y0
            && size.tile_x0 as u64 + size.tile_w as u64 > size.x0 as u64
            && size.tile_y0 as u64 + size.tile_h as u64 > size.y0 as u64
            && !size.comps.is_empty()
            && size.comps.iter().all(|c| c.dx > 0 && c.dy > 0 && c.precision <= 38);
        sound.then_some(size)
    }

    /// Tiles across and down.
    pub fn tiles(&self) -> (u64, u64) {
        let n = |to: u32, from: u32, step: u32| (to as u64 - from as u64).div_ceil(step as u64);
        (n(self.x1, self.tile_x0, self.tile_w), n(self.y1, self.tile_y0, self.tile_h))
    }

    /// Where tile `i` lies: x0, y0, x1, y1.
    pub fn tile(&self, i: u64) -> [i32; 4] {
        let across = self.tiles().0;
        let edge = |n: u64, from: u32, step: u32, least: u32, most: u32| (from as u64 + n * step as u64).clamp(least as u64, most as u64) as i32;
        let x = |n: u64| edge(n, self.tile_x0, self.tile_w, self.x0, self.x1);
        let y = |n: u64| edge(n, self.tile_y0, self.tile_h, self.y0, self.y1);
        [x(i % across), y(i / across), x(i % across + 1), y(i / across + 1)]
    }
}

/// A palette: what a component's numbers stand for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Palette {
    pub entries: usize,
    /// Of each column: its samples, and the entries one after the other.
    pub columns: Vec<(Sampling, Vec<u32>)>,
}

/// Where a channel comes from: a component, and the palette's column it is
/// looked up in, if any.
pub type Source = (usize, Option<usize>);

/// The boxes that say something of the picture.
#[derive(Clone, Debug, PartialEq)]
pub struct Boxes {
    pub space: Space,
    /// Of L*, a* and b*, how wide their numbers range and where 0 lies, when
    /// the file says so.
    pub lab: Option<[u32; 6]>,
    /// The bytes of an ICC profile.
    pub icc: Option<Range<usize>>,
    pub palette: Option<Palette>,
    /// `cmap`: every channel's source.
    pub channels: Vec<Source>,
    /// `cdef`: channel, type, association; None without the box.
    pub definitions: Option<Vec<[u16; 3]>>,
    /// Pixels an inch, across.
    pub ppi: Option<f64>,
    /// The codestream's bytes.
    pub stream: Range<usize>,
}

pub(super) fn be16(d: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(d.get(at..at.checked_add(2)?)?.try_into().ok()?))
}

fn be32(d: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(d.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

/// The start of a codestream: SOC, then SIZ.
const START: [u8; 4] = [0xFF, 0x4F, 0xFF, 0x51];

/// The boxes in `within`, one after the other: their type and contents.
fn boxes(d: &[u8], within: Range<usize>) -> impl Iterator<Item = ([u8; 4], Range<usize>)> + '_ {
    let mut at = within.start;
    std::iter::from_fn(move || {
        let kind: [u8; 4] = d.get(at + 4..at + 8)?.try_into().ok()?;
        if at + 8 > within.end {
            return None;
        }
        let (body, end) = match be32(d, at)? {
            0 => (at + 8, within.end),
            1 => (at + 16, at.checked_add(usize::try_from((be32(d, at + 8)? as u64) << 32 | be32(d, at + 12)? as u64).ok()?)?),
            n => (at + 8, at + n as usize),
        };
        if end < body || body > within.end {
            return None;
        }
        at = end;
        Some((kind, body..end.min(within.end)))
    })
}

impl Boxes {
    /// Of a file, or of a bare codestream. None when there is no codestream.
    pub fn read(d: &[u8]) -> Option<Boxes> {
        let mut found = Boxes {
            space: Space::Unsaid,
            lab: None,
            icc: None,
            palette: None,
            channels: Vec::new(),
            definitions: None,
            ppi: None,
            stream: 0..d.len(),
        };
        if d.starts_with(&START) {
            return Some(found);
        }
        let mut stream = None;
        for (kind, body) in boxes(d, 0..d.len()) {
            match &kind {
                b"jp2h" => found.header(d, body),
                // (A .jpx may keep the colours of its layers here.)
                b"jplh" if !found.has_colour() => {
                    for (kind, body) in boxes(d, body) {
                        if &kind == b"cgrp" {
                            found.header(d, body);
                        }
                    }
                }
                b"jp2c" => {
                    stream = Some(body);
                    break;
                }
                _ => {}
            }
        }
        // A file whose boxes are broken may still have a sound codestream.
        let begins = |r: &Range<usize>| d[r.clone()].starts_with(&START);
        found.stream = match stream.filter(begins) {
            Some(stream) => stream,
            None => d.windows(4).position(|w| w == START)?..d.len(),
        };
        Some(found)
    }

    fn has_colour(&self) -> bool {
        self.space != Space::Unsaid || self.icc.is_some()
    }

    fn header(&mut self, d: &[u8], within: Range<usize>) {
        for (kind, body) in boxes(d, within) {
            let b = &d[body.clone()];
            match &kind {
                // (Of several, the first that is understood.)
                b"colr" if !self.has_colour() => match b.first() {
                    Some(1) => {
                        self.space = match be32(b, 3) {
                            Some(16) => Space::Rgb,
                            Some(17) => Space::Grey,
                            // sYCC and e-sYCC; the YCbCr of video and of photos.
                            Some(18 | 24 | 1 | 3 | 4) => Space::Ycc,
                            Some(12) => Space::Cmyk,
                            Some(14) => Space::Lab,
                            _ => Space::Unsaid,
                        };
                        // (Then the illuminant: white is shown as white.)
                        self.lab = (b.len() == 35).then(|| [0, 1, 2, 3, 4, 5].map(|i| be32(b, 7 + 4 * i).unwrap_or(0)));
                    }
                    Some(2 | 3) if b.len() > 3 + 128 => {
                        self.icc = Some(body.start + 3..body.end);
                        // (What the channels are the profile says as well.)
                        if b.get(3 + 16..3 + 20) == Some(b"CMYK") {
                            self.space = Space::Cmyk;
                        }
                    }
                    _ => {}
                },
                b"pclr" => self.palette = palette(b),
                b"cmap" => {
                    self.channels = (b.chunks_exact(4))
                        .map(|c| (u16::from_be_bytes([c[0], c[1]]) as usize, (c[2] == 1).then_some(c[3] as usize)))
                        .collect()
                }
                b"cdef" => {
                    let count = be16(b, 0).unwrap_or(0) as usize;
                    let three = |c: &[u8]| [0, 2, 4].map(|i| u16::from_be_bytes([c[i], c[i + 1]]));
                    self.definitions = Some(b.get(2..).unwrap_or(&[]).chunks_exact(6).take(count).map(three).collect());
                }
                b"res " => {
                    let mut said = [None; 2];
                    for (kind, body) in boxes(d, body) {
                        match &kind {
                            b"resd" => said[0] = resolution(&d[body]),
                            b"resc" => said[1] = resolution(&d[body]),
                            _ => {}
                        }
                    }
                    self.ppi = said[0].or(said[1]);
                }
                _ => {}
            }
        }
        // (A palette without a map, or a map without one, is not to be used.)
        if self.palette.is_none() || self.channels.is_empty() {
            (self.palette, self.channels) = (None, Vec::new());
        }
    }
}

/// `pclr`.
fn palette(b: &[u8]) -> Option<Palette> {
    let (entries, columns) = (be16(b, 0)? as usize, *b.get(2)? as usize);
    let kinds: Vec<Sampling> = (b.get(3..3 + columns)?.iter())
        .map(|&v| Sampling { precision: (v & 0x7F) as u32 + 1, signed: v & 0x80 != 0, dx: 1, dy: 1 })
        .collect();
    if entries == 0 || entries > 1024 || columns == 0 || kinds.iter().any(|k| k.precision > 32) {
        return None;
    }
    let mut read = Palette { entries, columns: kinds.iter().map(|&k| (k, Vec::with_capacity(entries))).collect() };
    let mut at = 3 + columns;
    for _ in 0..entries {
        for (kind, values) in &mut read.columns {
            let n = kind.precision.div_ceil(8) as usize;
            values.push(b.get(at..at + n)?.iter().fold(0, |v, &b| v << 8 | b as u32));
            at += n;
        }
    }
    Some(read)
}

/// `resd` or `resc`: pixels an inch, across.
fn resolution(b: &[u8]) -> Option<f64> {
    let (over, under) = (be16(b, 4)? as f64, be16(b, 6)? as f64);
    let exponent = *b.get(9)? as i8 as i32;
    let ppi = over / under * 10f64.powi(exponent) * 0.0254;
    (over > 0.0 && under > 0.0 && ppi.is_finite()).then_some(ppi)
}

/// What a file says of its picture.
#[derive(Clone, Debug, PartialEq)]
pub struct Said {
    pub boxes: Boxes,
    pub size: Size,
}

impl Said {
    /// None for a file without a codestream whose size makes sense.
    pub fn read(d: &[u8]) -> Option<Said> {
        let boxes = Boxes::read(d)?;
        let size = Size::read(d[boxes.stream.clone()].get(4..)?)?;
        Some(Said { boxes, size })
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    fn boxed(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        [&(body.len() as u32 + 8).to_be_bytes()[..], kind, body].concat()
    }

    pub fn siz(w: u32, h: u32, comps: &[[u8; 3]]) -> Vec<u8> {
        let mut d = START.to_vec();
        d.extend((38 + 3 * comps.len() as u16).to_be_bytes());
        d.extend([0, 0]);
        for v in [w, h, 0, 0, w, h, 0, 0] {
            d.extend(v.to_be_bytes());
        }
        d.extend((comps.len() as u16).to_be_bytes());
        d.extend(comps.concat());
        d
    }

    #[test]
    fn the_boxes_of_a_file() {
        let palette = [&[0, 2, 3, 7, 7, 7][..], &[1, 2, 3, 200, 201, 202]].concat();
        let colr = [&[2, 0, 0][..], &[9; 200]].concat();
        let res = boxed(b"resd", &[0, 100, 0, 1, 0x46, 0x50, 0, 100, 2, 0]);
        let header = [
            boxed(b"ihdr", &[0; 14]),
            boxed(b"colr", &[7, 0, 0]),
            boxed(b"colr", &colr),
            boxed(b"pclr", &palette),
            boxed(b"cmap", &[0, 0, 1, 0, 0, 0, 1, 1, 0, 0, 1, 2]),
            boxed(b"cdef", &[0, 1, 0, 3, 0, 1, 0, 0]),
            boxed(b"res ", &res),
        ]
        .concat();
        let mut file = boxed(b"jP  ", b"\r\n\x87\n");
        file.extend(boxed(b"jp2h", &header));
        let stream = siz(40, 30, &[[7, 1, 1]]);
        // (Its length is not said: to the end of the file.)
        file.extend([0, 0, 0, 0]);
        file.extend(b"jp2c");
        file.extend(&stream);
        let said = Said::read(&file).unwrap();
        let b = &said.boxes;
        assert_eq!(&file[b.icc.clone().unwrap()], [9; 200]);
        assert_eq!(b.palette.as_ref().unwrap().columns[1].1, [2, 201]);
        assert_eq!(b.channels, [(0, Some(0)), (0, Some(1)), (0, Some(2))]);
        assert_eq!(b.definitions, Some(vec![[3, 1, 0]]));
        assert!((b.ppi.unwrap() - 180.0 * 0.0254).abs() < 1e-9);
        assert_eq!(&file[b.stream.clone()], stream);
        assert_eq!((said.size.x1, said.size.y1, said.size.comps.len()), (40, 30, 1));
        // Its boxes broken, the codestream is still found; and a bare one.
        file[12] = 0xFF;
        assert_eq!(Said::read(&file).unwrap().size.x1, 40);
        assert_eq!(Said::read(&stream).unwrap().boxes.stream, 0..stream.len());
    }

    #[test]
    fn sizes_that_make_no_sense() {
        assert!(Said::read(&siz(0, 30, &[[7, 1, 1]])).is_none());
        assert!(Said::read(&siz(u32::MAX, 30, &[[7, 1, 1]])).is_none());
        assert!(Said::read(&siz(40, 30, &[[7, 0, 1]])).is_none());
        assert!(Said::read(&siz(40, 30, &[])).is_none());
        let sound = siz(40, 30, &[[7, 1, 1]]);
        for n in 0..sound.len() {
            assert!(Said::read(&sound[..n]).is_none());
        }
    }
}
