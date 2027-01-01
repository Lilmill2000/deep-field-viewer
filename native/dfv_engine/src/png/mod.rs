//! PNG (design §5.2): the files DFV wrote, read slab by slab on every core
//! (`plan_png_slabs`, imaging.py `_plan_png` / `_png_filler`), and any other
//! PNG, decoded by dfv_core (`plan_any_png`, imaging.py `_plan_any_png` /
//! `_load_any_png`).
//!
//! - **Slabs.** The reference is Python's `formats.read_png_slabs`
//!   (formats.py:2145-2203), ported here chunk header by chunk header
//!   ([`read_png_slabs`]), not dfv_core's scanner: a slab file without IEND
//!   is refused as Python refuses it, and a pHYs of any length is read as
//!   Python reads it. Each slab is then decoded by `api::png_read_slab`, as
//!   Python's `read_png_slab` does through the DLL.
//! - **Any PNG.** `api::png_probe` gives the size, depth and colour type;
//!   the facts Python took from libvips (ppi, ICC, the way up from eXIf) are
//!   read as libvips reads them (checked against the .venv's libvips,
//!   2026-12-12; see [`libvips_ppi`] and [`exif_facts`]). A PNG with acTL, or
//!   stored turned, is decoded here too, where Python hands it to libvips
//!   (`how = "PNG via dfv_core"` either way, design §7, §10.6).

pub(crate) mod apng;
pub(crate) mod frames;
pub(crate) mod rich;

pub use apng::crc32;

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use dfv_core::api::{self, PngDone};

use crate::budget::Budget;
use crate::error::Error;
use crate::mapped::Mapped;
use crate::messages;
use crate::room;
use crate::sink::{RowSink, Upright};
use crate::sniff::Kind;
use crate::store::{Beside, Fill, Header, Outcome, Plan, Store};
use crate::text::round4;
use crate::work::panic_error;
use crate::{sane_ppi, BAND, PAGE};

/// `how` for a DFV slab PNG.
pub const HOW_SLABS: &str = "parallel PNG";
/// `how` for any other PNG.
pub const HOW_ANY: &str = "PNG via dfv_core";

/// `how` for an APNG (Python's reader, imagecodecs, by name: the pixels are dfv_core's).
pub const HOW_APNG: &str = "APNG via imagecodecs";
/// An APNG imagecodecs refuses and Pillow reads (P5-8 review): Pillow
/// names it a PNG.
pub const HOW_APNG_PILLOW: &str = "PNG via Pillow";

/// The PNG signature.
const SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
/// `formats.PNG_SLAB_CHUNK`.
const PNG_SLAB_CHUNK: &[u8; 4] = b"dfSL";
/// `formats.PNG_ICC_MAX`: no real colour profile comes near this.
pub const PNG_ICC_MAX: usize = 16 << 20;
/// `imaging.PNG_DECODE_THREADS`.
pub const PNG_DECODE_THREADS: usize = 16;
/// libvips' resolution for a PNG without a usable pHYs chunk, in pixels per
/// mm (72 ppi as 2834 px/m; seen with the .venv's pyvips, 2026-12-12).
const VIPS_DEFAULT_XRES: f64 = 2.834;

// -- Sizes (Appendix A.1) ------------------------------------------------------------

/// `imaging.png_decode_work`: bytes dfv_core's PNG decoder holds on `threads` threads.
pub fn png_decode_work(threads: usize) -> u128 {
    if threads <= 1 {
        return 16 << 20;
    }
    let t = threads as u128;
    (40 * t + 32).min(180 + 10 * t) << 20
}

/// `imaging.png_decode_threads`: threads the decoder may use with `room`
/// bytes to work in (1 at least). `workers` stands for `worker_count()`
/// (the budget's workers, which are `worker_count()` unless a caller asks
/// for fewer).
pub fn png_decode_threads(room: f64, workers: usize) -> usize {
    let mut t = PNG_DECODE_THREADS.min(workers).max(1);
    while t > 1 && png_decode_work(t) as f64 > room {
        t -= 1;
    }
    t
}

// -- read_png_slabs (formats.py:2145-2203) -------------------------------------------

/// What `formats.read_png_slabs` returns for a slab file.
#[derive(Clone, Debug, PartialEq)]
pub struct SlabInfo {
    pub width: u32,
    pub height: u32,
    pub rows_per: u32,
    pub version: u8,
    pub icc: Option<Vec<u8>>,
    /// `x * 0.0254` from pHYs when its unit is 1 (not yet through `sane_ppi`).
    pub ppi: Option<f64>,
    /// (offset, length) of each slab's IDAT payload (the closing one left out).
    pub slabs: Vec<(u64, u64)>,
}

/// A Python file object over bytes: `read(n)` gives what there is, `seek`
/// relative may go past the end.
struct Cursor<'a> {
    data: &'a [u8],
    pos: u64,
}

impl<'a> Cursor<'a> {
    fn read(&mut self, n: u64) -> &'a [u8] {
        let len = self.data.len() as u64;
        let start = self.pos.min(len);
        let end = self.pos.saturating_add(n).min(len);
        self.pos = self.pos.saturating_add(end - start);
        &self.data[start as usize..end as usize]
    }
    fn skip(&mut self, n: u64) {
        self.pos = self.pos.saturating_add(n);
    }
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

/// Python's `struct.error` for an unpack of `n` bytes that got fewer.
fn unpack_error(n: usize) -> Error {
    Error::internal(format!("unpack requires a buffer of {n} bytes"))
}

/// Inflate a PNG's iCCP payload as `read_png_slabs` does: the zlib stream
/// starts two bytes after the first NUL (the compression method byte is not
/// looked at), must end, and may unpack to at most `PNG_ICC_MAX` bytes.
pub fn inflate_iccp(payload: &[u8]) -> Option<Vec<u8>> {
    let nul = payload.iter().position(|&b| b == 0)?;
    let stream = payload.get(nul + 2..).unwrap_or(&[]);
    inflated(stream)
}

/// A profile's zlib stream to bytes; None when it is damaged or unpacks to too much.
fn inflated(stream: &[u8]) -> Option<Vec<u8>> {
    match api::inflate_zlib(stream, PNG_ICC_MAX) {
        Err(e) if e.code == dfv_core::ERR_MEMORY => room::or_left_out(Err(Error::memory(messages::NO_MEMORY_TO_READ))),
        icc => icc.ok(),
    }
}

/// `formats.read_png_slabs` on the file's bytes: Ok(None) where Python
/// returns None. An Err is what Python would raise (a `struct.error` on a
/// header cut short), which the planner collects.
pub fn read_png_slabs(data: &[u8]) -> Result<Option<SlabInfo>, Error> {
    find_slabs(data, (8, 2))
}

/// The same for a file of the bit depth and colour type `kind`.
fn find_slabs(data: &[u8], kind: (u8, u8)) -> Result<Option<SlabInfo>, Error> {
    let mut fh = Cursor { data, pos: 0 };
    if fh.read(8) != SIG {
        return Ok(None);
    }
    let mut rows_per: Option<u32> = None;
    let (mut icc, mut ppi) = (None, None);
    let (mut width, mut height, mut version) = (0u32, 0u32, 0u8);
    let mut slabs: Vec<(u64, u64)> = Vec::new();
    loop {
        let head = fh.read(8);
        if head.len() < 8 {
            return Ok(None);
        }
        let size = be32(head) as u64;
        let tag = &head[4..8];
        match tag {
            b"IHDR" => {
                let d = fh.read(13);
                if d.len() < 13 {
                    return Err(unpack_error(17));
                }
                width = be32(d);
                height = be32(&d[4..]);
                if (d[8], d[9]) != kind || d[12] != 0 {
                    return Ok(None);
                }
                fh.skip(4);
            }
            t if t == PNG_SLAB_CHUNK => {
                let d = fh.read(5);
                if d.len() < 5 {
                    return Err(unpack_error(5));
                }
                version = d[0];
                let r = be32(&d[1..]);
                // (A version this app doesn't know: the file is opened like any other PNG.)
                if !matches!(version, 1 | 2) || r < 1 {
                    return Ok(None);
                }
                rows_per = Some(r);
                // size - 5 + 4: never before the chunk's start.
                fh.pos = (fh.pos + size + 4).saturating_sub(5);
            }
            b"iCCP" => {
                let d = fh.read(size.min(PNG_ICC_MAX as u64));
                icc = inflate_iccp(d);
                fh.skip(size.saturating_sub(PNG_ICC_MAX as u64) + 4);
            }
            b"pHYs" => {
                let d = fh.read(9);
                if d.len() < 9 {
                    return Err(unpack_error(9));
                }
                ppi = if d[8] == 1 { Some(be32(d) as f64 * 0.0254) } else { None };
                fh.pos = (fh.pos + size + 4).saturating_sub(9);
            }
            b"IDAT" => {
                if rows_per.is_none() {
                    return Ok(None); // an ordinary PNG: stop at once
                }
                slabs.push((fh.pos, size));
                fh.skip(size + 4);
            }
            b"eXIf" => {
                // Turned by another program since: read, and turned, as any PNG.
                if exif_facts(Some(fh.read(size))).0 != 1 {
                    return Ok(None);
                }
                fh.skip(4);
            }
            b"IEND" => break,
            _ => fh.skip(size + 4),
        }
    }
    let count = rows_per.map_or(0, |r| height.div_ceil(r) as usize);
    if width == 0 || slabs.len() != count + 1 || slabs[slabs.len() - 1].1 != 4 {
        return Ok(None);
    }
    slabs.pop();
    Ok(Some(SlabInfo { width, height, rows_per: rows_per.unwrap_or(0), version, icc, ppi, slabs }))
}

// -- plan_png_slabs (imaging.py:1117-1132, 1488-1501) --------------------------------

/// The slabs of a DFV PNG, each decoded by `api::png_read_slab` on a task of its own.
pub(crate) struct SlabPng {
    data: Arc<Mapped>,
    width: u32,
    rows_per: u32,
    slabs: Vec<(u64, u64)>,
}

impl Fill for SlabPng {
    fn fill(&self, rows: &mut [u8], stride: usize, y0: u32, y1: u32) -> Result<(), Error> {
        let index = (y0 / self.rows_per) as usize;
        let slab = *self.slabs.get(index).ok_or_else(|| Error::internal("a PNG slab that is not in the file"))?;
        match api::png_read_slab(&self.data, slab, index == 0, y1 - y0, self.width, rows, stride) {
            Ok(()) => {
                // A slab's bytes are read once: out of the working set with
                // them (they stay in the file cache), as BMP's rows are
                // (P4-14: carina_dfv.png's 128 MB file otherwise stayed in
                // the working set beside the picture).
                self.data.release(slab.0 as usize, slab.1 as usize);
                Ok(())
            }
            // Python retries through libvips, then says this (imaging.py:1717-1729).
            Err(e) if e.code == dfv_core::ERR_MEMORY => Err(Error::memory(messages::NO_MEMORY_TO_READ)),
            Err(_) => Err(Error::damaged(messages::png_slab_damaged(y0.into(), y1.into()))),
        }
    }

    /// Workers by the picture's bytes, not every worker.
    fn workers(&self, cap: usize) -> usize {
        let bytes = self.width as usize * 3 * self.rows_per as usize * self.slabs.len();
        crate::work::slab_workers(bytes, cap)
    }
}

/// `_plan_png`: a PNG this app wrote, read back slab by slab. None for any other file.
pub(crate) fn plan_png_slabs(path: &Path, kind: Kind, budget: Budget) -> Result<Option<(Header, Plan)>, Error> {
    if kind != Kind::Png {
        return Ok(None);
    }
    let mut header = Header::new(path, Kind::Png);
    let data = Arc::new(Mapped::open_later(&header.file, budget.ram, "PNG")?);
    let Some(info) = read_png_slabs(&data)? else { return Ok(None) };
    if info.rows_per % BAND != 0 || info.rows_per > 4096 {
        return Ok(None);
    }
    header.width = info.width;
    header.height = info.height;
    header.icc = info.icc;
    header.ppi = info.ppi.and_then(sane_ppi);
    header.bits = 8;
    header.grey = false;
    header.band_h = info.rows_per;
    header.streamable = true;
    header.how = HOW_SLABS.to_string();
    // Each worker inflates one slab (a filter byte and three colour bytes a pixel).
    let scratch = info.rows_per as u128 * (1 + info.width as u128 * 3);
    let fill = SlabPng { data, width: info.width, rows_per: info.rows_per, slabs: info.slabs };
    Ok(Some((header, Plan::Bands { fill: Box::new(fill), scratch })))
}

// -- plan_any_png (imaging.py:1173-1194, 1812-1849) ----------------------------------

/// What libvips' pngload reads before the pixels, as far as the header goes:
/// the first pHYs of length 9 and the first eXIf, both before the first IDAT
/// (libpng takes the first of each and skips a pHYs of any other length),
/// and every iCCP chunk before the first IDAT, for [`libpng_icc`]; and the first
/// acTL: the frames it tells (0 without one), and how often they play. An eXIf
/// may stand behind the picture data too, and some programs write it there:
/// with none before it, that one is taken ([`exif_behind`]), so that the
/// picture is the right way up from its first row (P6-N4, GATE1 1.4 number 66).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Before {
    pub phys: Option<(u32, u8)>,
    pub exif: Option<Vec<u8>>,
    pub iccp: Vec<Iccp>,
    pub frames: u32,
    pub plays: u32,
}

/// One iCCP chunk before the first IDAT.
#[derive(Clone, Debug, PartialEq)]
pub struct Iccp {
    /// Where its payload lies in the file (it may run past the end).
    pub payload: std::ops::Range<usize>,
    /// A PLTE that libpng takes (1-256 entries) came before it.
    pub after_plte: bool,
}

/// Walk the chunks before the first IDAT (or to where the file stops), and,
/// with no eXIf among them, look for one behind.
pub fn chunks_before_idat(data: &[u8]) -> Before {
    let mut out = Before::default();
    if data.len() < 8 || &data[..8] != SIG {
        return out;
    }
    let mut at = 8usize;
    let mut plte = false;
    while let Some(head) = data.get(at..at + 8) {
        let size = be32(head) as usize;
        let tag = &head[4..8];
        let body = at + 8;
        if tag == b"IDAT" {
            if out.exif.is_none() {
                out.exif = exif_behind(data, at).map(<[u8]>::to_vec);
            }
            break;
        }
        let payload = data.get(body..body.saturating_add(size));
        match (tag, payload) {
            (b"pHYs", Some(p)) if size == 9 && out.phys.is_none() => out.phys = Some((be32(p), p[8])),
            (b"acTL", Some(p)) if size >= 8 && out.frames == 0 => (out.frames, out.plays) = (be32(p), be32(&p[4..])),
            (b"eXIf", Some(p)) if out.exif.is_none() => out.exif = Some(p.to_vec()),
            // libvips' libpng (checked 2026-12-12) counts a PLTE of 1-256
            // whole entries, its checksum right or not; one of any other
            // length is skipped and leaves an iCCP after it in place.
            (b"PLTE", _) if (3..=768).contains(&size) && size % 3 == 0 => plte = true,
            (b"iCCP", _) => out.iccp.push(Iccp { payload: body..body.saturating_add(size), after_plte: plte }),
            _ => {}
        }
        let Some(next) = body.checked_add(size).and_then(|n| n.checked_add(4)) else { break };
        at = next;
    }
    out
}

/// The first eXIf behind the IDAT at `first`. Encoders cut the picture data
/// into pieces of one length, thousands of them in a large file, and each
/// header is on a page of its own of a file that is only mapped yet: the last
/// piece of the second one's length is looked for from the end of the file,
/// and the walk begins there. (Pieces of many lengths are walked one by one,
/// as far as [`MOST_PIECES`] go.)
fn exif_behind(data: &[u8], first: usize) -> Option<&[u8]> {
    let chunk = |at: usize| {
        let head = data.get(at..at.checked_add(8)?)?;
        Some((be32(head) as usize, &head[4..8]))
    };
    let after = |at: usize, size: usize| at.checked_add(size)?.checked_add(12);
    let mut at = after(first, chunk(first)?.0)?;
    if let (size, b"IDAT") = chunk(at)? {
        let step = after(0, size)?;
        let there = |n: usize| chunk(at + n * step) == Some((size, b"IDAT"));
        let last = data.len().saturating_sub(at) / step;
        let mut n = last;
        while n > last.saturating_sub(64) && !there(n) {
            n -= 1;
        }
        if there(n) {
            at += n * step;
        }
    }
    for _ in 0..MOST_PIECES {
        let (size, tag) = chunk(at)?;
        match tag {
            b"eXIf" => return data.get(at + 8..(at + 8).checked_add(size)?),
            b"IEND" => return None,
            _ => at = after(at, size)?,
        }
    }
    None
}

/// Chunks [`exif_behind`] looks at. (Of a file with more pieces of many
/// lengths than this the walk would take longer than its other facts.)
const MOST_PIECES: usize = 1 << 14;

/// The profile libvips gives as a PNG's ICC (`imaging._plan_any_png` takes
/// it from libvips' header), as the .venv's libvips 8.18 and its libpng
/// give it (checked 2026-12-12, `png_handle_iCCP`): the first iCCP before
/// the first IDAT that libpng takes. libpng skips one ("out of place") that
/// comes after a PLTE in a colour PNG (`colour`: colour type 2, 3 or 6;
/// a grey PNG's PLTE is ignored), one under 14 bytes ("too short"), one
/// whose keyword is not 1-79 bytes ("bad keyword"), one whose compression
/// method is not 0, and one whose profile does not inflate or that
/// [`crate::colour::libpng_iccp`] drops; then it goes on to the next. A
/// bad chunk checksum does not matter (libvips' libpng takes it all the same).
pub fn libpng_icc(data: &[u8], iccp: &[Iccp], colour: bool) -> Option<Vec<u8>> {
    iccp.iter().filter(|c| !(colour && c.after_plte)).find_map(|c| {
        let payload = data.get(c.payload.clone())?;
        if payload.len() < 14 {
            return None;
        }
        let keyword = payload.iter().take(80).position(|&b| b == 0)?;
        if keyword == 0 || payload.get(keyword + 1) != Some(&0) {
            return None;
        }
        let icc = inflated(payload.get(keyword + 2..)?)?;
        crate::colour::libpng_iccp(&icc, colour).map(room::profile)
    })
}

/// The ppi Python had from libvips for a PNG (imaging.py:1260-1263).
/// libvips' resolution, in px/mm, is the eXIf's when it has one (IFD0's
/// XResolution and YResolution, by ResolutionUnit: the JPEG rule,
/// `exif_xres`), else `x / 1000` for a pHYs in metres, `x` itself for a pHYs
/// in any other unit, and 72 ppi (2.834 px/mm) without one; then
/// `round(xres * 25.4, 4)`, kept when over 26 and sane. (Checked with the
/// .venv's pyvips/pngload on 2026-12-12: no pHYs gives 71.9836, unit 0 with
/// 5000 gives 127000.0, an eXIf at 300 dpi beats a pHYs at 2834 px/m
/// whatever their order, and an eXIf with XResolution alone counts for
/// nothing.)
pub fn libvips_ppi(phys: Option<(u32, u8)>, exif_xres: Option<f64>) -> Option<f64> {
    let xres = match (exif_xres, phys) {
        (Some(x), _) => x,
        (None, Some((x, 1))) => x as f64 / 1000.0,
        (None, Some((x, _))) => x as f64,
        (None, None) => VIPS_DEFAULT_XRES,
    };
    let ppi = round4(xres * 25.4);
    if ppi > 26.0 {
        sane_ppi(ppi)
    } else {
        None
    }
}

/// What libvips reads from a PNG's eXIf chunk: the way up (IFD0's
/// Orientation when 2-8, else 1) and the resolution in px/mm, if any (as
/// for a JPEG's Exif). The payload is a TIFF header: libpng drops one that
/// starts otherwise, so an `Exif\0\0` prefix gives neither.
pub fn exif_facts(exif: Option<&[u8]>) -> (u8, Option<f64>) {
    let Some(tiff) = exif else { return (1, None) };
    if !(tiff.starts_with(b"II") || tiff.starts_with(b"MM")) {
        return (1, None);
    }
    let tags = crate::jpeg::segments::exif_tags(tiff);
    let turn = match tags.orientation {
        Some(t @ 2..=8) => t as u8,
        _ => 1,
    };
    (turn, tags.xres_mm())
}

/// `str(PngError)` of a probe or decode that could not start: Damaged with
/// dfv_core's words.
fn cant_start(e: &api::CoreError) -> Error {
    match e.code {
        dfv_core::ERR_MEMORY => Error::memory(e.message.clone()),
        dfv_core::ERR_DATA | dfv_core::ERR_IO => Error::damaged(e.message.clone()).final_(),
        _ => Error::internal(e.message.clone()).final_(),
    }
}

/// Any PNG, decoded whole by dfv_core on its own threads.
pub(crate) struct AnyPng {
    data: Arc<Mapped>,
    /// The file, when `data` maps all of it: then it is decoded by name
    /// (`api::png_decode_file`, buffered reads) and the mapping only gave the
    /// header facts (PHASE4_DESIGN 6.5, decision 20). None: decoded from `data`.
    by_name: Option<PathBuf>,
    /// Threads for `api::png_decode` (`png_decode_threads`, set by `Store::with_plan`).
    pub(crate) threads: usize,
    /// An APNG imagecodecs or Pillow reads: they warn of nothing.
    quiet: bool,
    /// An APNG libvips refuses when it reads the pixels: the reason.
    refuse: Option<String>,
}

/// `_plan_any_png`: any PNG (with acTL, or stored turned, too: Python's
/// libvips reads those). And an APNG (`.apng`, P5-8): Python reads it with
/// imagecodecs' `apng_decode(index=0)`, the default (IDAT) picture, which
/// is what dfv_core decodes, on the page as `to_rgb8` puts it (16 bits as
/// their high byte, alpha over white); imagecodecs gives no profile, no
/// resolution and no turn. An APNG imagecodecs refuses goes on to Pillow
/// (`PNG via Pillow`: its profile and EXIF turn, no resolution, a colour
/// key or grey tRNS not applied, 16 bits but in grey given as 8), and when
/// Pillow refuses it too, to libvips, which reads it as a PNG: so here as
/// an acTL PNG is read (GATE1 difference 6), and one cut inside its picture
/// data is refused when its pixels are read, as libvips does
/// ([`apng::reader`]). Neither imagecodecs nor Pillow warns of anything.
/// None for any other kind.
pub(crate) fn plan_any_png(path: &Path, kind: Kind, budget: Budget) -> Result<Option<(Header, Plan)>, Error> {
    if !matches!(kind, Kind::Png | Kind::Apng) {
        return Ok(None);
    }
    let mut header = Header::new(path, kind);
    let mut data = Arc::new(Mapped::open_later(&header.file, budget.ram, if kind == Kind::Apng { "APNG" } else { "PNG" })?);
    let reader = if kind == Kind::Apng { apng::reader(&data) } else { apng::Reader::Libvips { cut: false } };
    let drop = match &reader {
        apng::Reader::Imagecodecs { drop } | apng::Reader::Pillow { drop, .. } => drop.clone(),
        apng::Reader::Libvips { .. } => None,
    };
    if let Some(drop) = drop {
        data = Arc::new(Mapped::from_vec(apng::without(&data, &drop)?));
    }
    let refuse = matches!(reader, apng::Reader::Libvips { cut: true })
        .then(|| messages::damaged_said("vipspng: libpng read error"));
    let probe = match api::png_probe(&data) {
        Ok(p) => p,
        // The pixels are not read: the header's facts are IHDR's.
        Err(_) if refuse.is_some() && data.len() >= 33 => api::PngProbe {
            width: be32(&data[16..20]),
            height: be32(&data[20..24]),
            bit_depth: data[24] as u32,
            color_type: data[25] as u32,
            ..Default::default()
        },
        Err(e) => return Err(cant_start(&e)),
    };
    let before = chunks_before_idat(&data);
    let (turn, exif_xres) = match reader {
        apng::Reader::Imagecodecs { .. } => (1, None),
        apng::Reader::Pillow { .. } => (exif_facts(before.exif.as_deref()).0, None),
        apng::Reader::Libvips { .. } => exif_facts(before.exif.as_deref()),
    };
    let (w, h) = crate::sink::upright_size(turn, probe.width, probe.height);
    header.width = w;
    header.height = h;
    header.turn = turn;
    header.bits = if probe.bit_depth == 16 { 16 } else { 8 };
    header.grey = matches!(probe.color_type, 0 | 4);
    header.more = if refuse.is_none() { rich::more(&data) } else { None };
    header.alpha = header.more.is_some_and(|m| m.alpha);
    header.moves = refuse.is_none() && before.frames > 1 && frames::moves(&data);
    header.apart = (before.frames > 0 && apng::still_apart(&data)).then_some(if header.moves { Beside::Still } else { Beside::Film });
    header.band_h = BAND;
    let quiet = kind == Kind::Apng && !matches!(reader, apng::Reader::Libvips { .. });
    match reader {
        apng::Reader::Imagecodecs { .. } => {
            header.how = HOW_APNG.to_string();
            header.streamable = false;
        }
        apng::Reader::Pillow { icc, grey16, .. } => {
            header.how = HOW_APNG_PILLOW.to_string();
            header.bits = if grey16 { 16 } else { 8 };
            header.icc = if grey16 { None } else { icc };
            header.streamable = false;
        }
        apng::Reader::Libvips { .. } => {
            header.ppi = libvips_ppi(before.phys, exif_xres);
            // dfv_core's probe notes the first iCCP with a name and method 0; libvips
            // reads the header through libpng, which is stricter about the chunk.
            header.icc = libpng_icc(&data, &before.iccp, !header.grey);
            header.how = HOW_ANY.to_string();
            header.streamable = true;
        }
    }

    // A picture stored turned is decoded into a frame of its own first (§4.4).
    let scratch = if turn != 1 { probe.width as u128 * probe.height as u128 * 3 } else { 0 };
    // A whole file, mapped (not read into memory because it could not be
    // mapped): decoded by name, where a fresh mapping's page faults would
    // land on the decoding thread (GATE1 item 3: 84-94 ms against 66-75 ms
    // for carina.png).
    let by_name = data.is_mapped().then(|| header.file.clone());
    Ok(Some((header, Plan::Png { png: Box::new(AnyPng { data, by_name, threads: 1, quiet, refuse }), scratch })))
}

/// The words in the first parentheses of dfv_core's warning
/// (`re.search(r"\(([^)]*)\)", text)`), or "a checksum does not match".
pub fn warned_said(text: &str) -> &str {
    if let Some(open) = text.find('(') {
        if let Some(close) = text[open + 1..].find(')') {
            return &text[open + 1..open + 1 + close];
        }
    }
    "a checksum does not match"
}

/// How one `png_decode` into `out` (`stored` rows `row` bytes apart) ended:
/// the warning, after the rules of `_load_any_png`.
fn decode_into(store: &Store, png: &AnyPng, out: &mut [u8], row: usize, sw: u32, sh: u32, marks: bool) -> Result<Option<String>, Error> {
    let status = store.status();
    let band_h = store.header().band_h;
    let bands = status.bands();
    let mut sent = 0usize;
    let mut on_band = |_y0: u32, y1: u32| -> bool {
        if marks {
            let last = if y1 >= sh { bands } else { (y1 / band_h) as usize };
            for b in sent..last {
                status.mark_band(b);
            }
            sent = sent.max(last);
        }
        false
    };
    // The budget's threads (Python's `png_decode_threads`, the store's
    // `workers`), used only as far as the pixels fill them (PHASE4_DESIGN 3.6).
    if let Some(reason) = &png.refuse {
        return Err(Error::damaged(reason.clone()));
    }
    let threads = crate::work::png_threads(sh as u64 * row as u64, png.threads);
    let done = catch_unwind(AssertUnwindSafe(|| match &png.by_name {
        Some(file) => api::png_decode_file(file, out, row, sw, sh, PAGE, threads as i32, band_h as i32, status.cancel_flag(), &mut on_band),
        None => api::png_decode(png.data.bytes(), out, row, sw, sh, PAGE, threads as i32, band_h as i32, status.cancel_flag(), &mut on_band),
    }))
    .map_err(panic_error)?;
    if done.is_ok() && api::png_was_opaque() {
        store.header().opaque.tell();
    }
    match done {
        Ok(PngDone::Clean) => Ok(None),
        Ok(PngDone::Warned(_)) if png.quiet => Ok(None),
        Ok(PngDone::Warned(text)) => Ok(Some(messages::damaged_read(warned_said(&text)))),
        Err((e, _)) if e.code == dfv_core::CANCELLED => Err(Error::cancelled()),
        Err((e, rows)) if rows > 0 && e.code != dfv_core::ERR_MEMORY && e.code != dfv_core::ERR_ARGS => {
            // Damaged or cut short part-way: the rows above the damage are
            // shown, whatever the decoder had begun below them cleared.
            let from = (rows as usize * row).min(out.len());
            out[from..].fill(0);
            Ok(Some(messages::DAMAGED_PART.to_string()))
        }
        Err((e, _)) => Err(cant_start(&e)),
    }
}

/// `_load_any_png`: decode into the sink's rows when it holds the picture
/// upright, else into a frame of its own (then `put`, or turned through
/// `Upright`). Runs on the loading thread, never a pool task (§4.5).
pub(crate) fn load(store: &Store, png: &AnyPng, sink: &dyn RowSink) -> Result<Outcome, Error> {
    let status = store.status();
    if status.cancelled() {
        return Err(Error::cancelled());
    }
    let h = store.header();
    let (sw, sh) = h.stored_size();
    let row = sw as usize * 3;
    let warning = if h.turn == 1 {
        match sink.direct(0, sh) {
            Some(rows) if rows.stride == row => decode_into(store, png, rows.data, row, sw, sh, true)?,
            Some(_) => return Err(Error::internal("rows to decode into are not packed")),
            None => {
                // (For a picture held reduced, a scratch file's mapping: P4-13.)
                let buf = store.whole_buffer(sw, sh)?;
                let rows = buf.direct(0, sh).ok_or_else(|| Error::internal("a new frame refused its rows"))?;
                let warning = decode_into(store, png, rows.data, row, sw, sh, false)?;
                drop(rows);
                store.put_whole(&buf, sink)?;
                warning
            }
        }
    } else {
        let frame = sink
            .as_frame()
            .ok_or_else(|| Error::internal("a picture stored turned can only be loaded into a Frame"))?;
        let upright = Upright::new(frame, h.turn, sw, sh)?;
        let stored = store.whole_buffer(sw, sh)?;
        let rows = stored.direct(0, sh).ok_or_else(|| Error::internal("a new frame refused its rows"))?;
        let warning = decode_into(store, png, rows.data, row, sw, sh, false)?;
        drop(rows);
        store.turn_whole(&stored, &upright)?;
        warning
    };
    if status.cancelled() {
        return Err(Error::cancelled());
    }
    for b in 0..status.bands() {
        status.mark_band(b);
    }
    Ok(Outcome { warning, how: h.how.clone(), rows: h.height })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ErrorKind;

    fn chunk(out: &mut Vec<u8>, tag: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(tag);
        out.extend_from_slice(data);
        out.extend_from_slice(&[0, 0, 0, 0]); // (the walk never looks at checksums)
    }

    fn ihdr(w: u32, h: u32, depth: u8, colour: u8) -> Vec<u8> {
        let mut d = w.to_be_bytes().to_vec();
        d.extend_from_slice(&h.to_be_bytes());
        d.extend_from_slice(&[depth, colour, 0, 0, 0]);
        d
    }

    fn dfsl(version: u8, rows: u32) -> Vec<u8> {
        let mut d = vec![version];
        d.extend_from_slice(&rows.to_be_bytes());
        d
    }

    /// A slab file's chunks: IHDR, dfSL, `n` slab IDATs, the 4-byte one, IEND.
    fn slab_file(w: u32, h: u32, rows: u32, n: usize, iend: bool) -> Vec<u8> {
        let mut f = SIG.to_vec();
        chunk(&mut f, b"IHDR", &ihdr(w, h, 8, 2));
        chunk(&mut f, b"dfSL", &dfsl(2, rows));
        for _ in 0..n {
            chunk(&mut f, b"IDAT", &[1, 2, 3]);
        }
        chunk(&mut f, b"IDAT", &[0, 0, 0, 1]);
        if iend {
            chunk(&mut f, b"IEND", &[]);
        }
        f
    }

    #[test]
    fn decode_threads_as_python() {
        assert_eq!(png_decode_work(0), 16 << 20);
        assert_eq!(png_decode_work(1), 16 << 20);
        assert_eq!(png_decode_work(4), 192 << 20); // min(192, 220)
        assert_eq!(png_decode_work(16), 340 << 20); // min(672, 340)
        assert_eq!(png_decode_threads(1e12, 28), 16);
        assert_eq!(png_decode_threads(1e12, 3), 3);
        assert_eq!(png_decode_threads(0.0, 28), 1);
        // 4 threads need 192 MiB, 5 need 232 MiB.
        assert_eq!(png_decode_threads((200u64 << 20) as f64, 28), 4);
        assert_eq!(png_decode_threads(1e12, 0), 1);
    }

    #[test]
    fn slabs_found_as_python_finds_them() {
        let f = slab_file(10, 300, 128, 3, true);
        let info = read_png_slabs(&f).unwrap().unwrap();
        assert_eq!((info.width, info.height, info.rows_per, info.version), (10, 300, 128, 2));
        assert_eq!(info.slabs.len(), 3);
        assert_eq!(info.slabs[0], (8 + 25 + 17 + 8, 3));
        assert_eq!((info.icc.clone(), info.ppi), (None, None));
        // No IEND: Python runs out of chunk headers (dfv_core's scanner would take it).
        assert_eq!(read_png_slabs(&slab_file(10, 300, 128, 3, false)).unwrap(), None);
        // Slab count off by one, either way.
        assert_eq!(read_png_slabs(&slab_file(10, 300, 128, 2, true)).unwrap(), None);
        assert_eq!(read_png_slabs(&slab_file(10, 300, 128, 4, true)).unwrap(), None);
        // An ordinary PNG stops at its first IDAT.
        let mut f = SIG.to_vec();
        chunk(&mut f, b"IHDR", &ihdr(10, 300, 8, 2));
        chunk(&mut f, b"IDAT", &[1]);
        assert_eq!(read_png_slabs(&f).unwrap(), None);
        // Not RGB8, or a version it doesn't know.
        let mut f = SIG.to_vec();
        chunk(&mut f, b"IHDR", &ihdr(10, 300, 16, 2));
        assert_eq!(read_png_slabs(&f).unwrap(), None);
        let mut f = SIG.to_vec();
        chunk(&mut f, b"IHDR", &ihdr(10, 300, 8, 2));
        chunk(&mut f, b"dfSL", &dfsl(3, 128));
        assert_eq!(read_png_slabs(&f).unwrap(), None);
        assert_eq!(read_png_slabs(b"not a png").unwrap(), None);
    }

    #[test]
    fn slab_facts_and_quirks() {
        // pHYs: x * 0.0254 when the unit is 1, None otherwise; read even when
        // its length is not 9 (Python reads 9 bytes whatever the length).
        let mut f = SIG.to_vec();
        chunk(&mut f, b"IHDR", &ihdr(4, 128, 8, 2));
        let mut p = 5906u32.to_be_bytes().to_vec();
        p.extend_from_slice(&5906u32.to_be_bytes());
        p.extend_from_slice(&[1, 0, 0]);
        chunk(&mut f, b"pHYs", &p);
        // An ICC profile: name, NUL, method, zlib stream.
        let mut icc = b"ICC Profile\0\0".to_vec();
        icc.extend_from_slice(&[0x78, 0x9c, 0x4b, 0x4c, 0x4a, 0x06, 0x00, 0x02, 0x4d, 0x01, 0x27]); // zlib("abc")
        chunk(&mut f, b"iCCP", &icc);
        chunk(&mut f, b"dfSL", &dfsl(1, 128));
        chunk(&mut f, b"IDAT", &[1]);
        chunk(&mut f, b"IDAT", &[0, 0, 0, 1]);
        chunk(&mut f, b"IEND", &[]);
        let info = read_png_slabs(&f).unwrap().unwrap();
        assert_eq!(info.ppi, Some(5906.0 * 0.0254));
        assert_eq!(info.icc.as_deref(), Some(&b"abc"[..]));
        // An ICC stream that is cut short gives no profile, and no error.
        assert_eq!(inflate_iccp(b"x\0\0\x78\x9c\x4b\x4c"), None);
        assert_eq!(inflate_iccp(b"no nul at all"), None);
        // A header cut short is Python's struct.error, collected by the planner.
        let mut f = SIG.to_vec();
        f.extend_from_slice(&13u32.to_be_bytes());
        f.extend_from_slice(b"IHDR\0\0\0\x04");
        let e = read_png_slabs(&f).err().unwrap();
        assert_eq!(e.kind, ErrorKind::Internal);
    }

    #[test]
    fn ppi_as_libvips_gives_it() {
        assert_eq!(libvips_ppi(None, None), Some(71.9836));
        assert_eq!(libvips_ppi(Some((11811, 1)), None), Some(299.9994));
        assert_eq!(libvips_ppi(Some((5000, 0)), None), Some(127000.0));
        assert_eq!(libvips_ppi(Some((5000, 2)), None), Some(127000.0));
        assert_eq!(libvips_ppi(Some((3000, 1)), None), Some(76.2));
        assert_eq!(libvips_ppi(Some((1000, 1)), None), None); // 25.4: "not recorded"
        assert_eq!(libvips_ppi(Some((1023, 1)), None), None);
        assert_eq!(libvips_ppi(Some((1024, 1)), None), Some(26.0096));
        assert_eq!(libvips_ppi(Some((0, 1)), None), None);
        // The eXIf's resolution beats the pHYs (carina.png: 300 dpi in its
        // eXIf, 11811 px/m in its pHYs; Python says 300.0).
        assert_eq!(libvips_ppi(Some((11811, 1)), Some(300.0 / 25.4)), Some(300.0));
        assert_eq!(libvips_ppi(None, Some(30.0)), Some(762.0));
        assert_eq!(libvips_ppi(Some((11811, 1)), Some(0.0)), None);
        assert_eq!(libvips_ppi(Some((4_000_000_000, 1)), None), None); // past PPI_MAX
    }

    #[test]
    fn chunks_before_the_pixels() {
        let mut f = SIG.to_vec();
        chunk(&mut f, b"IHDR", &ihdr(4, 3, 8, 2));
        let p = |x: u32, u: u8| [x.to_be_bytes(), x.to_be_bytes()].concat().into_iter().chain([u]).collect::<Vec<u8>>();
        chunk(&mut f, b"pHYs", &p(11811, 1)[..8]); // wrong length: skipped
        chunk(&mut f, b"pHYs", &p(11811, 1));
        chunk(&mut f, b"pHYs", &p(3000, 1)); // a second: libpng keeps the first
        chunk(&mut f, b"eXIf", b"MM\0*");
        chunk(&mut f, b"IDAT", &[1]);
        chunk(&mut f, b"eXIf", b"II*\0");
        let b = chunks_before_idat(&f);
        assert_eq!(b.phys, Some((11811, 1)));
        assert_eq!(b.exif.as_deref(), Some(&b"MM\0*"[..]));
        assert_eq!(chunks_before_idat(b"short"), Before::default());
    }

    /// An eXIf behind the picture data, however that is cut into pieces.
    #[test]
    fn an_exif_behind_the_pixels() {
        let turned = [&b"MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0"[..], &[0; 9000]].concat();
        let pieces: [&dyn Fn(usize) -> usize; 5] = [&|_| 8192, &|n| if n == 0 { 2 } else { 700 }, &|n| 10 + n * 7 % 90, &|_| 1, &|n| 5000 - n];
        for (k, size) in pieces.iter().enumerate() {
            for count in [1, 2, 3, 300] {
                let mut f = SIG.to_vec();
                chunk(&mut f, b"IHDR", &ihdr(8, 8, 8, 2));
                for n in 0..count {
                    chunk(&mut f, b"IDAT", &vec![b'I'; size(n)]);
                }
                chunk(&mut f, b"IDAT", &[7; 5]);
                let (idats, name) = (f.clone(), format!("pieces {k}, {count} of them"));
                let of = |f: &[u8]| chunks_before_idat(f).exif;
                assert_eq!(of(&f), None, "{name}");
                chunk(&mut f, b"IEND", b"");
                assert_eq!(of(&f), None, "{name}");
                f = idats;
                chunk(&mut f, b"tEXt", &[b'x'; 3000]);
                chunk(&mut f, b"eXIf", &turned);
                let cut = f.len() - 5;
                chunk(&mut f, b"eXIf", b"II*\0");
                chunk(&mut f, b"IEND", b"");
                assert!(of(&f).as_ref() == Some(&turned), "{name}");
                assert_eq!(exif_facts(of(&f).as_deref()).0, 6);
                assert_eq!(of(&f[..cut]), None, "{name}: cut short");
                // What comes behind the end is no part of it.
                let end = f.len() - 12 - 16;
                let ended = [&f[..end - turned.len() - 12], b"\0\0\0\0IEND\0\0\0\0", &f[end - turned.len() - 12..]].concat();
                assert_eq!(of(&ended), None, "{name}: behind IEND");
            }
        }
    }

    #[test]
    fn iccp_as_libpng_takes_it() {
        // A profile libpng_iccp keeps: 132-byte header, no tags, RGB, XYZ.
        let mut icc = vec![0u8; 132];
        icc[..4].copy_from_slice(&132u32.to_be_bytes());
        icc[8] = 2;
        icc[12..16].copy_from_slice(b"mntr");
        icc[16..20].copy_from_slice(b"RGB ");
        icc[20..24].copy_from_slice(b"XYZ ");
        icc[36..40].copy_from_slice(b"acsp");
        let mut other = icc.clone();
        other[48..52].copy_from_slice(b"ZZZZ");
        // A zlib stream of one stored block (every profile here is short).
        let z = |p: &[u8]| {
            let n = p.len() as u16;
            let mut out = vec![0x78, 0x01, 1];
            out.extend_from_slice(&n.to_le_bytes());
            out.extend_from_slice(&(!n).to_le_bytes());
            out.extend_from_slice(p);
            out.extend_from_slice(&adler(p).to_be_bytes());
            out
        };
        let iccp = |name: &[u8], method: u8, p: &[u8]| [name, &[0, method][..], &z(p)[..]].concat();
        let file = |chunks: &[(&[u8; 4], Vec<u8>)]| {
            let mut f = SIG.to_vec();
            chunk(&mut f, b"IHDR", &ihdr(4, 3, 8, 2));
            for (tag, body) in chunks {
                chunk(&mut f, tag, body);
            }
            chunk(&mut f, b"IDAT", &[1]);
            f
        };
        let icc_of = |f: &[u8], colour: bool| libpng_icc(f, &chunks_before_idat(f).iccp, colour);
        let ok = file(&[(b"iCCP", iccp(b"ICC", 0, &icc))]);
        assert_eq!(icc_of(&ok, true).as_deref(), Some(&icc[..]));
        assert_eq!(icc_of(&file(&[(b"iCCP", iccp(&[b'k'; 79], 0, &icc))]), true).as_deref(), Some(&icc[..]));
        // "bad keyword", "bad compression method": skipped.
        for bad in [iccp(b"", 0, &icc), iccp(&[b'k'; 80], 0, &icc), iccp(&[b'k'; 81], 0, &icc), iccp(b"p", 1, &icc)] {
            assert_eq!(icc_of(&file(&[(b"iCCP", bad.clone())]), true), None);
            // ... and the next one taken.
            assert_eq!(icc_of(&file(&[(b"iCCP", bad), (b"iCCP", iccp(b"q", 0, &other))]), true).as_deref(), Some(&other[..]));
        }
        // A profile libpng drops, then a good one: the good one.
        let junk = file(&[(b"iCCP", iccp(b"p", 0, &[0; 200])), (b"iCCP", iccp(b"q", 0, &other))]);
        assert_eq!(icc_of(&junk, true).as_deref(), Some(&other[..]));
        // Two it takes: the first.
        let two = file(&[(b"iCCP", iccp(b"p", 0, &icc)), (b"iCCP", iccp(b"q", 0, &other))]);
        assert_eq!(icc_of(&two, true).as_deref(), Some(&icc[..]));
        // "out of place" after a PLTE of 1-256 entries in a colour PNG; a
        // PLTE of another length does not count, nor does one in a grey PNG.
        let after = |plte: Vec<u8>| file(&[(b"PLTE", plte), (b"iCCP", iccp(b"p", 0, &icc))]);
        assert_eq!(icc_of(&after(vec![0; 48]), true), None);
        assert_eq!(icc_of(&after(vec![0; 768]), true), None);
        assert_eq!(icc_of(&after(vec![0; 31]), true).as_deref(), Some(&icc[..]));
        assert_eq!(icc_of(&after(vec![0; 771]), true).as_deref(), Some(&icc[..]));
        let mut grey = icc.clone();
        grey[16..20].copy_from_slice(b"GRAY");
        let grey_after = file(&[(b"PLTE", vec![0; 48]), (b"iCCP", iccp(b"p", 0, &grey))]);
        assert_eq!(icc_of(&grey_after, false).as_deref(), Some(&grey[..]));
        // Before the PLTE is fine; after the first IDAT is not read.
        let before = file(&[(b"iCCP", iccp(b"p", 0, &icc)), (b"PLTE", vec![0; 48])]);
        assert_eq!(icc_of(&before, true).as_deref(), Some(&icc[..]));
        let mut late = file(&[]);
        chunk(&mut late, b"iCCP", &iccp(b"p", 0, &icc));
        assert_eq!(icc_of(&late, true), None);
        // Short or cut-off chunks: nothing, and no panic.
        for body in [vec![], b"p".to_vec(), b"p\0".to_vec(), b"p\0\0".to_vec(), [&[b'k'; 13][..], b"\0"].concat()] {
            assert_eq!(icc_of(&file(&[(b"iCCP", body)]), true), None);
        }
        let mut cut = ok.clone();
        cut.truncate(ok.len() - 40);
        assert_eq!(icc_of(&cut, true), None);
        let mut huge = SIG.to_vec();
        chunk(&mut huge, b"IHDR", &ihdr(4, 3, 8, 2));
        huge.extend_from_slice(&u32::MAX.to_be_bytes());
        huge.extend_from_slice(b"iCCPp\0\0");
        assert_eq!(icc_of(&huge, true), None);
    }

    fn adler(data: &[u8]) -> u32 {
        let (mut a, mut b) = (1u32, 0u32);
        for &x in data {
            a = (a + x as u32) % 65521;
            b = (b + a) % 65521;
        }
        (b << 16) | a
    }

    #[test]
    fn facts_from_exif() {
        // II, IFD0 at 8: Orientation (SHORT), then X/YResolution (RATIONAL,
        // 300/1 each, stored after the directory) and ResolutionUnit 2.
        let tiff = |o: u16, res: bool| {
            let n: u16 = if res { 4 } else { 1 };
            let data_at = 8 + 2 + 12 * n as u32 + 4;
            let mut t = b"II*\0\x08\0\0\0".to_vec();
            t.extend_from_slice(&n.to_le_bytes());
            let mut entry = |tag: u16, kind: u16, value: [u8; 4]| {
                t.extend_from_slice(&tag.to_le_bytes());
                t.extend_from_slice(&kind.to_le_bytes());
                t.extend_from_slice(&1u32.to_le_bytes());
                t.extend_from_slice(&value);
            };
            entry(0x0112, 3, [o as u8, 0, 0, 0]);
            if res {
                entry(0x011A, 5, data_at.to_le_bytes());
                entry(0x011B, 5, data_at.to_le_bytes());
                entry(0x0128, 3, [2, 0, 0, 0]);
            }
            t.extend_from_slice(&[0, 0, 0, 0]);
            t.extend_from_slice(&300u32.to_le_bytes());
            t.extend_from_slice(&1u32.to_le_bytes());
            t
        };
        assert_eq!(exif_facts(Some(&tiff(6, false))), (6, None));
        assert_eq!(exif_facts(Some(&tiff(9, false))), (1, None));
        assert_eq!(exif_facts(Some(&tiff(1, true))), (1, Some(300.0 / 25.4)));
        let mut prefixed = b"Exif\0\0".to_vec();
        prefixed.extend_from_slice(&tiff(6, true));
        assert_eq!(exif_facts(Some(&prefixed)), (1, None), "libpng drops an eXIf that is not a bare TIFF header");
        assert_eq!(exif_facts(None), (1, None));
    }

    #[test]
    fn said_from_the_warning() {
        assert_eq!(warned_said(messages::PNG_WARNED), messages::PNG_WARNED_SAID);
        assert_eq!(warned_said("no parentheses"), "a checksum does not match");
        assert_eq!(warned_said("open ( only"), "a checksum does not match");
        assert_eq!(warned_said("a (b (c) d)"), "b (c");
    }

    /// Pages of `bytes` (wholly inside it) in this process's working set.
    #[cfg(windows)]
    fn resident_pages(bytes: &[u8]) -> usize {
        use windows::Win32::System::ProcessStatus::{K32QueryWorkingSetEx, PSAPI_WORKING_SET_EX_INFORMATION};
        use windows::Win32::System::Threading::GetCurrentProcess;
        let base = bytes.as_ptr() as usize;
        let (a, b) = (base.div_ceil(4096) * 4096, (base + bytes.len()) / 4096 * 4096);
        let mut info: Vec<PSAPI_WORKING_SET_EX_INFORMATION> = (a..b)
            .step_by(4096)
            .map(|p| PSAPI_WORKING_SET_EX_INFORMATION { VirtualAddress: p as *mut _, ..Default::default() })
            .collect();
        let cb = (info.len() * std::mem::size_of::<PSAPI_WORKING_SET_EX_INFORMATION>()) as u32;
        // SAFETY: `info` is a live array of `cb` bytes whose addresses the call fills in about.
        let ok = unsafe { K32QueryWorkingSetEx(GetCurrentProcess(), info.as_mut_ptr().cast(), cb) };
        assert!(ok.as_bool(), "QueryWorkingSetEx failed");
        // SAFETY: Flags is the whole of the union; bit 0 is Valid (in the working set).
        info.iter().filter(|i| unsafe { i.VirtualAttributes.Flags } & 1 != 0).count()
    }

    /// P4-14: a DFV slab PNG's slabs leave the working set once decoded (the
    /// file's pages stay in the file cache), and the pixels are unchanged.
    #[cfg(windows)]
    #[test]
    fn a_slab_leaves_the_working_set_once_read() {
        use std::sync::atomic::AtomicI32;
        let (w, h) = (1024u32, 640u32);
        let stride = w as usize * 3;
        let px: Vec<u8> = (0..stride * h as usize).map(|i| (i * 7 % 251) as u8).collect();
        let mut file = Vec::new();
        // Stored (codec 3), no filter, 128 rows a slab: each slab spans about 96 pages.
        api::png_write(&mut file, &px, stride, w, h, None, 0.0, 0, 3, 0, 128, 2, &AtomicI32::new(0)).unwrap();
        let path = std::env::temp_dir().join(format!("dfv_slab_ws_{}.png", std::process::id()));
        std::fs::write(&path, &file).unwrap();
        let data = Arc::new(Mapped::open(&path, 1 << 30, "PNG").unwrap());
        assert!(data.is_mapped());
        let info = read_png_slabs(data.bytes()).unwrap().expect("a slab file");
        assert_eq!((info.rows_per, info.slabs.len()), (128, 5));
        let fill = SlabPng { data: data.clone(), width: w, rows_per: info.rows_per, slabs: info.slabs.clone() };
        let mut rows = vec![0u8; stride * 128];
        for (i, &(at, len)) in info.slabs.iter().enumerate() {
            let slab = &data.bytes()[at as usize..(at + len) as usize];
            let y0 = i as u32 * 128;
            fill.fill(&mut rows, stride, y0, y0 + 128).unwrap();
            assert!(rows == px[y0 as usize * stride..(y0 as usize + 128) * stride], "slab {i}: pixels");
            assert_eq!(resident_pages(slab), 0, "slab {i}: still in the working set after its decode");
        }
        drop(fill);
        drop(data);
        let _ = std::fs::remove_file(&path);
    }
}
