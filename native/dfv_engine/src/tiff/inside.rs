//! What a strip or tile can hold besides packed samples (P6-F6): fax pages
//! (`fax.rs`), and WebP, JPEG 2000 and JPEG XL pictures, by the readers of
//! those files (`small::webp::samples`, `rare::jp2::samples`, `jxl::samples`).
//!
//! - The codes: fax 2, 3, 4 and 32771; WebP 50001 (34927 at first); JPEG 2000
//!   34712 (33004 lossy, and Aperio's 33003 and 33005); JPEG XL 50002 (52546
//!   where a DNG has it).
//! - As in tifffile, the predictor and the order of the bits (FillOrder) are
//!   not for pictures. For fax the order counts, and `fax.rs` sees to it.
//! - A picture gives red, green and blue whatever PhotometricInterpretation 6
//!   says: its own data has the differences undone. In JPEG 2000 they may be
//!   left as they are (Aperio's 33003 always; Python shows those in wrong
//!   colours): then they are undone here.
//! - A picture smaller than its strip or tile is one at the picture's edge that
//!   wasn't filled up; of a taller one the rows that are too many are cut off.

use std::sync::atomic::AtomicI32;

use super::samples::{Dtype, Num};
use super::strips::Codec;
use super::{jpeg, Page};
use crate::error::{Error, ErrorKind};
use crate::fax::{self, Fax};
use crate::jxl::samples as jxl;
use crate::rare::jp2::samples as jp2;
use crate::small::webp::samples as webp;

/// A page's fax coding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FaxOf {
    compression: u16,
    options: u32,
    lsb_first: bool,
}

/// What `Spec::decode_warned` warns of when rows of a fax page were damaged.
pub(super) const FAX_DAMAGED: &str = "fax rows are damaged";

impl FaxOf {
    pub(super) fn strip(self, cols: usize, rows: usize) -> Result<Fax, String> {
        let (Ok(width), Ok(rows)) = (u32::try_from(cols), u32::try_from(rows)) else { return Err("a fax page of that size".into()) };
        Fax::from_tiff(self.compression as u64, self.options as u64, width, rows, self.lsb_first).ok_or_else(|| "no fax coding".into())
    }

    /// A strip's or tile's rows into `out`, 8 pixels a byte: how many bytes of
    /// them there are. What is missing is white.
    pub(super) fn decode(self, data: &[u8], rows: usize, cols: usize, out: &mut [u8], warn: &mut Option<String>) -> Result<usize, String> {
        let fax = self.strip(cols, rows)?;
        let mut read = fax::Rows::new(data, fax).map_err(said)?;
        let n = read.read(&mut out[..rows * fax.stride()]).map_err(said)?;
        if read.damaged() > 0 {
            warn.get_or_insert_with(|| FAX_DAMAGED.into());
        }
        Ok(n as usize * fax.stride())
    }
}

/// A picture in each strip or tile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Picture {
    kind: Kind,
    /// Samples a pixel, and their type.
    channels: u8,
    dtype: Dtype,
    /// The rows of a strip or tile, but for the last strip.
    rows: u32,
    /// What decoding one may take, beside the samples.
    most: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Webp,
    Jpeg2000 { differences: bool },
    JpegXl,
}

/// Whether this compression is JPEG 2000.
pub(super) fn jpeg_2000(compression: u64) -> bool {
    matches!(compression, 33003 | 33004 | 33005 | 34712)
}

/// Whether the strips or tiles hold pictures.
pub(super) fn pictures(compression: u64) -> bool {
    jpeg_2000(compression) || matches!(compression, 34927 | 50001 | 50002 | 52546)
}

/// The page's codec, if it is one of these. Err: it can't be read with these samples.
pub(super) fn codec(p: &Page, dt: Dtype, bits: u64, spp: usize) -> Result<Option<Codec>, String> {
    if matches!(p.compression, 2 | 3 | 4 | 32771) {
        if bits != 1 || spp != 1 {
            return Err(format!("its fax data holds {spp} samples of {bits} bits a pixel"));
        }
        let of = FaxOf { compression: p.compression as u16, options: p.fax_options.min(u32::MAX as u64) as u32, lsb_first: p.fillorder == 2 };
        return Ok(Some(Codec::Fax(of)));
    }
    let kind = match p.compression {
        34927 | 50001 => Kind::Webp,
        c if jpeg_2000(c) => Kind::Jpeg2000 { differences: p.differences },
        50002 | 52546 => Kind::JpegXl,
        _ => return Ok(None),
    };
    let fits = match kind {
        Kind::Webp => dt == Dtype::U8 && matches!(spp, 3 | 4),
        Kind::Jpeg2000 { .. } => matches!((dt.num, dt.size), (Num::U | Num::I, 1 | 2)),
        Kind::JpegXl => jxl_type(dt).is_some() && spp <= 4,
    };
    if !fits || bits > dt.size as u64 * 8 {
        return Err(format!("its {} data holds {spp} samples of {bits} bits a pixel", super::compression_name(p.compression)));
    }
    let (rows, cols) = if p.tiled() { (p.tilelength, p.tilewidth) } else { (p.rowsperstrip.min(p.height), p.width) };
    let (Ok(rows), Ok(cols)) = (u32::try_from(rows), u32::try_from(cols)) else { return Err("its strips or tiles are too big".into()) };
    let samples = rows as u128 * cols as u128 * spp as u128;
    let takes = match kind {
        Kind::Webp => webp::memory(cols as usize, rows as usize),
        Kind::Jpeg2000 { .. } => jp2::memory(samples, dt.size > 1),
        Kind::JpegXl => jxl::memory(samples),
    };
    // (Twice what a sound one asks for.)
    let most = takes.saturating_mul(2).saturating_add(16 << 20).min(u64::MAX as u128) as u64;
    Ok(Some(Codec::Picture(Picture { kind, channels: spp as u8, dtype: dt, rows, most })))
}

fn jxl_type(dt: Dtype) -> Option<jxl::Type> {
    Some(match (dt.num, dt.size) {
        (Num::U, 1) => jxl::Type::U8,
        (Num::U, 2) => jxl::Type::U16,
        (Num::F, 2) => jxl::Type::F16,
        (Num::F, 4) => jxl::Type::F32,
        _ => return None,
    })
}

/// What an error of these readers comes to as a piece's.
pub(super) fn said(e: Error) -> String {
    match e.kind {
        ErrorKind::Memory | ErrorKind::TooBig => jpeg::NO_ROOM.into(),
        // (Its reason speaks of a file of its own.)
        ErrorKind::Unreadable if !e.said.is_empty() => e.said.join("; "),
        _ => e.reason,
    }
}

impl Picture {
    /// Decoding one takes about so many bytes beside its samples (`most`: twice that).
    pub(super) fn memory(&self) -> u64 {
        self.most / 2
    }

    /// The picture's width and height, when it goes into a strip or tile of `rows` x `cols`.
    fn size(&self, data: &[u8], rows: usize, cols: usize) -> Result<(usize, usize), String> {
        let size = match self.kind {
            Kind::Webp => webp::size(data),
            Kind::Jpeg2000 { .. } => jp2::size(data),
            Kind::JpegXl => Some(jxl::size(data).map_err(said)?),
        };
        let Some((w, h)) = size.filter(|&(w, h)| w > 0 && h > 0) else { return Err(format!("no {} picture is there", self.name())) };
        let (w, h) = (w as usize, h as usize);
        // (The last strip may be as long as the others.)
        if w > cols || h > (self.rows as usize).max(rows) {
            return Err(format!("its {} picture of {w} x {h} pixels is larger than its strip or tile", self.name()));
        }
        Ok((w, h))
    }

    /// Whether `data` begins as such a picture.
    pub(super) fn fits(&self, data: &[u8], rows: usize, cols: usize) -> Result<(), String> {
        self.size(data, rows, cols).map(|_| ())
    }

    /// The picture in `data` as the samples of `rows` rows of `cols` pixels.
    pub(super) fn decode(&self, data: &[u8], rows: usize, cols: usize, out: &mut [u8], cancel: &AtomicI32, workers: usize) -> Result<usize, String> {
        let (w, h) = self.size(data, rows, cols)?;
        let px = self.channels as usize * self.dtype.size;
        let out = &mut out[..rows * cols * px];
        if (w, h) == (cols, rows) {
            return self.samples(data, out, cancel, workers).map(|()| rows * cols * px);
        }
        let mut own = Vec::new();
        own.try_reserve_exact(w * h * px).map_err(|_| jpeg::NO_ROOM.to_string())?;
        own.resize(w * h * px, 0);
        self.samples(data, &mut own, cancel, workers)?;
        out.fill(0);
        for (from, to) in own.chunks_exact(w * px).zip(out.chunks_exact_mut(cols * px)) {
            to[..w * px].copy_from_slice(from);
        }
        Ok(rows * cols * px)
    }

    fn samples(&self, data: &[u8], out: &mut [u8], cancel: &AtomicI32, workers: usize) -> Result<(), String> {
        let channels = self.channels as usize;
        let done = match self.kind {
            Kind::Webp => webp::samples(data, out, channels, cancel, workers),
            Kind::JpegXl => {
                let of = jxl_type(self.dtype).expect("`codec` asked");
                jxl::samples(data, out, channels, of, self.most.min(usize::MAX as u64) as usize, cancel, workers)
            }
            Kind::Jpeg2000 { differences } => {
                let raw = jp2::Raw { size: self.dtype.size, signed: self.dtype.num == Num::I, ycc: differences && channels >= 3 };
                match jp2::samples(data, out, channels, raw, self.most as u128, cancel, workers) {
                    Ok(None) => return Err("its JPEG 2000 data is damaged or cut short".into()),
                    done => done.map(|_| ()),
                }
            }
        };
        done.map_err(said)
    }

    fn name(&self) -> &'static str {
        match self.kind {
            Kind::Webp => "WebP",
            Kind::Jpeg2000 { .. } => "JPEG 2000",
            Kind::JpegXl => "JPEG XL",
        }
    }
}
