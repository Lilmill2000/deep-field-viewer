//! Photoshop ("Adobe Photoshop File Formats Specification"): the finished
//! picture in red, green and blue, 8 or 16 bits, packed in runs, with its
//! profile, its resolution and its details among the image resources.
//!
//! A picture that can be seen through has a layer too: Photoshop shows the
//! opacity of a flat one as a channel beside it, not as transparency. The
//! finished picture is then stored on white, with its opacity, and the number
//! of layers is negative, which says so.

use std::io::SeekFrom;

use super::pnm::{channel, start, too_big, Picture, Values};
use super::runs::Runs;
use super::{io_refusal, Out, Page};
use crate::error::Error;
use crate::export::formats::{check_size, save};
use crate::export::Refusal;
use crate::meta::iptc;

/// PackBits.
const RUNS: Runs = Runs { least: 3, most: 128, most_other: 128, run: |n| (257 - n) as u8, other: |n| (n - 1) as u8 };

pub fn write(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let p = Picture::of(page, true)?;
    check_size(save("psd").expect("a save format"), p.w as u64, p.h as u64, None).map_err(Refusal::Words)?;
    let alpha = p.channels == 4;
    let deep = match p.samples {
        Values::U8(_) => false,
        Values::U16(_) => true,
        Values::F32(_) => return Err(Refusal::Words(Error::internal("Photoshop is written in whole numbers only"))),
    };
    let mut head = b"8BPS\0\x01\0\0\0\0\0\0\0".to_vec();
    head.push(p.channels as u8);
    head.extend_from_slice(&p.h.to_be_bytes());
    head.extend_from_slice(&(p.w as u32).to_be_bytes());
    // The bits, red green and blue, and nothing about colours.
    head.extend_from_slice(&[0, if deep { 16 } else { 8 }, 0, 3, 0, 0, 0, 0]);
    let resources = resources(page)?;
    head.extend_from_slice(&(resources.len() as u32).to_be_bytes());
    let mut file = File { page, p, out, at: 0, lines: 0, all: p.h as u64 * if alpha { 8 } else { 3 } };
    file.put(&head)?;
    file.put(&resources)?;
    if alpha { file.layer()? } else { file.put(&[0; 4])? }
    file.planes(&[0, 1, 2, 3][..p.channels], true)
}

/// What the file says beside its pixels.
fn resources(page: &Page) -> Result<Vec<u8>, Refusal> {
    let mut out = Vec::new();
    // (A profile may have megabytes, and so may the details.)
    let parts = [page.icc, page.meta.exif.as_deref(), page.meta.xmp.as_deref(), page.meta.iptc.as_deref()];
    let all = parts.iter().flatten().map(|p| p.len() + 32).sum::<usize>();
    crate::room::more(&mut out, all + 256).map_err(|_| Refusal::Words(Error::memory(crate::messages::NO_MEMORY_SAVE)))?;
    let mut put = |number: u16, data: &[u8]| {
        out.extend_from_slice(b"8BIM");
        out.extend_from_slice(&number.to_be_bytes());
        // (Without a name.)
        out.extend_from_slice(&[0, 0]);
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(data);
        out.resize(out.len().next_multiple_of(2), 0);
    };
    // Pixels an inch in 65,536ths, across and down; shown in inches.
    let ppi = ((page.ppi * 65536.0).round() as u32).to_be_bytes();
    let line = [ppi, [0, 1, 0, 1]].concat();
    put(1005, &[&line[..], &line].concat());
    for (number, data) in [(1039, page.icc), (1058, page.meta.exif.as_deref()), (1060, page.meta.xmp.as_deref())] {
        if let Some(data) = data {
            put(number, data);
        }
    }
    if let Some(records) = &page.meta.iptc {
        out.extend(iptc::resource(records).unwrap_or_default());
    }
    Ok(out)
}

struct File<'a, 'b> {
    page: &'a Page<'a>,
    p: Picture<'a>,
    out: &'b mut dyn Out,
    /// The bytes written.
    at: u64,
    /// The rows of single channels written, and how many there are.
    lines: u64,
    all: u64,
}

impl File<'_, '_> {
    fn put(&mut self, bytes: &[u8]) -> Result<(), Refusal> {
        self.at += bytes.len() as u64;
        start(self.out, bytes)
    }

    /// Put `bytes` over those written at `at`.
    fn over(&mut self, at: u64, bytes: &[u8]) -> Result<(), Refusal> {
        self.out.seek(SeekFrom::Start(at)).map_err(io_refusal)?;
        start(self.out, bytes)?;
        self.out.seek(SeekFrom::Start(self.at)).map(drop).map_err(io_refusal)
    }

    /// The picture as it is, as the only layer: red, green, blue and its opacity.
    /// (Photoshop itself has the opacity first. Each channel says which it is, but
    /// Pillow takes them to be in this order, and to begin at even places.)
    fn layer(&mut self) -> Result<(), Refusal> {
        const NAME: &[u8; 8] = b"\x07Layer 1";
        let (w, h) = ((self.p.w as u32).to_be_bytes(), self.p.h.to_be_bytes());
        let begin = self.at;
        // The length of all this, that of the layers, and -1 of them; from the
        // top left corner to the bottom right one; four channels.
        self.put(&[&[0; 8][..], &[255; 2], &[0; 8], &h, &w, &[0, 4]].concat())?;
        let channels = self.at;
        // (Each has its number, opacity's is -1, and its length.)
        self.put(&[[0; 6], [0, 1, 0, 0, 0, 0], [0, 2, 0, 0, 0, 0], [255, 255, 0, 0, 0, 0]].concat())?;
        // Drawn as it is, opaque, and seen; no mask; its name.
        self.put(&[&b"8BIMnorm\xff\0\0\0"[..], &[0, 0, 0, 16], &[0; 8], NAME].concat())?;
        for i in 0..4 {
            let from = self.at;
            self.planes(&[i], false)?;
            let len = (self.at - from) as u32;
            self.over(channels + i as u64 * 6 + 2, &len.to_be_bytes())?;
        }
        let layers = (self.at - begin - 8) as u32;
        // No mask for all of it.
        self.put(&[0; 4])?;
        self.over(begin, &[(layers + 8).to_be_bytes(), layers.to_be_bytes()].concat())
    }

    /// These channels in runs: how long each row is, then the rows. `finished`:
    /// on white, as the finished picture is stored.
    fn planes(&mut self, channels: &[usize], finished: bool) -> Result<(), Refusal> {
        let p = self.p;
        self.put(&[0, 1])?;
        let table = self.at;
        let lines = channels.len() as u32 * p.h;
        self.put(&vec![0; lines as usize * 2])?;
        let make = |i: u32, line: &mut [u8]| {
            let (c, y) = (channels[(i / p.h) as usize], i % p.h);
            let white = finished && p.channels == 4 && c < 3;
            match p.samples {
                Values::U8(v) if white => channel(p.row(v, y), 4, line, |s| [on_white(s[c], s[3], 255) as u8]),
                Values::U8(v) => channel(p.row(v, y), p.channels, line, |s| [s[c]]),
                Values::U16(v) if white => channel(p.row(v, y), 4, line, |s| (on_white(s[c], s[3], 65535) as u16).to_be_bytes()),
                Values::U16(v) => channel(p.row(v, y), p.channels, line, |s| s[c].to_be_bytes()),
                Values::F32(_) => {}
            }
        };
        let line = p.w * if matches!(p.samples, Values::U8(_)) { 1 } else { 2 };
        let (page, before, all) = (self.page, self.lines, self.all);
        let told = |done: u32| (page.rows_done)(((before + done as u64) * p.h as u64 / all) as u32);
        let mut lengths = RUNS.lines(page, self.out, lines, line, &make, &[], &told)?;
        self.lines += lines as u64;
        self.at += lengths.iter().map(|n| *n as u64).sum::<u64>();
        if !finished && self.at % 2 != 0 {
            // (To an even place by the byte that says nothing.)
            self.put(&[0x80])?;
            lengths[lines as usize - 1] += 1;
        }
        // (The specification's limit, and Photoshop's.)
        if self.at > 2 << 30 {
            return Err(too_big(&p, "Photoshop can't hold more than 2 GB"));
        }
        self.over(table, &Vec::from_iter(lengths.iter().flat_map(|n| (*n as u16).to_be_bytes())))
    }
}

/// `v` with the opacity `a` on white, both up to `most`.
fn on_white(v: impl Into<u32>, a: impl Into<u32>, most: u32) -> u32 {
    let (v, a) = (v.into(), a.into());
    (v * a + most * (most - a) + most / 2) / most
}
