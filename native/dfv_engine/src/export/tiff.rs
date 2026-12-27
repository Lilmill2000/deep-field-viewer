//! TIFF (PHASE2_DESIGN §5.3): the file `formats.save_array` has tifffile
//! write (`tifffile.imwrite(path, arr, photometric="rgb", compression="lzw",
//! predictor=True, rowsperstrip=tiff_strip_rows(w), iccprofile=icc,
//! resolution=(ppi, ppi), resolutionunit="INCH", metadata=None,
//! bigtiff=h*w*3 > TIFF_CLASSIC_MAX)`, laid out as tifffile 2026.11.26 lays
//! it out, but without the Software tag (D1), and with the strips encoded
//! in parallel.
//!
//! Layout (checked byte for byte against tifffile with `software=False`,
//! the `tiff/` fixture of make_export.py):
//! - classic `II*\0` + the IFD's offset (8); BigTIFF `II+\0`, 8, 0, and the
//!   IFD's offset (16) as 8 bytes;
//! - the IFD: its entry count (2 or 8 bytes), the entries (12 or 20 bytes)
//!   in tag order, the next IFD's offset (0); a value that does not fit in
//!   the entry (4 or 8 bytes) follows, in tag order, each from an even
//!   place (a zero byte pads an odd one); an odd IFD block gets a zero byte;
//! - the image data from the next multiple of 16, the strips in order;
//! - StripOffsets in the offsets' type (LONG, LONG8); StripByteCounts in it
//!   too for a single strip, else SHORT, LONG or the offsets' type, from ten
//!   times the raw strip size (tifffile's `_bytecount_format`);
//! - the offsets and counts are filled in once every strip is written.
//!
//! A picture of the rich road (PHASE6_DESIGN 6.3) differs in what a pixel is
//! (`Shape`): with a fourth sample, whose ExtraSamples (338) says that the
//! colours are not multiplied by it; of 16 bits, differenced as such; or of
//! 32-bit floats (SampleFormat 339 is 3) with the floating-point predictor (3).
//! As above in all else, a strip having about as many bytes.
//!
//! With EXIF, XMP or IPTC (`meta::wrap::tiff`), whose entries join the IFD's, the
//! directories and values these lead to stand right behind the header, where a
//! maker's note keeps the place it had, and the IFD behind them.
//!
//! Each strip is `lzw_encode(delta_encode(rows, axis=-2))` (lzw.rs). The
//! strips are made on dfv_core's pool, at most `2*threads` at a time, each
//! reading its rows in place (a crop needs no copy), and written in order.
//!
//! The writer writes the `.part` file only. On any failure or cancel the
//! file is closed and then removed.

use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::AtomicI32;
use std::sync::Mutex;

use dfv_core::api::CoreError;

use crate::error::Error;
use crate::export::formats::tiff_strip_rows;
use crate::export::follow::Source;
use crate::export::geometry::View;
use crate::export::jpeg::{in_order_when, io_error, is_cancelled, not_followed, Stop};
use crate::export::lzw;
use crate::export::progress::{Meter, Told};
use crate::export::target;
use crate::export::Refusal;
use crate::meta::{wrap, Meta};
use crate::room::Buffered;

/// The Save error when a classic file would need an offset past 4 GB
/// (cannot happen while `TIFF_CLASSIC_MAX` holds).
pub const PASSED_4GB: &str = "TIFF: the file passed 4 GB without BigTIFF";

/// tifffile's data alignment (`TiffWriter.write(align=None)`).
pub const ALIGN: u64 = 16;

const SHORT: u16 = 3;
const LONG: u16 = 4;
const RATIONAL: u16 = 5;
const UNDEFINED: u16 = 7;
const LONG8: u16 = 16;

/// `tifffile.rational(f)`: `Fraction(f).limit_denominator(min(2**32-1,
/// int((2**32-1)/abs(f))))`, CPython's continued fractions on exact integers.
/// None where Python's answer can't be had here (a value it would refuse,
/// or one too small for 128-bit sums: below 2**-60).
pub fn rational(f: f64) -> Option<(u32, u32)> {
    if f == 0.0 {
        return Some((0, 1));
    }
    if !f.is_finite() || f < 0.0 {
        return None;
    }
    // Fraction(f): mantissa / 2**k in lowest terms.
    let bits = f.to_bits();
    let exp = ((bits >> 52) & 0x7FF) as i64;
    let frac = bits & ((1u64 << 52) - 1);
    let (mut m, mut e) = if exp == 0 { (frac, -1074) } else { (frac | (1u64 << 52), exp - 1075) };
    let tz = m.trailing_zeros() as i64;
    m >>= tz;
    e += tz;
    let (n, d): (u128, u128) = if e >= 0 {
        if e > 60 {
            return None;
        }
        ((m as u128) << e, 1)
    } else {
        if -e > 60 {
            return None;
        }
        (m as u128, 1u128 << (-e))
    };
    const TOP: u128 = 0xFFFF_FFFF;
    // int((2**32-1) / f), exact: Fraction division.
    let max_den = (TOP * d / n).min(TOP);
    if max_den < 1 {
        return None; // (Python: "max_denominator should be at least 1")
    }
    let (p, q) = if d <= max_den {
        (n, d)
    } else {
        let (mut p0, mut q0, mut p1, mut q1) = (0u128, 1u128, 1u128, 0u128);
        let (mut nn, mut dd) = (n, d);
        loop {
            let a = nn / dd;
            let q2 = q0 + a * q1;
            if q2 > max_den {
                break;
            }
            (p0, q0, p1, q1) = (p1, q1, p0 + a * p1, q2);
            (nn, dd) = (dd, nn - a * dd);
        }
        let k = (max_den - q0) / q1;
        if 2 * dd * (q0 + k * q1) <= d {
            (p1, q1)
        } else {
            (p0 + k * p1, q0 + k * q1)
        }
    };
    if p > TOP || q > TOP {
        return None;
    }
    Some((p as u32, q as u32))
}

/// Where the parts of a file go.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    pub bigtiff: bool,
    pub rows_per_strip: u32,
    pub strips: usize,
    /// The type of StripByteCounts (SHORT, LONG or LONG8).
    pub count_type: u16,
    /// Where the IFD block is, and how long.
    pub ifd_at: u64,
    pub ifd_len: u64,
    /// Where the first strip goes.
    pub data_at: u64,
}

/// One IFD entry: its tag, type, count, and value bytes.
struct Entry {
    tag: u16,
    kind: u16,
    count: u64,
    value: Vec<u8>,
}

fn size_of(kind: u16) -> u64 {
    match kind {
        SHORT => 2,
        LONG => 4,
        RATIONAL => 8,
        LONG8 => 8,
        _ => 1,
    }
}

/// The values of each type, little-endian.
fn pack(kind: u16, values: &[u64]) -> Vec<u8> {
    let mut v = Vec::with_capacity(values.len() * size_of(kind) as usize);
    for &x in values {
        match kind {
            SHORT => v.extend_from_slice(&(x as u16).to_le_bytes()),
            LONG => v.extend_from_slice(&(x as u32).to_le_bytes()),
            _ => v.extend_from_slice(&x.to_le_bytes()),
        }
    }
    v
}

/// What a pixel is: so many samples, of 8 or 16 bits or 32-bit floats.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shape {
    pub channels: usize,
    pub bits: u16,
}

impl Shape {
    pub const RGB8: Shape = Shape { channels: 3, bits: 8 };

    /// Bytes a pixel.
    pub fn size(self) -> usize {
        self.channels * self.bits as usize / 8
    }

    /// A row as the predictor makes it.
    fn predict(self, row: &[u8], out: &mut [u8]) {
        match (self.bits, self.channels) {
            (8, 3) => lzw::predict_row(row, out),
            (8, n) => lzw::predict_bytes(row, n, out),
            (16, n) => lzw::predict_row16(row, n, out),
            (_, n) => lzw::predict_floats(row, n, out),
        }
    }
}

/// The file's header and IFD, with these strip offsets and counts.
struct Plan {
    layout: Layout,
    entries: Vec<Entry>,
    /// What stands between the header and the IFD, each from an even place.
    details: Vec<Vec<u8>>,
}

/// A page of a file of many (`pages`).
#[derive(Clone, Copy, Debug)]
pub(super) struct Follows {
    /// Its number, from 0.
    pub number: u32,
    /// Where the page before it ends, and where that one says where this one is.
    pub at: u64,
    pub chain: u64,
}

impl Plan {
    #[allow(clippy::too_many_arguments)]
    fn new(width: u32, height: u32, rows_per_strip: u32, icc: Option<&[u8]>, ppi: f64, meta: &Meta, bigtiff: bool, shape: Shape, page: Option<Follows>) -> Result<Plan, Error> {
        let rows = rows_per_strip.clamp(1, height.max(1));
        let strips = height.div_ceil(rows) as usize;
        let offset_type = if bigtiff { LONG8 } else { LONG };
        let count_type = if strips == 1 {
            offset_type
        } else {
            // (tifffile: the raw size of the first strip, times 10 when compressed.)
            let raw = rows as u64 * width as u64 * shape.size() as u64 * 10;
            if raw < 1 << 16 {
                SHORT
            } else if raw < 1 << 32 {
                LONG
            } else {
                offset_type
            }
        };
        let (num, den) =
            rational(ppi).ok_or_else(|| Error::value(format!("TIFF: can't write a resolution of {ppi} ppi")))?;
        let res = (num as u64) | (den as u64) << 32;
        let zeros = vec![0u64; strips];
        let (n, float) = (shape.channels as u64, shape.bits == 32);
        let mut entries = vec![
            Entry { tag: 256, kind: LONG, count: 1, value: pack(LONG, &[width as u64]) },
            Entry { tag: 257, kind: LONG, count: 1, value: pack(LONG, &[height as u64]) },
            Entry { tag: 258, kind: SHORT, count: n, value: pack(SHORT, &[shape.bits as u64; 4][..shape.channels]) },
            Entry { tag: 259, kind: SHORT, count: 1, value: pack(SHORT, &[5]) },
            Entry { tag: 262, kind: SHORT, count: 1, value: pack(SHORT, &[2]) },
            Entry { tag: 273, kind: offset_type, count: strips as u64, value: pack(offset_type, &zeros) },
            Entry { tag: 277, kind: SHORT, count: 1, value: pack(SHORT, &[n]) },
            Entry { tag: 278, kind: LONG, count: 1, value: pack(LONG, &[rows as u64]) },
            Entry { tag: 279, kind: count_type, count: strips as u64, value: pack(count_type, &zeros) },
            Entry { tag: 282, kind: RATIONAL, count: 1, value: pack(RATIONAL, &[res]) },
            Entry { tag: 283, kind: RATIONAL, count: 1, value: pack(RATIONAL, &[res]) },
            Entry { tag: 284, kind: SHORT, count: 1, value: pack(SHORT, &[1]) },
            Entry { tag: 296, kind: SHORT, count: 1, value: pack(SHORT, &[2]) },
            Entry { tag: 317, kind: SHORT, count: 1, value: pack(SHORT, &[if float { 3 } else { 2 }]) },
        ];
        if n > 3 {
            entries.push(Entry { tag: 338, kind: SHORT, count: 1, value: pack(SHORT, &[2]) });
        }
        if float {
            entries.push(Entry { tag: 339, kind: SHORT, count: n, value: pack(SHORT, &[3; 4][..shape.channels]) });
        }
        if let Some(icc) = icc.filter(|i| !i.is_empty()) {
            entries.push(Entry { tag: 34675, kind: UNDEFINED, count: icc.len() as u64, value: crate::room::copied(icc).map_err(|_| Error::memory(crate::messages::NO_MEMORY_SAVE))? });
        }
        if let Some(page) = page {
            // (That it is a page, which not every reader would take a small second one for; and its
            // number, of 0: how many there are isn't known.)
            entries.insert(0, Entry { tag: 254, kind: LONG, count: 1, value: pack(LONG, &[2]) });
            let place = entries.partition_point(|e| e.tag < 297);
            entries.insert(place, Entry { tag: 297, kind: SHORT, count: 2, value: pack(SHORT, &[page.number.min(0xFFFF) as u64, 0]) });
        }
        let first: u64 = if bigtiff { 16 } else { 8 };
        let start = page.map_or(first, |p| p.at.max(first).next_multiple_of(2));
        let (details, ifd_at) = add_details(&mut entries, meta, start, bigtiff);
        let mut plan = Plan {
            layout: Layout { bigtiff, rows_per_strip: rows, strips, count_type, ifd_at, ifd_len: 0, data_at: 0 },
            entries,
            details,
        };
        let ifd_len = plan.ifd(&[], &[])?.len() as u64;
        plan.layout.ifd_len = ifd_len;
        plan.layout.data_at = (ifd_at + ifd_len).div_ceil(ALIGN) * ALIGN;
        Ok(plan)
    }

    /// Where the next page's IFD is told in the file.
    fn chain(&self) -> u64 {
        let (count, each) = if self.layout.bigtiff { (8, 20) } else { (2, 12) };
        self.layout.ifd_at + count + each * self.entries.len() as u64
    }

    /// The file's first bytes, up to the IFD.
    fn header(&self) -> Vec<u8> {
        if self.layout.bigtiff {
            let mut h = b"II+\0\x08\0\0\0".to_vec();
            h.extend_from_slice(&self.layout.ifd_at.to_le_bytes());
            h
        } else {
            let mut h = b"II*\0".to_vec();
            h.extend_from_slice(&(self.layout.ifd_at as u32).to_le_bytes());
            h
        }
    }

    /// The IFD block, with the strips' offsets and counts (or zeros).
    fn ifd(&self, offsets: &[u64], counts: &[u64]) -> Result<Vec<u8>, Error> {
        let big = self.layout.bigtiff;
        let (entry_len, inline) = if big { (20usize, 8usize) } else { (12, 4) };
        let n = self.entries.len();
        let mut ifd = Vec::new();
        // (A profile may have megabytes. And `front`'s zeros behind it.)
        let all = 8 + n * entry_len + inline + self.entries.iter().map(|e| e.value.len() + 1).sum::<usize>() + ALIGN as usize;
        crate::room::more(&mut ifd, all).map_err(|_| Error::memory(crate::messages::NO_MEMORY_SAVE))?;
        if big {
            ifd.extend_from_slice(&(n as u64).to_le_bytes());
        } else {
            ifd.extend_from_slice(&(n as u16).to_le_bytes());
        }
        let entries_at = ifd.len();
        ifd.resize(entries_at + n * entry_len + inline, 0); // (the next IFD's offset: 0)
        for (i, e) in self.entries.iter().enumerate() {
            let packed;
            let value = match e.tag {
                273 if !offsets.is_empty() => {
                    packed = pack(e.kind, offsets);
                    &packed
                }
                279 if !counts.is_empty() => {
                    let max = match e.kind {
                        SHORT => u16::MAX as u64,
                        LONG => u32::MAX as u64,
                        _ => u64::MAX,
                    };
                    if counts.iter().any(|&c| c > max) {
                        return Err(Error::internal("TIFF: a strip is too big for its byte count's type"));
                    }
                    packed = pack(e.kind, counts);
                    &packed
                }
                _ => &e.value,
            };
            let at = entries_at + i * entry_len;
            ifd[at..at + 2].copy_from_slice(&e.tag.to_le_bytes());
            ifd[at + 2..at + 4].copy_from_slice(&e.kind.to_le_bytes());
            let field = if big {
                ifd[at + 4..at + 12].copy_from_slice(&e.count.to_le_bytes());
                at + 12
            } else {
                ifd[at + 4..at + 8].copy_from_slice(&(e.count as u32).to_le_bytes());
                at + 8
            };
            if value.len() <= inline {
                ifd[field..field + value.len()].copy_from_slice(value);
            } else {
                if ifd.len() % 2 == 1 {
                    ifd.push(0);
                }
                let pos = self.layout.ifd_at + ifd.len() as u64;
                if big {
                    ifd[field..field + 8].copy_from_slice(&pos.to_le_bytes());
                } else {
                    ifd[field..field + 4].copy_from_slice(&(pos as u32).to_le_bytes());
                }
                ifd.extend_from_slice(value);
            }
        }
        if ifd.len() % 2 == 1 {
            ifd.push(0);
        }
        Ok(ifd)
    }
}

/// Put `meta`'s entries among those of the IFD. What they lead to, for byte `at`
/// of the file, is the answer, and where that ends. A long value goes there too,
/// and its place into its entry, so that the IFD, which is written twice, stays short.
fn add_details(entries: &mut Vec<Entry>, meta: &Meta, at: u64, bigtiff: bool) -> (Vec<Vec<u8>>, u64) {
    let inline = if bigtiff { 8 } else { 4 };
    let (tags, directories) = wrap::tiff(meta, at, bigtiff);
    let mut end = at + directories.len().next_multiple_of(2) as u64;
    let mut details = vec![directories];
    for t in tags {
        let mut value = t.value;
        if value.len() > inline {
            let place = end.to_le_bytes()[..inline].to_vec();
            end += value.len().next_multiple_of(2) as u64;
            details.push(std::mem::replace(&mut value, place));
        }
        let place = entries.partition_point(|e| e.tag < t.tag);
        entries.insert(place, Entry { tag: t.tag, kind: t.kind, count: t.count, value });
    }
    (details, end)
}

/// The layout `write` would give a picture of this size (for tests).
pub fn layout(width: u32, height: u32, rows_per_strip: u32, icc: Option<&[u8]>, ppi: f64, bigtiff: bool) -> Result<Layout, Error> {
    Plan::new(width, height, rows_per_strip, icc, ppi, &Meta::NONE, bigtiff, Shape::RGB8, None).map(|p| p.layout)
}

/// How to write: everything `formats.save_array` decides, plus the test-only
/// limit of a classic file.
#[derive(Clone, Debug)]
pub struct Options {
    pub bigtiff: bool,
    pub rows_per_strip: u32,
    /// The last byte a classic file may reach (`u32::MAX`; lower in tests).
    pub classic_limit: u64,
}

/// Write `pixels` as an LZW TIFF to `part` (a long path): the file
/// `formats.save_array` writes, BigTIFF when the raw pixels pass
/// `bigtiff_from` bytes. Returns the file's size.
pub fn write(
    part: &Path,
    pixels: &View,
    icc: Option<&[u8]>,
    ppi: f64,
    threads: usize,
    bigtiff_from: u64,
    cancel: &AtomicI32,
) -> Result<u64, Refusal> {
    write_with(part, pixels, icc, ppi, threads, &options(pixels.w, pixels.h, bigtiff_from, &Meta::NONE, Shape::RGB8), cancel)
}

/// What `formats.save_array` decides for a `w` x `h` picture whose pixels are
/// `shape`: BigTIFF past `bigtiff_from` raw bytes, those of its details `meta`
/// counted, and rows a strip as `tiff_strip_rows` has them for RGB.
pub(super) fn options(w: u32, h: u32, bigtiff_from: u64, meta: &Meta, shape: Shape) -> Options {
    let row = w as u64 * shape.size() as u64;
    Options {
        bigtiff: row * h as u64 > bigtiff_from.saturating_sub(meta.len()),
        rows_per_strip: tiff_strip_rows((row / 3).max(1)).min(u32::MAX as u64) as u32,
        classic_limit: u32::MAX as u64,
    }
}

/// `write` with every choice given.
pub fn write_with(
    part: &Path,
    pixels: &View,
    icc: Option<&[u8]>,
    ppi: f64,
    threads: usize,
    options: &Options,
    cancel: &AtomicI32,
) -> Result<u64, Refusal> {
    write_from(part, pixels, icc, ppi, &Meta::NONE, threads, options, cancel, &|_| ()).map_err(|stop| refusal(stop, cancel))
}

/// What a stop of the TIFF writer comes to.
pub(super) fn refusal(stop: Stop, cancel: &AtomicI32) -> Refusal {
    if let Some(e) = not_followed(&stop) {
        return Refusal::Words(e);
    }
    match stop {
        Stop::Cancelled => Refusal::Cancelled,
        Stop::Core(e) if e.code == dfv_core::CANCELLED || is_cancelled(cancel) => Refusal::Cancelled,
        Stop::Core(e) if e.code == dfv_core::ERR_MEMORY => Refusal::Words(Error::memory(crate::messages::NO_MEMORY_SAVE)),
        Stop::Core(e) => Refusal::Words(Error::internal(e.message)),
        Stop::Io(e) => Refusal::Words(io_error(&e)),
        Stop::Words(e) => Refusal::Words(e),
        Stop::Again | Stop::LoadEnded => unreachable!("handled above"),
    }
}

/// `write_with` from any source of rows (a picture still loading, §6). On
/// any stop the part is closed and removed before this returns.
#[allow(clippy::too_many_arguments)]
pub(super) fn write_from(
    part: &Path,
    pixels: &dyn Source,
    icc: Option<&[u8]>,
    ppi: f64,
    meta: &Meta,
    threads: usize,
    options: &Options,
    cancel: &AtomicI32,
    told: Told,
) -> Result<u64, Stop> {
    let (w, h) = (pixels.width(), pixels.height());
    if w == 0 || h == 0 {
        return Err(Stop::Words(Error::value(format!("TIFF: can't write a picture of {w} x {h}"))));
    }
    if is_cancelled(cancel) {
        return Err(Stop::Cancelled);
    }
    let plan = Plan::new(w, h, options.rows_per_strip, icc, ppi, meta, options.bigtiff, pixels.shape(), None).map_err(Stop::Words)?;
    let file = File::create(part).map_err(Stop::Io)?;
    let finished = Buffered::new(1 << 20, file).map_err(Stop::Io).and_then(|mut sink| {
        let (offsets, counts, end) = encode(&mut sink, pixels, &plan, true, threads.max(1), options, cancel, told)?;
        let mut file = sink.done().map_err(Stop::Io)?;
        patch(&mut file, &plan, &offsets, &counts).map(|()| end)
    });
    // (The handle is closed before the file is removed.)
    finished.inspect_err(|_| target::remove(part))
}

/// Write `pixels` behind the pages that `file` has, as the page `page`: what the next
/// one follows. After a stop the pages before it are as they were. `packed`: its strips,
/// where they are made.
#[allow(clippy::too_many_arguments)]
pub(super) fn write_page(
    file: &mut File,
    pixels: &dyn Source,
    icc: Option<&[u8]>,
    ppi: f64,
    meta: &Meta,
    threads: usize,
    options: &Options,
    page: Follows,
    packed: Option<&Packed>,
    cancel: &AtomicI32,
    told: Told,
) -> Result<Follows, Stop> {
    let plan = Plan::new(pixels.width(), pixels.height(), options.rows_per_strip, icc, ppi, meta, options.bigtiff, pixels.shape(), Some(page));
    let plan = plan.map_err(Stop::Words)?;
    let Layout { bigtiff, ifd_at, data_at, .. } = plan.layout;
    if !bigtiff && data_at > options.classic_limit {
        return Err(Stop::Words(Error::value(PASSED_4GB)));
    }
    file.seek(SeekFrom::Start(page.at)).map_err(Stop::Io)?;
    let mut sink = Buffered::new(1 << 20, &mut *file).map_err(Stop::Io)?;
    if page.number > 0 {
        sink.write_all(&[0][..(page.at % 2) as usize]).map_err(Stop::Io)?;
    }
    let first = page.number == 0;
    let (offsets, counts, end) = match packed {
        None => encode(&mut sink, pixels, &plan, first, threads.max(1), options, cancel, told)?,
        Some(p) => {
            let end = data_at + p.bytes.len() as u64;
            if !bigtiff && end > options.classic_limit + 1 {
                return Err(Stop::Words(Error::value(PASSED_4GB)));
            }
            front(&mut sink, &plan, first)?;
            sink.write_all(&p.bytes).map_err(Stop::Io)?;
            (p.offsets.iter().map(|at| data_at + at).collect(), p.counts.clone(), end)
        }
    };
    sink.done().map_err(Stop::Io)?;
    patch(file, &plan, &offsets, &counts)?;
    if page.number > 0 {
        let next = ifd_at.to_le_bytes();
        file.seek(SeekFrom::Start(page.chain)).and_then(|_| file.write_all(&next[..if bigtiff { 8 } else { 4 }])).map_err(Stop::Io)?;
    }
    Ok(Follows { number: page.number + 1, at: end, chain: plan.chain() })
}

/// The IFD with the real offsets and counts, over the zeros.
fn patch(file: &mut File, plan: &Plan, offsets: &[u64], counts: &[u64]) -> Result<(), Stop> {
    let ifd = plan.ifd(offsets, counts).map_err(Stop::Words)?;
    debug_assert_eq!(ifd.len() as u64, plan.layout.ifd_len);
    file.seek(SeekFrom::Start(plan.layout.ifd_at)).map_err(Stop::Io)?;
    file.write_all(&ifd).map_err(Stop::Io)?;
    file.flush().map_err(Stop::Io)
}

/// A page's strips, made before it is known where they go: the offsets are those in
/// `bytes`.
pub(super) struct Packed {
    offsets: Vec<u64>,
    counts: Vec<u64>,
    bytes: Vec<u8>,
}

/// The strips of `pixels` for `write_page`.
pub(super) fn packed(pixels: &dyn Source, threads: usize, options: &Options, cancel: &AtomicI32, told: Told) -> Result<Packed, Stop> {
    let rows = options.rows_per_strip.clamp(1, pixels.height().max(1));
    let mut out = crate::room::Written::default();
    let (offsets, counts, _) = strips(&mut out, pixels, rows, 0, u64::MAX, threads, cancel, told)?;
    Ok(Packed { offsets, counts, bytes: out.bytes })
}

/// The header (of the file's `first` page), the details, a blank IFD and the padding.
fn front(out: &mut dyn Write, plan: &Plan, first: bool) -> Result<(), Stop> {
    if first {
        out.write_all(&plan.header()).map_err(Stop::Io)?;
    }
    for piece in &plan.details {
        out.write_all(piece).map_err(Stop::Io)?;
        out.write_all(&[0][..piece.len() % 2]).map_err(Stop::Io)?;
    }
    let mut ifd = plan.ifd(&[], &[]).map_err(Stop::Words)?;
    ifd.resize((plan.layout.data_at - plan.layout.ifd_at) as usize, 0);
    out.write_all(&ifd).map_err(Stop::Io)
}

/// `front`, then the strips in order. Returns their offsets and counts, and the file's
/// size.
#[allow(clippy::type_complexity, clippy::too_many_arguments)]
fn encode(
    out: &mut dyn Write,
    pixels: &dyn Source,
    plan: &Plan,
    first: bool,
    threads: usize,
    options: &Options,
    cancel: &AtomicI32,
    told: Told,
) -> Result<(Vec<u64>, Vec<u64>, u64), Stop> {
    front(out, plan, first)?;
    let limit = if plan.layout.bigtiff { u64::MAX } else { options.classic_limit };
    strips(out, pixels, plan.layout.rows_per_strip, plan.layout.data_at, limit, threads, cancel, told)
}

/// The strips of `rows` rows, for byte `at` of a file whose last byte is `limit` at most.
#[allow(clippy::type_complexity, clippy::too_many_arguments)]
fn strips(
    out: &mut dyn Write,
    pixels: &dyn Source,
    rows: u32,
    mut at: u64,
    limit: u64,
    threads: usize,
    cancel: &AtomicI32,
    told: Told,
) -> Result<(Vec<u64>, Vec<u64>, u64), Stop> {
    let (width, height) = (pixels.width() as usize, pixels.height() as usize);
    let count = pixels.height().div_ceil(rows) as usize;
    let rows = rows as usize;
    let span = |n: usize| -> (u32, u32) {
        let y0 = (n * rows).min(height);
        (y0 as u32, (y0 + rows).min(height) as u32)
    };
    let shape = pixels.shape();
    let row_len = width * shape.size();
    // (Rows between two looks at `cancel`: about 2 ms of work.)
    let look = ((256 << 10) / row_len).clamp(1, 64);
    // Per thread: an encoder and a row of predicted bytes. Output buffers
    // come back once written.
    let tools: Mutex<Vec<(lzw::Encoder, Vec<u8>)>> = Mutex::new(Vec::new());
    let spare: Mutex<Vec<Vec<u8>>> = Mutex::new(Vec::new());
    let mut offsets = Vec::with_capacity(count);
    let mut counts = Vec::with_capacity(count);
    let done = Meter::new(told, height as u64);
    pixels.pass(&mut (0..count).map(span));
    in_order_when(
        count,
        2 * threads,
        threads,
        cancel,
        &|n| {
            let (y0, y1) = span(n);
            pixels.ready(y0, y1)
        },
        &|| pixels.wait(),
        |n| {
            let (mut enc, mut scratch) = tools
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .pop()
                .unwrap_or_else(|| (lzw::Encoder::new(), Vec::new()));
            let no_memory = |_| CoreError { code: dfv_core::ERR_MEMORY, message: crate::messages::NO_MEMORY_SAVE.into() };
            scratch.try_reserve_exact(row_len - scratch.len()).map_err(no_memory)?;
            scratch.resize(row_len, 0);
            let mut buf = spare.lock().unwrap_or_else(|p| p.into_inner()).pop().unwrap_or_default();
            buf.clear();
            let (y0, y1) = span(n);
            pixels.need(y0, y1)?;
            let stride = pixels.stride();
            let strip = pixels.rows(y0, y1);
            enc.begin(&mut buf);
            let n = (y1 - y0) as usize;
            for y in 0..n {
                if y % look == 0 {
                    if is_cancelled(cancel) {
                        return Err(CoreError { code: dfv_core::CANCELLED, message: "cancelled".into() });
                    }
                    done.add(look.min(n - y) as u64);
                }
                // (LZW makes at most 12 bits of a byte, and some at its start and end.)
                buf.try_reserve(row_len / 2 * 3 + 64).map_err(no_memory)?;
                let start = y * stride;
                shape.predict(&strip[start..start + row_len], &mut scratch);
                enc.push(&scratch, &mut buf);
            }
            enc.finish(&mut buf);
            pixels.read(y0, y1);
            tools.lock().unwrap_or_else(|p| p.into_inner()).push((enc, scratch));
            Ok(buf)
        },
        |_, buf| {
            let len = buf.len() as u64;
            if at > limit || at + len > limit.saturating_add(1) {
                return Err(Stop::Words(Error::value(PASSED_4GB)));
            }
            out.write_all(&buf).map_err(Stop::Io)?;
            offsets.push(at);
            counts.push(len);
            at += len;
            spare.lock().unwrap_or_else(|p| p.into_inner()).push(buf);
            Ok(())
        },
    )?;
    if is_cancelled(cancel) {
        return Err(Stop::Cancelled);
    }
    out.flush().map_err(Stop::Io)?;
    Ok((offsets, counts, at))
}
