//! A JPEG's header: the marker walk, the parallel plan and the header facts
//! (design §5.1, Appendix D.1-D.2).
//!
//! - [`segments`] is `jpeg_parallel._segments` (jpeg_parallel.py:134-156).
//! - [`plan_from`] is `jpeg_parallel._plan_from` (jpeg_parallel.py:534-604),
//!   which says whether the restart-marker parallel path can read the file;
//!   [`Refusal`] says why not where Python just returns None.
//! - [`Facts`] are what `ImageStore` takes from **libvips** for every JPEG
//!   (imaging.py:1253-1266): the turn, the colour profile and the resolution.
//!   Where libvips and `read_plan`'s own `icc`/`ppi`/`orientation` disagree,
//!   libvips is followed, since it is what the Python engine shows (see
//!   [`Facts`] for the rules and how they were checked).
//!
//! Everything works on the mapped file. Python reads the first 256 KiB and,
//! if the walk fails there, the first 64 MiB (jpeg_parallel.py:513-525); one
//! walk over at most the first 64 MiB gives the same answer (design §5.1).

use crate::colour::adobe_rgb;
use crate::text::round4;
use crate::{room, sane_ppi};

/// How far into the file the header may reach (jpeg_parallel.py:517).
pub const HEAD_MAX: usize = 64 << 20;

/// Why the marker walk stopped: `_segments`' ValueErrors, word for word.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WalkError {
    /// The file does not start `FF D8`.
    NotJpeg,
    /// A marker or a segment runs past the end, or a length is below 2.
    CutShort,
    /// A byte other than `FF` where a marker should start.
    Damaged,
    /// `FF D9` before any scan.
    NoImageData,
}

impl WalkError {
    /// The ValueError's text in `jpeg_parallel._segments`.
    pub fn words(self) -> &'static str {
        match self {
            WalkError::NotJpeg => "not a JPEG",
            WalkError::CutShort => "JPEG header is cut short",
            WalkError::Damaged => "JPEG header is damaged",
            WalkError::NoImageData => "JPEG has no image data",
        }
    }
}

impl std::fmt::Display for WalkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.words())
    }
}

/// One header segment: its marker and where its payload lies in the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Segment {
    pub marker: u8,
    /// First payload byte (just after the two length bytes).
    pub start: usize,
    /// One past the last payload byte.
    pub end: usize,
}

/// `_segments`: each length-bearing segment up to and including the first
/// SOS. The scan's data starts at the last segment's `end`.
pub fn segments(data: &[u8]) -> Result<Vec<Segment>, WalkError> {
    walk(data, false)
}

/// `segments` as libjpeg finds them (jdmarker.c's `next_marker` and
/// `skip_variable`): bytes between two segments are passed over, and an APPn,
/// COM or DNL segment that says it is shorter than its own length is an empty one.
/// Every fast way of reading a JPEG goes by `segments`; a file that only this
/// one gets through is libjpeg-turbo's (`rare.rs`).
pub fn segments_loose(data: &[u8]) -> Result<Vec<Segment>, WalkError> {
    walk(data, true)
}

fn walk(data: &[u8], loose: bool) -> Result<Vec<Segment>, WalkError> {
    if data.len() < 2 || data[0] != 0xFF || data[1] != 0xD8 {
        return Err(WalkError::NotJpeg);
    }
    let size = data.len();
    let mut out = Vec::new();
    let mut i = 2usize;
    loop {
        if i + 4 > size {
            return Err(WalkError::CutShort);
        }
        let marker = data[i + 1];
        if data[i] != 0xFF || marker == 0 {
            if !loose {
                return Err(WalkError::Damaged);
            }
            i += 1;
            continue;
        }
        if marker == 0xFF {
            i += 1; // fill byte before a marker
            continue;
        }
        if marker == 0x01 || marker == 0xD8 || (0xD0..=0xD7).contains(&marker) {
            i += 2; // markers that stand alone
            continue;
        }
        if marker == 0xD9 {
            return Err(WalkError::NoImageData);
        }
        let length = ((data[i + 2] as usize) << 8) | data[i + 3] as usize;
        let length = if loose && matches!(marker, 0xDC | 0xE0..=0xEF | 0xFE) { length.max(2) } else { length };
        if length < 2 || i + 2 + length > size {
            return Err(WalkError::CutShort);
        }
        out.push(Segment { marker, start: i + 4, end: i + 2 + length });
        i += 2 + length;
        if marker == 0xDA {
            return Ok(out);
        }
    }
}

/// Why `read_plan` gives None for a file whose header walk succeeded (or the
/// walk's own error). The order of the checks is Python's, so a file with
/// several faults gets the first one Python meets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The file does not start `FF D8 FF`.
    NotJpeg,
    /// The marker walk failed.
    Header(WalkError),
    /// A second SOF0/SOF1.
    TwoFrames,
    /// A frame other than baseline or extended sequential Huffman: SOF2
    /// (progressive), SOF3 (lossless), SOF5-7, SOF9-11, SOF13-15. The marker.
    OtherFrame(u8),
    /// A DRI segment shorter than 2 bytes.
    ShortRestart,
    /// No SOF0/SOF1 frame.
    NoFrame,
    /// No DRI segment, or a restart interval of 0.
    NoRestart,
    /// A frame header shorter than 6 bytes, or than `6 + 3*components`.
    ShortFrame,
    /// Sample precision other than 8 (the precision).
    Precision(u8),
    /// Not 1 or 3 components (CMYK, YCCK, ...): the count.
    Components(u8),
    /// Width or height 0.
    NoSize,
    /// A sampling factor other than 1, 2 or 4.
    Sampling,
    /// A scan header too short for the frame's components.
    ShortScan,
    /// The first scan does not hold every component.
    ScanComponents,
    /// The scan's last three bytes are not `00 3F 00` (Ss, Se, Ah/Al of a
    /// sequential scan).
    ScanTail,
    /// Fewer than 2 restart intervals.
    OneInterval,
    /// Rows that decode on their own are more than 4096 apart.
    SegmentTooTall,
    /// Rows that decode on their own are no fewer than the picture's rows.
    SegmentWholePicture,
}

impl Refusal {
    /// A few words for the bench and for logs.
    pub fn words(self) -> String {
        match self {
            Refusal::NotJpeg => "not a JPEG".into(),
            Refusal::Header(e) => e.words().into(),
            Refusal::TwoFrames => "two frame headers".into(),
            Refusal::OtherFrame(0xC2) => "progressive".into(),
            Refusal::OtherFrame(m) => format!("SOF{} frame", m - 0xC0),
            Refusal::ShortRestart => "DRI segment too short".into(),
            Refusal::NoFrame => "no baseline frame".into(),
            Refusal::NoRestart => "no restart markers (no DRI)".into(),
            Refusal::ShortFrame => "frame header too short".into(),
            Refusal::Precision(p) => format!("{p}-bit"),
            Refusal::Components(n) => format!("{n} components"),
            Refusal::NoSize => "no width or height".into(),
            Refusal::Sampling => "sampling factors other than 1, 2 or 4".into(),
            Refusal::ShortScan => "scan header too short".into(),
            Refusal::ScanComponents => "a scan without every component".into(),
            Refusal::ScanTail => "not a sequential scan".into(),
            Refusal::OneInterval => "fewer than 2 restart intervals".into(),
            Refusal::SegmentTooTall => "restart markers too far apart".into(),
            Refusal::SegmentWholePicture => "restart markers no closer than the picture's height".into(),
        }
    }
}

/// `read_plan`'s answer when it is not None (jpeg_parallel.py:596-604), with
/// the intermediate numbers the loader needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JpegPlan {
    /// As stored (before the turn).
    pub width: u32,
    pub height: u32,
    /// 1 or 3.
    pub bands: u8,
    /// (h, v) per component as `_plan_from` uses them: `[(1, 1)]` for one
    /// component, whatever the file says.
    pub sampling: Vec<(u8, u8)>,
    /// "444", "422", "420", "440", "411" or "other".
    pub subsampling: &'static str,
    /// MCUs between restart markers (never 0).
    pub restart: u16,
    /// Restart intervals in the scan.
    pub intervals: u64,
    pub mcu_w: u32,
    pub mcu_h: u32,
    /// MCUs across and down.
    pub per_row: u64,
    pub mcu_rows: u64,
    /// MCU rows, and restart intervals, between rows that decode on their own.
    pub unit_rows: u64,
    pub unit_intervals: u64,
    /// Pixel rows between rows that decode on their own (`unit_rows * mcu_h`).
    pub seg_h: u32,
    /// A run needs a neighbouring unit above and below (some component is
    /// subsampled vertically).
    pub context: bool,
    /// `_head`: SOI, then in file order every DQT, DHT, SOF0/1, DRI, SOS,
    /// APP14 and JFIF APP0 segment.
    pub head: Vec<u8>,
    /// Where the frame's height sits in `head`.
    pub hpos: usize,
    /// Where the scan's data starts in the file.
    pub scan: usize,
    /// `per_row * mcu_rows`.
    pub mcus: u64,
    /// `mcus * Σ(h*v)`.
    pub blocks: u64,
}

/// The first frame header (any SOF), for the whole-file path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameInfo {
    /// The SOF marker (`0xC0`..=`0xCF`, not C4, C8 or CC).
    pub sof: u8,
    pub precision: u8,
    /// As stored (before the turn).
    pub width: u32,
    pub height: u32,
    pub bands: u8,
    /// (h, v) per component as the file gives them (as many as fit in the
    /// segment).
    pub sampling: Vec<(u8, u8)>,
}

/// The header facts the Python engine takes from libvips (imaging.py:1253-1266).
///
/// Rules (libvips 8.18.0 through pyvips, checked on hand-built variants of the
/// fixtures on 2026-12-12; the unit tests below hold each probed answer):
/// - **turn**: the first APP1 whose payload starts `Exif` (longer than 4
///   bytes) is the only one read, even when it does not parse. Its IFD0 tag
///   0x0112, SHORT or LONG. Values outside 2..8 count as 1.
/// - **icc**: APP2 payloads longer than 14 bytes starting `ICC_PROFILE`
///   (the byte after it is not checked). Chunk `n` (byte 12) for `n` in
///   1..=100 goes in slot `n`, a later one replacing an earlier; the chunks are
///   joined from 1 up to the first empty slot. The count byte is ignored.
///   (`read_plan` instead gives None unless the numbers are exactly `1..k`.)
///   A picture in three colours without such a segment, not even a damaged
///   one, that EXIF says is in Adobe RGB gets the profile of
///   `colour::adobe_rgb` (P6-C1; not from libvips).
/// - **ppi** (`xres` in pixels per mm, then `round(xres*25.4, 4)`, kept when
///   over 26, then `sane_ppi`):
///   - Exif XResolution and YResolution (RATIONAL; a zero denominator reads
///     as 0) both present, and ResolutionUnit (default 2) 1, 2 or 3:
///     `xres = x` (1), `x/25.4` (2), `x/10` (3);
///   - else the last JFIF APP0 (payload of 14 bytes or more) whose X and Y
///     densities are both other than 1, with unit 1 (`xd/25.4`) or 2
///     (`xd/10`);
///   - else 72 dpi. So a JPEG with no resolution has ppi 72, not None.
/// - **adobe_transform**: the last APP14 `Adobe` segment (12 bytes or more),
///   byte 11. It decides how libjpeg reads three components (0: RGB).
#[derive(Clone, Debug, PartialEq)]
pub struct Facts {
    /// EXIF orientation after `ImageStore`'s rule: 1-8.
    pub turn: u8,
    /// The Exif block names an orientation (1..8): a `turn` of 1 is then
    /// what the file says, not a default.
    pub turn_given: bool,
    pub icc: Option<Vec<u8>>,
    /// A profile or EXIF says what the colours are.
    pub colours_given: bool,
    pub ppi: Option<f64>,
    pub adobe_transform: Option<u8>,
}

/// Everything the header says: the walk's result for every planner.
#[derive(Clone, Debug, PartialEq)]
pub struct JpegHeader {
    /// The first SOF segment, when it holds at least 6 bytes.
    pub frame: Option<FrameInfo>,
    /// The last DRI's interval (0 when it says 0), if any.
    pub restart: Option<u16>,
    /// Where the first scan's data starts.
    pub scan: usize,
    pub facts: Facts,
    /// The parallel plan, or why `read_plan` would give None.
    pub plan: Result<JpegPlan, Refusal>,
}

impl JpegHeader {
    /// (width, height) the right way up, as `ImageStore` reports them:
    /// swapped when `turn >= 5`. None without a frame.
    pub fn upright_size(&self) -> Option<(u32, u32)> {
        let f = self.frame.as_ref()?;
        Some(if self.facts.turn >= 5 { (f.height, f.width) } else { (f.width, f.height) })
    }

    /// One component (`ImageStore.grey`).
    pub fn grey(&self) -> Option<bool> {
        self.frame.as_ref().map(|f| f.bands == 1)
    }
}

fn be16(b: &[u8]) -> u16 {
    u16::from_be_bytes([b[0], b[1]])
}

/// A SOF marker that starts a frame (C0-CF, but not DHT C4, JPG C8 or DAC CC).
fn is_sof(marker: u8) -> bool {
    (0xC0..=0xCF).contains(&marker) && !matches!(marker, 0xC4 | 0xC8 | 0xCC)
}

/// Walk the header of `data` (the whole file, or as much as is mapped) and
/// say everything about it. Err when the walk itself fails (the file is not a
/// JPEG, or its header is damaged or cut short).
pub fn read_header(data: &[u8]) -> Result<JpegHeader, WalkError> {
    header_by(data, segments)
}

/// `read_header` by libjpeg's own walk (`segments_loose`).
pub fn read_header_loose(data: &[u8]) -> Result<JpegHeader, WalkError> {
    header_by(data, segments_loose)
}

fn header_by(data: &[u8], walk: fn(&[u8]) -> Result<Vec<Segment>, WalkError>) -> Result<JpegHeader, WalkError> {
    let head = &data[..data.len().min(HEAD_MAX)];
    let segs = walk(head)?;
    let plan = if head.len() >= 3 && head[2] == 0xFF {
        plan_from(head, &segs)
    } else {
        Err(Refusal::NotJpeg) // (unreachable: the walk fails first)
    };
    let mut frame = None;
    let mut restart = None;
    let mut seen_frame = false;
    for s in &segs {
        let p = &head[s.start..s.end];
        if is_sof(s.marker) && !seen_frame {
            seen_frame = true;
            if p.len() >= 6 {
                let bands = p[5];
                let sampling = (0..bands as usize)
                    .map_while(|c| p.get(7 + 3 * c).map(|&b| (b >> 4, b & 15)))
                    .collect();
                frame = Some(FrameInfo {
                    sof: s.marker,
                    precision: p[0],
                    height: be16(&p[1..3]) as u32,
                    width: be16(&p[3..5]) as u32,
                    bands,
                    sampling,
                });
            }
        } else if s.marker == 0xDD && p.len() >= 2 {
            restart = Some(be16(p));
        }
    }
    let scan = segs.last().map(|s| s.end).unwrap_or(0);
    let facts = facts(head, &segs, frame.as_ref().map_or(0, |f| f.bands));
    Ok(JpegHeader { frame, restart, scan, facts, plan })
}

/// `read_plan` (jpeg_parallel.py:480-533): the parallel plan, or why not.
pub fn read_plan(data: &[u8]) -> Result<JpegPlan, Refusal> {
    let head = &data[..data.len().min(HEAD_MAX)];
    if head.len() < 3 || head[..3] != [0xFF, 0xD8, 0xFF] {
        return Err(Refusal::NotJpeg);
    }
    let segs = segments(head).map_err(Refusal::Header)?;
    plan_from(head, &segs)
}

/// `_segment`: a segment re-encoded from its marker and payload (which gives
/// back the file's own bytes, without any fill bytes before the marker).
fn push_segment(out: &mut Vec<u8>, marker: u8, payload: &[u8]) {
    out.push(0xFF);
    out.push(marker);
    out.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
    out.extend_from_slice(payload);
}

/// `_plan_from` (jpeg_parallel.py:534-604), check for check in Python's order.
pub fn plan_from(head: &[u8], segs: &[Segment]) -> Result<JpegPlan, Refusal> {
    let mut frame: Option<&[u8]> = None;
    let mut restart: Option<u16> = None;
    let mut keep: Vec<u8> = vec![0xFF, 0xD8];
    let mut hpos = 0usize;
    for s in segs {
        let payload = &head[s.start..s.end];
        let m = s.marker;
        if m == 0xC0 || m == 0xC1 {
            if frame.is_some() {
                return Err(Refusal::TwoFrames);
            }
            frame = Some(payload);
            hpos = keep.len() + 5;
        } else if is_sof(m) {
            return Err(Refusal::OtherFrame(m));
        } else if m == 0xDD {
            if payload.len() < 2 {
                return Err(Refusal::ShortRestart);
            }
            restart = Some(be16(payload));
        }
        let jfif = m == 0xE0 && payload.starts_with(b"JFIF\0");
        if matches!(m, 0xDB | 0xC4 | 0xC0 | 0xC1 | 0xDD | 0xDA | 0xEE) || jfif {
            push_segment(&mut keep, m, payload);
        }
    }
    let frame = frame.ok_or(Refusal::NoFrame)?;
    let restart = match restart {
        Some(r) if r != 0 => r,
        _ => return Err(Refusal::NoRestart),
    };
    if frame.len() < 6 {
        return Err(Refusal::ShortFrame);
    }
    let precision = frame[0];
    let height = be16(&frame[1..3]) as u32;
    let width = be16(&frame[3..5]) as u32;
    let bands = frame[5];
    if precision != 8 {
        return Err(Refusal::Precision(precision));
    }
    if bands != 1 && bands != 3 {
        return Err(Refusal::Components(bands));
    }
    if width == 0 || height == 0 {
        return Err(Refusal::NoSize);
    }
    if frame.len() < 6 + 3 * bands as usize {
        return Err(Refusal::ShortFrame);
    }
    let mut factors: Vec<(u8, u8)> =
        (0..bands as usize).map(|c| (frame[7 + 3 * c] >> 4, frame[7 + 3 * c] & 15)).collect();
    if bands == 1 {
        factors = vec![(1, 1)]; // a lone component is never interleaved
    }
    let hmax = factors.iter().map(|f| f.0).max().unwrap();
    let vmax = factors.iter().map(|f| f.1).max().unwrap();
    let legal = |x: u8| x == 1 || x == 2 || x == 4;
    if !factors.iter().all(|&(h, v)| legal(h) && legal(v)) {
        return Err(Refusal::Sampling);
    }
    let last = segs.last().expect("the walk ends with SOS");
    let scan = &head[last.start..last.end];
    if scan.len() < 1 + 2 * bands as usize + 3 {
        return Err(Refusal::ShortScan);
    }
    if scan[0] != bands {
        return Err(Refusal::ScanComponents);
    }
    if scan[scan.len() - 3..] != [0x00, 0x3F, 0x00] {
        return Err(Refusal::ScanTail);
    }
    let mcu_w = 8 * hmax as u32;
    let mcu_h = 8 * vmax as u32;
    let per_row = (width as u64).div_ceil(mcu_w as u64);
    let mcu_rows = (height as u64).div_ceil(mcu_h as u64);
    let intervals = (per_row * mcu_rows).div_ceil(restart as u64);
    let shared = gcd(per_row, restart as u64);
    let unit_rows = restart as u64 / shared;
    let unit_intervals = per_row / shared;
    let seg_h = unit_rows * mcu_h as u64;
    if intervals < 2 {
        return Err(Refusal::OneInterval);
    }
    if seg_h > 4096 {
        return Err(Refusal::SegmentTooTall);
    }
    if seg_h >= height as u64 {
        return Err(Refusal::SegmentWholePicture);
    }
    let mcus = per_row * mcu_rows;
    Ok(JpegPlan {
        width,
        height,
        bands,
        subsampling: subsampling_name(&factors, hmax, vmax),
        context: factors.iter().any(|&(_, v)| v < vmax),
        blocks: mcus * factors.iter().map(|&(h, v)| h as u64 * v as u64).sum::<u64>(),
        sampling: factors,
        restart,
        intervals,
        mcu_w,
        mcu_h,
        per_row,
        mcu_rows,
        unit_rows,
        unit_intervals,
        seg_h: seg_h as u32,
        head: keep,
        hpos,
        scan: last.end,
        mcus,
    })
}

fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

/// `read_plan`'s subsampling name (jpeg_parallel.py:589-597).
fn subsampling_name(factors: &[(u8, u8)], hmax: u8, vmax: u8) -> &'static str {
    if factors[0] != (hmax, vmax) {
        return "other";
    }
    let mut ratio: Vec<(u8, u8)> = factors[1..].iter().map(|&(h, v)| (hmax / h, vmax / v)).collect();
    ratio.sort_unstable();
    ratio.dedup();
    if ratio.is_empty() {
        ratio.push((1, 1));
    }
    match ratio[..] {
        [(1, 1)] => "444",
        [(2, 1)] => "422",
        [(2, 2)] => "420",
        [(1, 2)] => "440",
        [(4, 1)] => "411",
        _ => "other",
    }
}

/// libvips' default resolution for a JPEG: 72 dpi, in pixels per mm.
const DEFAULT_XRES: f64 = 72.0 / 25.4;
/// The most ICC chunks libvips takes (found by trying: chunk 101 is dropped).
const ICC_CHUNKS: usize = 100;

/// The header facts, by libvips' rules (see [`Facts`]).
fn facts(head: &[u8], segs: &[Segment], bands: u8) -> Facts {
    let mut exif: Option<&[u8]> = None;
    let mut jfif_xres: Option<f64> = None;
    let mut adobe_transform = None;
    let mut chunks: Vec<Option<&[u8]>> = vec![None; ICC_CHUNKS];
    let mut a_profile = false;
    for s in segs {
        let p = &head[s.start..s.end];
        match s.marker {
            0xE0 if p.len() >= 14 && p.starts_with(b"JFIF\0") => {
                let unit = p[7];
                let (xd, yd) = (be16(&p[8..10]), be16(&p[10..12]));
                jfif_xres = None;
                if xd != 1 && yd != 1 {
                    jfif_xres = match unit {
                        1 => Some(xd as f64 / 25.4),
                        2 => Some(xd as f64 / 10.0),
                        _ => None,
                    };
                }
            }
            0xE1 if exif.is_none() && p.len() > 4 && p.starts_with(b"Exif") => exif = Some(p),
            0xE2 if p.starts_with(b"ICC_PROFILE") => {
                a_profile = true;
                let n = p.get(12).map_or(0, |&n| n as usize);
                if p.len() > 14 && (1..=ICC_CHUNKS).contains(&n) {
                    chunks[n - 1] = Some(&p[14..]);
                }
            }
            0xEE if p.len() >= 12 && p.starts_with(b"Adobe") => adobe_transform = Some(p[11]),
            _ => {}
        }
    }
    let parts = chunks.iter().map_while(|c| *c);
    let mut icc: Vec<u8> = Vec::new();
    if room::or_left_out(room::more(&mut icc, parts.clone().map(<[u8]>::len).sum())).is_some() {
        parts.for_each(|p| icc.extend_from_slice(p));
    }
    let tags = exif.and_then(|e| e.strip_prefix(b"Exif\0\0")).map(exif_tags).unwrap_or_default();
    let turn = match tags.orientation {
        Some(t @ 2..=8) => t as u8,
        _ => 1,
    };
    // (A profile, a damaged one too, goes before what EXIF says, which then isn't
    // looked for; and neither greys nor inks are RGB.)
    let said = exif.filter(|_| !a_profile && bands == 3).and_then(|e| adobe_rgb::said(e.get(6..)?, tags.exif?));
    let xres = tags.xres_mm().or(jfif_xres).unwrap_or(DEFAULT_XRES);
    let ppi = round4(xres * 25.4);
    Facts {
        turn,
        turn_given: matches!(tags.orientation, Some(1..=8)),
        colours_given: a_profile || said.is_some(),
        icc: if said == Some(true) { Some(adobe_rgb::PROFILE.to_vec()) } else { Some(icc).filter(|icc| !icc.is_empty()) },
        ppi: if ppi > 26.0 { sane_ppi(ppi) } else { None },
        adobe_transform,
    }
}

/// What IFD0 of an Exif block says.
#[derive(Default, Debug)]
pub(crate) struct ExifTags {
    pub(crate) orientation: Option<u32>,
    xres: Option<f64>,
    yres: Option<f64>,
    unit: Option<u32>,
    /// Where the EXIF directory is.
    exif: Option<u32>,
}

impl ExifTags {
    /// libvips' resolution from Exif, in pixels per mm, or None to keep the
    /// JFIF one.
    pub(crate) fn xres_mm(&self) -> Option<f64> {
        let (x, _y) = (self.xres?, self.yres?);
        match self.unit.unwrap_or(2) {
            1 => Some(x),
            2 => Some(x / 25.4),
            3 => Some(x / 10.0),
            _ => None,
        }
    }
}

/// Read IFD0 of a TIFF-structured Exif block (after `Exif\0\0`). Entries that
/// do not fit are skipped; the rest still count.
pub(crate) fn exif_tags(tiff: &[u8]) -> ExifTags {
    let mut out = ExifTags::default();
    let little = match tiff.get(..2) {
        Some(b"II") => true,
        Some(b"MM") => false,
        _ => return out,
    };
    let u16_at = |at: usize| -> Option<u32> {
        let b = tiff.get(at..at + 2)?;
        Some(if little { u16::from_le_bytes([b[0], b[1]]) } else { u16::from_be_bytes([b[0], b[1]]) } as u32)
    };
    let u32_at = |at: usize| -> Option<u32> {
        let b: [u8; 4] = tiff.get(at..at + 4)?.try_into().ok()?;
        Some(if little { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) })
    };
    let Some(ifd) = u32_at(4) else { return out };
    let ifd = ifd as usize;
    let Some(count) = u16_at(ifd) else { return out };
    for n in 0..count as usize {
        let at = ifd + 2 + n * 12;
        let (Some(tag), Some(kind)) = (u16_at(at), u16_at(at + 2)) else { break };
        let short_or_long = || match kind {
            3 => u16_at(at + 8),
            4 => u32_at(at + 8),
            _ => None,
        };
        let rational = || {
            if kind != 5 {
                return None;
            }
            let off = u32_at(at + 8)? as usize;
            let (top, bottom) = (u32_at(off)?, u32_at(off + 4)?);
            Some(if bottom == 0 { 0.0 } else { top as f64 / bottom as f64 })
        };
        match tag {
            0x0112 => out.orientation = short_or_long().or(out.orientation),
            0x011A => out.xres = rational().or(out.xres),
            0x011B => out.yres = rational().or(out.yres),
            0x0128 => out.unit = short_or_long().or(out.unit),
            0x8769 => out.exif = short_or_long().or(out.exif),
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seg(marker: u8, payload: &[u8]) -> Vec<u8> {
        let mut v = Vec::new();
        push_segment(&mut v, marker, payload);
        v
    }

    /// A header with nothing but `segs`, then some scan bytes and EOI.
    fn file(segs: &[Vec<u8>]) -> Vec<u8> {
        let mut v = vec![0xFF, 0xD8];
        for s in segs {
            v.extend_from_slice(s);
        }
        v.extend_from_slice(&[0x12, 0x34, 0xFF, 0xD9]);
        v
    }

    fn sos1() -> Vec<u8> {
        seg(0xDA, &[1, 1, 0x00, 0x00, 0x3F, 0x00])
    }

    fn sof_grey(w: u16, h: u16) -> Vec<u8> {
        let mut p = vec![8];
        p.extend_from_slice(&h.to_be_bytes());
        p.extend_from_slice(&w.to_be_bytes());
        p.extend_from_slice(&[1, 1, 0x11, 0]);
        seg(0xC0, &p)
    }

    fn facts_of(segs: &[Vec<u8>]) -> Facts {
        let mut all = segs.to_vec();
        all.push(sof_grey(64, 64));
        all.push(sos1());
        read_header(&file(&all)).unwrap().facts
    }

    fn jfif(unit: u8, x: u16, y: u16) -> Vec<u8> {
        let mut p = b"JFIF\0\x01\x01".to_vec();
        p.push(unit);
        p.extend_from_slice(&x.to_be_bytes());
        p.extend_from_slice(&y.to_be_bytes());
        p.extend_from_slice(&[0, 0]);
        seg(0xE0, &p)
    }

    /// An Exif APP1 (little-endian) with the given IFD0 entries: (tag, type,
    /// value); RATIONALs are (top, bottom) stored after the directory.
    fn exif(entries: &[(u16, u16, (u32, u32))]) -> Vec<u8> {
        let mut t = b"II\x2a\x00\x08\x00\x00\x00".to_vec();
        t.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        let mut extra = Vec::new();
        let data_at = 8 + 2 + 12 * entries.len() + 4;
        for &(tag, kind, (a, b)) in entries {
            t.extend_from_slice(&tag.to_le_bytes());
            t.extend_from_slice(&kind.to_le_bytes());
            t.extend_from_slice(&1u32.to_le_bytes());
            if kind == 5 {
                t.extend_from_slice(&((data_at + extra.len()) as u32).to_le_bytes());
                extra.extend_from_slice(&a.to_le_bytes());
                extra.extend_from_slice(&b.to_le_bytes());
            } else if kind == 3 {
                t.extend_from_slice(&(a as u16).to_le_bytes());
                t.extend_from_slice(&[0, 0]);
            } else {
                t.extend_from_slice(&a.to_le_bytes());
            }
        }
        t.extend_from_slice(&[0, 0, 0, 0]);
        t.extend_from_slice(&extra);
        let mut p = b"Exif\0\0".to_vec();
        p.extend_from_slice(&t);
        seg(0xE1, &p)
    }

    fn icc(n: u8, count: u8, data: &[u8]) -> Vec<u8> {
        let mut p = b"ICC_PROFILE\0".to_vec();
        p.extend_from_slice(&[n, count]);
        p.extend_from_slice(data);
        seg(0xE2, &p)
    }

    const XR: u16 = 0x011A;
    const YR: u16 = 0x011B;
    const UNIT: u16 = 0x0128;
    const TURN: u16 = 0x0112;

    fn ppi(segs: &[Vec<u8>]) -> Option<f64> {
        facts_of(segs).ppi
    }

    #[test]
    fn walk_errors_are_pythons() {
        assert_eq!(segments(b"\xff\xd9").unwrap_err(), WalkError::NotJpeg);
        assert_eq!(segments(b"\xff\xd8\xff").unwrap_err(), WalkError::CutShort);
        assert_eq!(segments(b"\xff\xd8\x00\x00\x00\x00").unwrap_err(), WalkError::Damaged);
        assert_eq!(segments(b"\xff\xd8\xff\xd9\x00\x00").unwrap_err(), WalkError::NoImageData);
        assert_eq!(segments(b"\xff\xd8\xff\xdb\x00\x01\x00").unwrap_err(), WalkError::CutShort);
        assert_eq!(segments(b"\xff\xd8\xff\xdb\x00\x09\x00").unwrap_err(), WalkError::CutShort);
        // Fill bytes and stand-alone markers are stepped over.
        let f = b"\xff\xd8\xff\xff\xff\xd0\xff\x01\xff\xda\x00\x02\x00\x00";
        assert_eq!(segments(f).unwrap(), vec![Segment { marker: 0xDA, start: 12, end: 12 }]);
        assert_eq!(WalkError::CutShort.to_string(), "JPEG header is cut short");
        assert_eq!(read_plan(b"\xff\xd8\x00\x00").unwrap_err(), Refusal::NotJpeg);
    }

    #[test]
    fn what_libjpeg_steps_over() {
        let whole = file(&[exif(&[(TURN, 3, (6, 0))]), sof_grey(40, 30), sos1()]);
        let good = read_header(&whole).unwrap();
        assert_eq!(read_header_loose(&whole).unwrap(), good);
        let second = segments(&whole).unwrap()[0].end;
        // (What is put before the second segment, and what the strict walk says.)
        let odd: [(&[u8], WalkError); 6] = [
            (b"\0", WalkError::Damaged),
            (b"\x12\x34\xff\0\x56", WalkError::Damaged),
            (b"\xff\0", WalkError::Damaged),
            (b"\xff\xe5\0\0", WalkError::CutShort),
            (b"\xff\xfe\0\x01", WalkError::CutShort),
            (b"\xff\xe5\0\0\0", WalkError::CutShort),
        ];
        for (between, strict) in odd {
            let f = [&whole[..second], between, &whole[second..]].concat();
            assert_eq!(read_header(&f).unwrap_err(), strict, "{between:x?}");
            let h = read_header_loose(&f).unwrap();
            assert_eq!((&h.frame, &h.facts, h.scan), (&good.frame, &good.facts, good.scan + between.len()), "{between:x?}");
        }
        // A table without a length is no table, and a file has to go on.
        assert_eq!(segments_loose(b"\xff\xd8\xff\xdb\0\0\0\0").unwrap_err(), WalkError::CutShort);
        assert_eq!(segments_loose(b"\xff\xd8\0\0\0\0\0\0").unwrap_err(), WalkError::CutShort);
    }

    #[test]
    fn no_resolution_is_72_dpi() {
        assert_eq!(ppi(&[]), Some(72.0));
        assert_eq!(ppi(&[jfif(0, 1, 1)]), Some(72.0));
        assert_eq!(ppi(&[jfif(0, 300, 300)]), Some(72.0));
        assert_eq!(ppi(&[jfif(3, 300, 300)]), Some(72.0));
        assert_eq!(ppi(&[seg(0xE0, b"JFXX\0\x10\0\0\0\0\0\0\0\0")]), Some(72.0));
    }

    #[test]
    fn jfif_resolution_as_libvips() {
        assert_eq!(ppi(&[jfif(1, 240, 240)]), Some(240.0));
        assert_eq!(ppi(&[jfif(1, 118, 118)]), Some(118.0));
        assert_eq!(ppi(&[jfif(2, 72, 72)]), Some(182.88));
        assert_eq!(ppi(&[jfif(2, 118, 118)]), Some(299.72));
        assert_eq!(ppi(&[jfif(2, 300, 300)]), Some(762.0));
        assert_eq!(ppi(&[jfif(1, 300, 100)]), Some(300.0));
        // A density of 1 either way means "aspect ratio only".
        assert_eq!(ppi(&[jfif(1, 300, 1)]), Some(72.0));
        assert_eq!(ppi(&[jfif(1, 1, 300)]), Some(72.0));
        assert_eq!(ppi(&[jfif(2, 1, 300)]), Some(72.0));
        // Density 0 is 0 ppi: not recorded.
        assert_eq!(ppi(&[jfif(1, 0, 0)]), None);
        // The last JFIF counts; one of 12 or 13 bytes does not.
        assert_eq!(ppi(&[jfif(1, 240, 240), jfif(1, 300, 300)]), Some(300.0));
        assert_eq!(ppi(&[seg(0xE0, b"JFIF\0\x01\x01\x01\x00\xf0\x00\xf0")]), Some(72.0));
        assert_eq!(ppi(&[seg(0xE0, b"JFIF\0\x01\x01\x01\x00\xf0\x00\xf0\x00")]), Some(72.0));
        // The version is not checked.
        assert_eq!(ppi(&[seg(0xE0, b"JFIF\0\x02\x01\x01\x00\xf0\x00\xf0\x00\x00")]), Some(240.0));
    }

    #[test]
    fn exif_resolution_as_libvips() {
        let r = |x: u32| (x, 1);
        assert_eq!(ppi(&[exif(&[(XR, 5, r(300)), (YR, 5, r(300)), (UNIT, 3, (2, 0))])]), Some(300.0));
        assert_eq!(ppi(&[exif(&[(XR, 5, r(300)), (YR, 5, r(300))])]), Some(300.0));
        assert_eq!(ppi(&[exif(&[(XR, 5, r(118)), (YR, 5, r(118)), (UNIT, 3, (3, 0))])]), Some(299.72));
        assert_eq!(ppi(&[exif(&[(XR, 5, r(300)), (YR, 5, r(300)), (UNIT, 3, (1, 0))])]), Some(7620.0));
        assert_eq!(ppi(&[exif(&[(XR, 5, r(300)), (YR, 5, r(100)), (UNIT, 3, (2, 0))])]), Some(300.0));
        // XResolution alone is not enough (hdr_exif_cm.jpg).
        assert_eq!(ppi(&[exif(&[(XR, 5, r(118)), (UNIT, 3, (3, 0))])]), Some(72.0));
        assert_eq!(ppi(&[exif(&[(YR, 5, r(300)), (UNIT, 3, (2, 0))]), jfif(1, 240, 240)]), Some(240.0));
        // Exif beats JFIF; an unknown unit leaves JFIF's.
        let both = [exif(&[(XR, 5, r(300)), (YR, 5, r(300)), (UNIT, 3, (2, 0))]), jfif(1, 240, 240)];
        assert_eq!(ppi(&both), Some(300.0));
        assert_eq!(ppi(&[exif(&[(XR, 5, r(300)), (YR, 5, r(300)), (UNIT, 3, (4, 0))])]), Some(72.0));
        let unit4 = [exif(&[(XR, 5, r(300)), (YR, 5, r(300)), (UNIT, 3, (4, 0))]), jfif(1, 240, 240)];
        assert_eq!(ppi(&unit4), Some(240.0));
        let unit0 = [exif(&[(XR, 5, r(300)), (YR, 5, r(300)), (UNIT, 3, (0, 0))]), jfif(1, 240, 240)];
        assert_eq!(ppi(&unit0), Some(240.0));
        // Zero, or a tiny value, wins over JFIF and then is "not recorded".
        let zero = [exif(&[(XR, 5, (0, 1)), (YR, 5, r(300)), (UNIT, 3, (2, 0))]), jfif(1, 240, 240)];
        assert_eq!(ppi(&zero), None);
        assert_eq!(ppi(&[exif(&[(XR, 5, (0, 0)), (YR, 5, (0, 0)), (UNIT, 3, (2, 0))])]), None);
        let third = [exif(&[(XR, 5, (1, 3)), (YR, 5, (1, 3)), (UNIT, 3, (2, 0))]), jfif(1, 240, 240)];
        assert_eq!(ppi(&third), None);
        assert_eq!(ppi(&[exif(&[(XR, 5, (30000001, 100000)), (YR, 5, (1, 3)), (UNIT, 3, (2, 0))])]), Some(300.0));
        // Only the first Exif segment counts.
        let twice = [exif(&[(TURN, 3, (6, 0))]), exif(&[(TURN, 3, (3, 0)), (XR, 5, r(300)), (YR, 5, r(300))])];
        assert_eq!(ppi(&twice), Some(72.0));
        assert_eq!(facts_of(&twice).turn, 6);
        let first = [exif(&[(TURN, 3, (6, 0)), (XR, 5, r(300)), (YR, 5, r(300))]), exif(&[(TURN, 3, (3, 0))])];
        assert_eq!(ppi(&first), Some(300.0));
        // sane_ppi's upper end.
        assert_eq!(ppi(&[exif(&[(XR, 5, r(25_400_000)), (YR, 5, r(1)), (UNIT, 3, (2, 0))])]), Some(25_400_000.0));
        assert_eq!(ppi(&[exif(&[(XR, 5, r(25_400_001)), (YR, 5, r(1)), (UNIT, 3, (2, 0))])]), None);
    }

    #[test]
    fn turn_as_libvips() {
        let turn = |segs: &[Vec<u8>]| facts_of(segs).turn;
        assert_eq!(turn(&[]), 1);
        for t in 1..=8 {
            assert_eq!(turn(&[exif(&[(TURN, 3, (t, 0))])]), t as u8);
        }
        assert_eq!(turn(&[exif(&[(TURN, 3, (9, 0))])]), 1);
        assert_eq!(turn(&[exif(&[(TURN, 3, (0, 0))])]), 1);
        assert_eq!(turn(&[exif(&[(TURN, 4, (6, 0))])]), 6);
        // An Exif APP1 that does not parse still hides a later one.
        assert_eq!(turn(&[seg(0xE1, b"Exif\0\0garbage..."), exif(&[(TURN, 3, (6, 0))])]), 1);
        // No `Exif\0\0`: not read.
        let mm = b"MM\0\x2a\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x05\0\0\0\0\0\0";
        let mut with = b"Exif\0\0".to_vec();
        with.extend_from_slice(mm);
        assert_eq!(turn(&[seg(0xE1, &with)]), 5);
        let mut without = b"Exif".to_vec();
        without.extend_from_slice(mm);
        assert_eq!(turn(&[seg(0xE1, &without)]), 1);
        // A turned picture reports its upright size.
        let mut all = vec![exif(&[(TURN, 3, (6, 0))]), sof_grey(40, 30), sos1()];
        let h = read_header(&file(&all)).unwrap();
        assert_eq!(h.upright_size(), Some((30, 40)));
        all[0] = exif(&[(TURN, 3, (4, 0))]);
        assert_eq!(read_header(&file(&all)).unwrap().upright_size(), Some((40, 30)));
    }

    #[test]
    fn icc_as_libvips() {
        let parts: [&[u8]; 3] = [&[1; 164], &[2; 164], &[3; 164]];
        let whole: Vec<u8> = parts.concat();
        let profile = |order: &[u8], count: u8| {
            let segs: Vec<Vec<u8>> = order.iter().map(|&n| icc(n, count, parts[n as usize - 1])).collect();
            facts_of(&segs).icc
        };
        assert_eq!(profile(&[1, 2, 3], 3), Some(whole.clone()));
        assert_eq!(profile(&[2, 1, 3], 3), Some(whole.clone()));
        assert_eq!(profile(&[1, 3], 3), Some(parts[0].to_vec()));
        assert_eq!(profile(&[3, 1], 3), Some(parts[0].to_vec()));
        assert_eq!(profile(&[2, 3], 3), None);
        assert_eq!(profile(&[1, 2], 3), Some(parts[..2].concat()));
        assert_eq!(profile(&[1, 2, 3], 2), Some(whole.clone()));
        assert_eq!(profile(&[1, 2, 3], 0), Some(whole.clone()));
        assert_eq!(profile(&[1], 1), Some(parts[0].to_vec()));
        assert_eq!(profile(&[2], 3), None);
        // A later chunk with the same number replaces the earlier one.
        assert_eq!(facts_of(&[icc(1, 1, b"AAAA"), icc(1, 1, b"BBBB")]).icc, Some(b"BBBB".to_vec()));
        // Chunk 0 is ignored; 1..=100 are read, 101 is not.
        assert_eq!(facts_of(&[icc(0, 1, b"zz"), icc(1, 1, b"Q")]).icc, Some(b"Q".to_vec()));
        let many: Vec<Vec<u8>> = (1..=101u8).map(|n| icc(n, 101, &[n; 3])).collect();
        assert_eq!(facts_of(&many).icc.unwrap().len(), 300);
        // An empty chunk does not count, so nothing joins after it.
        assert_eq!(facts_of(&[icc(1, 3, b""), icc(2, 3, b"x")]).icc, None);
        // `ICC_PROFILE` then any byte; lower case is not a profile.
        let mut odd = b"ICC_PROFILEX\x01\x01".to_vec();
        odd.extend_from_slice(b"QQQQ");
        assert_eq!(facts_of(&[seg(0xE2, &odd)]).icc, Some(b"QQQQ".to_vec()));
        let mut lower = b"icc_profile\0\x01\x01".to_vec();
        lower.extend_from_slice(b"QQQQ");
        assert_eq!(facts_of(&[seg(0xE2, &lower)]).icc, None);
    }

    #[test]
    fn adobe_transform() {
        let adobe = |t: u8| seg(0xEE, &[b'A', b'd', b'o', b'b', b'e', 0, 100, 0, 0, 0, 0, t]);
        assert_eq!(facts_of(&[]).adobe_transform, None);
        assert_eq!(facts_of(&[adobe(0)]).adobe_transform, Some(0));
        assert_eq!(facts_of(&[adobe(1)]).adobe_transform, Some(1));
        assert_eq!(facts_of(&[seg(0xEE, b"Adobe\0\x64\0\0\0\0")]).adobe_transform, None);
    }

    #[test]
    fn subsampling_names() {
        assert_eq!(subsampling_name(&[(1, 1)], 1, 1), "444");
        assert_eq!(subsampling_name(&[(1, 1), (1, 1), (1, 1)], 1, 1), "444");
        assert_eq!(subsampling_name(&[(2, 1), (1, 1), (1, 1)], 2, 1), "422");
        assert_eq!(subsampling_name(&[(2, 2), (1, 1), (1, 1)], 2, 2), "420");
        assert_eq!(subsampling_name(&[(1, 2), (1, 1), (1, 1)], 1, 2), "440");
        assert_eq!(subsampling_name(&[(4, 1), (1, 1), (1, 1)], 4, 1), "411");
        assert_eq!(subsampling_name(&[(2, 2), (1, 1), (2, 1)], 2, 2), "other");
        assert_eq!(subsampling_name(&[(1, 1), (2, 2), (2, 2)], 2, 2), "other");
        assert_eq!(subsampling_name(&[(4, 4), (1, 1), (1, 1)], 4, 4), "other");
    }
}
