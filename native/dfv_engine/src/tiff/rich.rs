//! A TIFF for the rich road (`rich::read`): a page with its opacity and all
//! its bits. What its tags say, which reader takes it, how its strips
//! and tiles are decoded, and whether it has to be brightened are the plain
//! road's (`super`); a page this reader leaves gives None, and so does a
//! damaged one.
//!
//! What comes of each kind of page (always RGB or RGBA; grey is R = G = B):
//! - 8 bits or fewer with opacity: 8 bits; without: None. 9 to 16 bits: 16;
//! - floats of any size: as they are stored, for a target that takes them
//!   (`floats`). Else as they are when the plain road takes 0 to 1 as they
//!   are, or on the scale it shows them on; brighter than white stays;
//! - wider whole numbers: 16 bits, when their white is one the plain road
//!   knows (255, 65535, the type's own, ...); any other is brightening;
//! - what `tone::tiff_stretch` puts a curve on is brightened: None. Where there
//!   is opacity it is asked of the pixels that can be seen, unless all of them
//!   say that the floats are shown as they are (`scale::as_is`);
//! - a palette whose colours have more than 8 bits: 16;
//! - opacity that the colours were multiplied by (ExtraSamples 1) is undone,
//!   before the scale where black isn't 0, as on the plain road;
//!   extra samples nobody explains (0) are left out, as on the plain road;
//! - MinIsWhite turns the colours over, not the opacity;
//! - CIELab as the plain road has it (`lab.rs`): as many bits as its samples;
//! - inks, YCbCr and JPEG pieces: None.
//!
//! A strip whose pixels are no larger than the picture's is decoded in its own
//! rows of the picture, and widened there: nothing is held twice.

use std::fs::File;
use std::path::Path;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use super::ifd::{list, FileSource, Ifd, Numbers};
use super::lab::Lab;
use super::samples::{self, Dtype, Num};
use super::scale::{as_is, Scale};
use super::strips::{self, Codec};
use super::tone::{self, Measured, Stretch};
use super::{cannot_hold, contiguous, data_end, facts, jpeg, lzw, piece_road_of, predictor, read_page, sample_step, spec_for, Page, PageError, PieceData, PieceRoad, Pieces, Reads, Told};
use crate::budget::Budget;
use crate::error::{Error, ErrorKind};
use crate::first_look::{open_failed, read_failed};
use crate::mapped::{self, Mapped};
use crate::messages;
use crate::rich::read::{blank, places};
use crate::rich::{More, Picture, Samples};
use crate::sniff::Kind;
use crate::store::Header;
use crate::work::{run_tasks, stopping, workers_for_in};
use crate::WORK_SHARE;

/// Bytes of the picture a worker makes at least.
const WORKER_BYTES: usize = 1 << 20;
/// Bytes a stored run of plain samples is read in, a strip is inflated in, and
/// rows are finished in, between two looks at `cancel`.
const STEP: usize = 1 << 20;
/// The workers' own buffers take a tenth of the picture together, or this.
const WORK_BYTES: u64 = 12 << 20;
/// Bytes of a sample that a worker puts by before they go to the others'.
const TAKEN: usize = 64 << 10;
/// Rows put in a turned picture at a time.
const TURNED: usize = 16;

/// What `read` gives of the page, as its tags say.
pub(super) fn more(src: &FileSource, ifd: &Ifd, p: &Page) -> Option<More> {
    let conv = Conv::of(src, ifd, p, true)?.ok()?;
    let spp = if p.planar == 2 { 1 } else { conv.spp };
    let read = p.odd.is_none() && p.imagedepth == 1 && spec_for(p, conv.dt, p.bits?, spp).is_ok();
    // (Whole numbers that say nothing of their white: `known`.)
    let bits = if conv.ink.is_none() { 16 } else { conv.bits() };
    read.then_some(More { alpha: conv.alpha.is_some(), bits, brightened: false, measured: None })
}

/// The same once the plain road knows how it shows the page's numbers (`s`,
/// handed back, or how its profile says).
pub(super) fn known(header: &mut Header, s: Stretch, dt: Dtype) -> Stretch {
    let s = tone::as_told(s, dt, header.alpha, header.icc.as_deref());
    if let Some(m) = &mut header.more {
        m.measured = Some(dt.num == Num::F && scaled(s));
        match Ink::wide(s, dt, m.alpha) {
            Some(Ink::Whole { eight, .. }) => m.bits = if eight { 8 } else { 16 },
            Some(_) => {}
            None if m.alpha || dt.num == Num::F => m.brightened = true,
            None => header.more = None,
        }
    }
    s
}

/// Whether the plain road shows floats not as they are.
fn scaled(s: Stretch) -> bool {
    (s.lo, s.hi, s.c0, s.m) != (0.0, 1.0, 0.0, 0.5)
}

/// The scale that the plain road shows a picture's floats on, if they aren't
/// shown as they are: its question, to the numbers as they were read (its colours
/// aren't multiplied by its opacity any more). `icc`: its profile. (So a header
/// that can't say `More::measured` is answered.)
pub(crate) fn measured(picture: &Picture, icc: Option<&[u8]>, workers: usize) -> Result<Option<Stretch>, Error> {
    let Samples::F32(v) = &picture.samples else { return Ok(None) };
    let (w, c, step) = (picture.width as usize, picture.channels(), sample_step(picture.height.into(), picture.width.into(), 3));
    let pixels = v.chunks_exact(w * c).step_by(step).flat_map(|row| row.chunks_exact(c).step_by(step));
    let sample = Vec::from_iter(pixels.flatten().map(|&v| v as f64));
    let dt = Dtype { num: Num::F, size: 4 };
    let scale = Scale { dt, colours: 3, alpha: picture.alpha.then_some(3), premultiplied: false };
    Ok(Some(tone::as_told(scale.stretch(&sample, workers)?, dt, picture.alpha, icc)).filter(|&s| scaled(s)))
}

/// As `rich::read`, of page `page` (from 0). A damaged file is the Damaged
/// error, or None.
pub(crate) fn read(path: &Path, page: u32, floats: bool, budget: Budget, cancel: &AtomicI32) -> Result<Option<Picture>, Error> {
    let file = Header::new(path, Kind::Tiff).file;
    let fh = File::open(&file).map_err(|e| open_failed(&e, &file))?;
    let size = fh.metadata().map_err(|e| open_failed(&e, &file))?.len();
    let src = FileSource { file: fh, size };
    let io = |e: std::io::Error| match e.kind() {
        std::io::ErrorKind::OutOfMemory => no_room(),
        _ => read_failed(&e, &file).unwrap_or_else(|| Error::damaged(e.to_string())),
    };
    let (ifd, p, _) = match stopping(cancel, || read_page(&src, page, Duration::ZERO)) {
        Ok(page) => page,
        Err(PageError::Io(e)) if e.kind() == std::io::ErrorKind::Interrupted => return Err(Error::cancelled()),
        Err(PageError::Io(e)) => return Err(io(e)),
        Err(_) => return Ok(None),
    };
    let (w, h) = (p.width as u32, p.height as u32);
    if w == 0 || h == 0 || (w as u64, h as u64) != (p.width, p.height) || p.odd.is_some() || p.imagedepth != 1 || data_end(&p) > size as u128 || (p.compression != 1 && cannot_hold(&p, size)) {
        return Ok(None);
    }
    let Some(conv) = Conv::of(&src, &ifd, &p, floats) else { return Ok(None) };
    let mut conv = conv.map_err(io)?;
    let (dt, channels, alpha) = (conv.dt, conv.channels(), conv.alpha.is_some());
    let apart = p.planar == 2 && p.spp > 1;
    let planes = if apart { conv.spp } else { 1 };
    let Ok(spec) = spec_for(&p, dt, p.bits.unwrap_or(0), if apart { 1 } else { conv.spp }) else { return Ok(None) };

    // The strips or tiles.
    let (seg_h, piece_w) = if p.tiled() { (p.tilelength, p.tilewidth) } else { (p.rowsperstrip.min(p.height), p.width) };
    if seg_h == 0 || seg_h > u32::MAX as u64 || piece_w > u32::MAX as u64 {
        return Ok(None);
    }
    let across = p.width.div_ceil(piece_w);
    let per_plane = p.height.div_ceil(seg_h) * across;
    let listed = p.offsets.len().min(p.counts.len());
    if (listed as u64) < per_plane * planes as u64 {
        return Ok(None);
    }
    let run = spec.codec == Codec::None && !p.tiled() && !spec.reverse && contiguous(&p);
    let mean = p.counts[..listed].iter().sum::<u64>() / listed as u64;
    let data = match piece_road_of(&file, size, budget.ram, mean, listed) {
        road if run || road == PieceRoad::Read => PieceData::Reads(Reads::new(&file, size)?),
        road => {
            let m = std::sync::Arc::new(Mapped::open_all(&file, budget.ram, "TIFF")?);
            if road == PieceRoad::Release { PieceData::Released(m) } else { PieceData::Mapped(m) }
        }
    };
    let turn = facts(&p).turn as u8;
    let mut pieces = Pieces { data, offsets: p.offsets, counts: p.counts, width: w, height: h, seg_h: seg_h as u32, piece_w: piece_w as u32, across: across as u32, tiled: p.tilewidth > 0, spec, told: Told::default() };
    pieces.dictionaries(budget, (channels * dt.size.min(4)) as u64)?;
    let dictionary = match spec.codec {
        Codec::Lzma => pieces.spec.lzma.each,
        Codec::Picture(of) => of.memory(),
        _ => 0,
    };
    // (Tasks for several pieces are on the pool's threads: none may wait there for others of it.)
    let each = if per_plane == 1 { budget.workers.max(1) } else { 1 };
    let mut page = Reader { cooked: spec.packed() || spec.reverse, pieces, planes, per_plane: per_plane as usize, cancel, direct: false, dictionary, each };

    let made = |bits: u8| w as u64 * h as u64 * channels as u64 * bits as u64 / 8;
    let direct = |bits: u8| turn == 1 && p.tilewidth == 0 && planes == 1 && conv.spp * dt.size <= channels * bits as usize / 8;
    let make = |page: &Reader, bits: u8| -> Result<(Picture, Target), Error> {
        let mut picture = blank(Kind::Tiff, turn, (w, h), alpha, bits, page.task_bytes(planes, direct(bits)), budget)?;
        let (first, step, stride) = places(turn, w, h);
        let at = match &mut picture.samples {
            Samples::U8(s) => s.as_mut_ptr(),
            Samples::U16(s) => s.as_mut_ptr() as *mut u8,
            Samples::F32(s) => s.as_mut_ptr() as *mut u8,
        };
        Ok((picture, Target { at, first: first as isize, step, stride, px: channels * bits as usize / 8 }))
    };

    // Numbers that say nothing of their white: the plain road's sample does.
    // Floats that have to be unpacked for it are unpacked in the picture, and
    // stay; one there is no room for may be the plain road's all the same.
    let (mut early, mut ready) = (None, Vec::new());
    if conv.ink.is_none() {
        let grid = run || turn != 1 || planes > 1 || seg_h > 4096;
        if run && !page.cut(1)? {
            return Ok(None);
        }
        if dt.num == Num::F && spec.codec != Codec::None && direct(32) {
            early = make(&page, 32).ok();
        }
        let mut sample = page.sample(&conv, grid, early.as_ref().map(|e| &e.1), made(32), budget)?;
        let ask = |sample: &Picked| tone::stretch_of(sample, dt, workers_for_in(sample.parts(), 2, budget.workers), cancel);
        let mut shown = ask(&sample)?;
        if alpha && !as_is(shown, dt) {
            sample.seen = true;
            if sample.any() {
                shown = ask(&sample)?;
            }
        }
        conv.ink = Ink::wide(tone::as_told(shown, dt, alpha, p.icc.as_deref()), dt, alpha);
        if conv.ink.is_none() {
            return Ok(None);
        }
        if early.is_some() {
            ready = sample.few;
        }
    }
    if run && !page.cut(STEP as u64)? {
        return Ok(None);
    }
    let bits = conv.bits();
    page.direct = direct(bits);
    let (picture, to) = early.map_or_else(|| make(&page, bits), Ok)?;
    let workers = page.workers(page.task_bytes(planes, page.direct), made(bits), budget);
    let rooms = Mutex::new(Vec::new());
    let done = run_tasks(page.per_plane, workers, cancel, |j| {
        let mut room: Room = rooms.lock().unwrap_or_else(|p| p.into_inner()).pop().unwrap_or_default();
        page.piece(j, &conv, &mut room, &to, ready.binary_search(&j).is_ok())?;
        rooms.lock().unwrap_or_else(|p| p.into_inner()).push(room);
        Ok(())
    });
    if let (Err(e), PieceData::Mapped(file) | PieceData::Released(file)) = (&done, page.pieces.data) {
        if e.kind == ErrorKind::Cancelled {
            mapped::given_back(file);
        }
    }
    picture.once(done).map(Some)
}

// -- What the samples become ---------------------------------------------------------------

/// The pixels of a page, and what is made of them.
struct Conv {
    /// Samples a pixel (planes stored apart: those that are used).
    spp: usize,
    grey: bool,
    alpha: Option<usize>,
    premultiplied: bool,
    dt: Dtype,
    /// None: `Ink::wide` is to say.
    ink: Option<Ink>,
}

/// How a colour sample becomes the picture's (and an opacity, but for `flip`).
enum Ink {
    /// 1 to 8 bits: 8.
    Byte { flip: u8, most: u8 },
    /// 9 to 16 bits: 16.
    Short { flip: u16, most: u16 },
    /// Wider or signed whole numbers, `lo` black and `hi` white: 8 or 16 bits.
    Whole { lo: f64, hi: f64, eight: bool },
    Float { lo: f64, hi: f64 },
    /// Colours by number.
    Map(Vec<[u16; 3]>),
    Lab(Lab),
}

impl Ink {
    /// For floats and wide whole numbers the plain road shows by `s`; None
    /// when that brightens them, or they have no more than 8 bits.
    fn wide(s: Stretch, dt: Dtype, alpha: bool) -> Option<Ink> {
        if (s.c0, s.m) != (0.0, 0.5) {
            return None;
        }
        let (lo, hi) = (s.lo, s.hi);
        if dt.num == Num::F {
            return Some(Ink::Float { lo, hi });
        }
        let (least, most) = dt.int_range();
        let known = (lo == 0.0 && (tone::WHITES.contains(&hi) || hi == most)) || (lo, hi) == (least, most);
        let eight = dt.size == 1 || hi == 255.0;
        (known && (alpha || !eight)).then_some(Ink::Whole { lo, hi, eight })
    }
}

impl Conv {
    /// The page's; None when it has no more than the plain road carries, or is
    /// not for this reader.
    fn of(src: &FileSource, ifd: &Ifd, p: &Page, floats: bool) -> Option<std::io::Result<Conv>> {
        let f = facts(p);
        let (dt, bits) = (f.dtype?, p.bits?);
        if p.spp < f.colours || !matches!(p.photometric, 0..=3 | 8..=10) || !(dt.uif() || dt.num == Num::Bool) {
            return None;
        }
        let alpha = f.alpha.filter(|&a| a < p.spp && p.photometric != 3).map(|a| a as usize);
        let most = ((1u64 << bits.min(16)) - 1) as u16;
        let flip = if p.photometric == 0 { most } else { 0 };
        let used = if p.planar == 2 { alpha.map_or(f.colours as usize, |a| a + 1) } else { p.spp as usize };
        let ink = match (p.photometric, dt.num, dt.size) {
            (3, Num::U | Num::Bool, 1 | 2) if p.spp == 1 => match deep_map(src, ifd, 1 << bits)? {
                Ok(map) => Some(Ink::Map(map)),
                Err(e) => return Some(Err(e)),
            },
            (3, ..) => return None,
            (8..=10, ..) => match Lab::of(src, ifd, p, dt) {
                Ok(Some(lab)) if alpha.is_some() || lab.bits() > 8 => Some(Ink::Lab(lab.of_samples(used))),
                Ok(_) => return None,
                Err(e) => return Some(Err(e)),
            },
            (_, Num::U | Num::Bool, 1) => {
                alpha?;
                Some(Ink::Byte { flip: flip as u8, most: most as u8 })
            }
            (_, Num::U, 2) => Some(Ink::Short { flip, most }),
            (0, ..) => return None,
            (_, Num::F, _) if floats => Some(Ink::Float { lo: 0.0, hi: 1.0 }),
            _ => None,
        };
        Some(Ok(Conv { spp: used, grey: f.colours == 1, alpha, premultiplied: f.premultiplied, dt, ink }))
    }

    fn channels(&self) -> usize {
        3 + self.alpha.is_some() as usize
    }

    fn bits(&self) -> u8 {
        match self.ink {
            Some(Ink::Byte { .. } | Ink::Whole { eight: true, .. }) => 8,
            Some(Ink::Short { .. } | Ink::Whole { .. } | Ink::Map(_)) => 16,
            Some(Ink::Lab(ref lab)) => lab.bits(),
            Some(Ink::Float { .. }) | None => 32,
        }
    }

    /// The samples are the picture's as they are.
    fn same(&self) -> bool {
        let ink = match self.ink {
            Some(Ink::Byte { flip: 0, most: u8::MAX } | Ink::Short { flip: 0, most: u16::MAX }) => true,
            Some(Ink::Float { lo: 0.0, hi: 1.0 }) => self.dt.size == 4,
            _ => false,
        };
        ink && !self.grey && self.spp == self.channels() && (self.alpha.is_none() || (self.alpha == Some(3) && !self.premultiplied))
    }

    /// Some pixels, the samples of each together in the machine's byte order.
    fn row(&self, src: &[u8], dst: &mut [u8]) {
        let dt = self.dt;
        match (self.ink.as_ref(), dt.size) {
            (Some(&Ink::Byte { flip, most }), _) => {
                let on = |v: u8| (v.min(most) as u32 * 255 / most as u32) as u8;
                self.pixels(src, dst, |[v]: [u8; 1]| on(v ^ flip), |[v]| on(v));
            }
            (Some(&Ink::Short { flip, most: u16::MAX }), _) => self.pixels(src, dst, |v| u16::from_le_bytes(v) ^ flip, u16::from_le_bytes),
            (Some(&Ink::Short { flip, most }), _) => {
                let on = |v: u16| ((v.min(most) as u32 * 65535 + most as u32 / 2) / most as u32) as u16;
                self.pixels(src, dst, |v| on(u16::from_le_bytes(v) ^ flip), |v| on(u16::from_le_bytes(v)));
            }
            (Some(Ink::Map(map)), 1) => map_row(src, dst, |s| map[s[0] as usize], 1),
            (Some(Ink::Map(map)), _) => map_row(src, dst, |s| map[u16::from_le_bytes([s[0], s[1]]) as usize], 2),
            (Some(&Ink::Whole { lo, hi, eight }), 1) => self.whole::<1>(src, dst, lo, hi, eight),
            (Some(&Ink::Whole { lo, hi, eight }), 2) => self.whole::<2>(src, dst, lo, hi, eight),
            (Some(&Ink::Whole { lo, hi, eight }), 4) => self.whole::<4>(src, dst, lo, hi, eight),
            (Some(&Ink::Whole { lo, hi, eight }), _) => self.whole::<8>(src, dst, lo, hi, eight),
            (Some(&Ink::Float { lo, hi }), 2) => self.floats(src, dst, lo, hi, |v| half(u16::from_le_bytes(v))),
            (Some(&Ink::Float { lo, hi }), 4) => self.floats(src, dst, lo, hi, f32::from_le_bytes),
            (Some(&Ink::Float { lo, hi }), _) if self.apart(lo) => self.divided::<8, f32>(src, dst, |v| ((v - lo) / (hi - lo)) as f32, |v| v as f32),
            (Some(&Ink::Float { lo, hi }), _) => {
                self.pixels(src, dst, |v| ((f64::from_le_bytes(v) - lo) / (hi - lo)) as f32, |v| f64::from_le_bytes(v) as f32)
            }
            (Some(Ink::Lab(lab)), _) => lab.deep(src, dst),
            (None, _) => {}
        }
    }

    fn floats<const S: usize>(&self, src: &[u8], dst: &mut [u8], lo: f64, hi: f64, value: impl Fn([u8; S]) -> f32) {
        if (lo, hi) == (0.0, 1.0) {
            return self.pixels(src, dst, &value, &value);
        }
        if self.apart(lo) {
            return self.divided::<S, f32>(src, dst, |v| ((v - lo) / (hi - lo)) as f32, |v| v as f32);
        }
        let (lo, span) = (lo as f32, (hi - lo) as f32);
        self.pixels(src, dst, |v| (value(v) - lo) / span, &value);
    }

    fn whole<const S: usize>(&self, src: &[u8], dst: &mut [u8], lo: f64, hi: f64, eight: bool) {
        // An opacity's white is the type's (`samples::General::cover`).
        let (dt, top) = (self.dt, self.dt.int_range().1);
        if self.apart(lo) {
            return if eight {
                self.divided::<S, u8>(src, dst, |v| ((v - lo) / (hi - lo) * 255.0 + 0.5) as u8, |v| (v * 255.0 + 0.5) as u8)
            } else {
                self.divided::<S, u16>(src, dst, |v| ((v - lo) / (hi - lo) * 65535.0 + 0.5) as u16, |v| (v * 65535.0 + 0.5) as u16)
            };
        }
        let (ink, cover) = (move |v: [u8; S]| (samples::value(dt, &v) - lo) / (hi - lo), move |v: [u8; S]| samples::value(dt, &v) / top);
        if eight {
            self.pixels(src, dst, |v| (ink(v) * 255.0 + 0.5) as u8, |v| (cover(v) * 255.0 + 0.5) as u8);
        } else {
            self.pixels(src, dst, |v| (ink(v) * 65535.0 + 0.5) as u16, |v| (cover(v) * 65535.0 + 0.5) as u16);
        }
    }

    /// Whether the opacity has to be undone before the scale: it was multiplied into
    /// the numbers as they are, and their black, `lo`, isn't 0 (`samples::General::row`).
    fn apart(&self, lo: f64) -> bool {
        self.premultiplied && self.alpha.is_some() && lo != 0.0
    }

    /// `pixels` for those (`apart`): `ink` gets a colour as it was before the opacity
    /// was multiplied in, `cover` the opacity, 1 for all of it. Nothing where that is 0.
    fn divided<const S: usize, T: Sample>(&self, src: &[u8], dst: &mut [u8], ink: impl Fn(f64) -> T, cover: impl Fn(f64) -> T) {
        let (dt, alpha) = (self.dt, self.alpha.unwrap_or(0));
        let top = if dt.num == Num::F { 1.0 } else { dt.int_range().1 };
        for (s, d) in src.chunks_exact(self.spp * S).zip(dst.chunks_exact_mut(self.channels() * T::SIZE)) {
            let value = |k: usize| samples::value(dt, &s[k * S..][..S]);
            let a = value(alpha) / top;
            for (k, d) in d.chunks_exact_mut(T::SIZE).enumerate() {
                match k {
                    3 => cover(a).put(d),
                    _ if a > 0.0 => ink(value(if self.grey { 0 } else { k }) / a).put(d),
                    _ => T::ZERO.put(d),
                }
            }
        }
    }

    fn pixels<const S: usize, T: Sample>(&self, src: &[u8], dst: &mut [u8], ink: impl Fn([u8; S]) -> T, cover: impl Fn([u8; S]) -> T) {
        let (px, out) = (self.spp * S, self.channels() * T::SIZE);
        let at = |s: &[u8], k: usize| -> [u8; S] { s[k * S..][..S].try_into().expect("a sample") };
        let colours = |s: &[u8]| if self.grey { [ink(at(s, 0)); 3] } else { [ink(at(s, 0)), ink(at(s, 1)), ink(at(s, 2))] };
        let put = |c: [T; 3], d: &mut [u8]| c.iter().zip(d.chunks_exact_mut(T::SIZE)).for_each(|(v, d)| v.put(d));
        let pixels = src.chunks_exact(px).zip(dst.chunks_exact_mut(out));
        match self.alpha {
            None => pixels.for_each(|(s, d)| put(colours(s), d)),
            Some(a) => pixels.for_each(|(s, d)| {
                let (mut c, a) = (colours(s), cover(at(s, a)));
                if self.premultiplied {
                    c = c.map(|v| v.undo(a));
                }
                put(c, d);
                a.put(&mut d[3 * T::SIZE..]);
            }),
        }
    }
}

/// The page's colour map, `n` colours, when some of them have more than 8 bits:
/// writers make 16 of 8 by v * 257 or v * 256, or leave them as they are.
fn deep_map(src: &FileSource, ifd: &Ifd, n: usize) -> Option<std::io::Result<Vec<[u16; 3]>>> {
    let v = match ifd.numbers(src, 320) {
        Ok(Numbers::Whole(v)) => v,
        Err(e) => return Some(Err(e)),
        _ => return None,
    };
    let deep = v.iter().any(|&v| v > 255 && v & 255 != 0 && v % 257 != 0);
    (deep && v.len() == 3 * n).then(|| list((0..n).map(|i| [v[i] as u16, v[n + i] as u16, v[2 * n + i] as u16])))
}

fn map_row(src: &[u8], dst: &mut [u8], colour: impl Fn(&[u8]) -> [u16; 3], size: usize) {
    for (s, d) in src.chunks_exact(size).zip(dst.chunks_exact_mut(6)) {
        colour(s).iter().zip(d.chunks_exact_mut(2)).for_each(|(v, d)| v.put(d));
    }
}

/// A sample of the picture.
trait Sample: Copy {
    const SIZE: usize;
    const ZERO: Self;
    fn put(&self, to: &mut [u8]);
    /// A colour that was multiplied by the opacity `a`, before that.
    fn undo(self, a: Self) -> Self;
}

impl Sample for u8 {
    const SIZE: usize = 1;
    const ZERO: u8 = 0;
    fn put(&self, to: &mut [u8]) {
        to[0] = *self;
    }
    fn undo(self, a: u8) -> u8 {
        ((self.min(a) as u32 * 255 + a as u32 / 2) / a.max(1) as u32) as u8
    }
}

impl Sample for u16 {
    const SIZE: usize = 2;
    const ZERO: u16 = 0;
    fn put(&self, to: &mut [u8]) {
        to.copy_from_slice(&self.to_le_bytes());
    }
    fn undo(self, a: u16) -> u16 {
        ((self.min(a) as u32 * 65535 + a as u32 / 2) / a.max(1) as u32) as u16
    }
}

impl Sample for f32 {
    const SIZE: usize = 4;
    const ZERO: f32 = 0.0;
    fn put(&self, to: &mut [u8]) {
        to.copy_from_slice(&self.to_le_bytes());
    }
    fn undo(self, a: f32) -> f32 {
        if a > 0.0 { self / a } else { 0.0 }
    }
}

/// `samples::half`, without a branch.
#[inline]
fn half(h: u16) -> f32 {
    let v = f32::from_bits((h as u32 & 0x7fff) << 13) * f32::from_bits(0x7780_0000); // 2^112: the exponents' difference
    let more = if h & 0x7c00 == 0x7c00 { 0x7f80_0000 } else { 0 }; // infinite, or no number
    f32::from_bits(v.to_bits() | more | (h as u32 & 0x8000) << 16)
}

// -- The pieces ------------------------------------------------------------------------------

/// The page's strips or tiles, and how they are read.
struct Reader<'a> {
    pieces: Pieces,
    /// Planes stored apart, one after another in the lists: those used. Or 1.
    planes: usize,
    /// Pieces in each.
    per_plane: usize,
    /// `Spec::decode` gives finished samples; else `finish` does.
    cooked: bool,
    /// A strip is decoded in its rows of the picture.
    direct: bool,
    /// Bytes that an LZMA decoder takes for itself, or a picture's (`inside.rs`).
    dictionary: u64,
    /// Threads for a picture.
    each: usize,
    cancel: &'a AtomicI32,
}

/// A task's buffers, kept for its next piece.
#[derive(Default)]
struct Room {
    read: Vec<u8>,
    scratch: Vec<u8>,
    piece: Vec<u8>,
    line: Vec<u8>,
    turned: Vec<u8>,
}

/// The first `n` bytes of `v`, which grows to that.
fn sized(v: &mut Vec<u8>, n: usize) -> Result<&mut [u8], Error> {
    if v.len() < n {
        v.try_reserve_exact(n - v.len()).map_err(|_| no_room())?;
        v.resize(n, 0);
    }
    Ok(&mut v[..n])
}

fn no_room() -> Error {
    Error::memory(messages::NO_MEMORY_TO_READ)
}

impl Reader<'_> {
    /// The samples lie in one run: strips of about `bytes` bytes of it (but
    /// not more than some thousands). False when the file ends before it does.
    fn cut(&mut self, bytes: u64) -> Result<bool, Error> {
        let p = &mut self.pieces;
        let (h, row) = (p.height as u64, p.spec.samples_len(1, p.width as usize) as u64);
        let rows = (bytes / row).max(h / 8192).clamp(1, h);
        let start = p.offsets[0];
        if start as u128 + row as u128 * h as u128 * self.planes as u128 > p.data.size() as u128 {
            return Ok(false);
        }
        self.per_plane = h.div_ceil(rows) as usize;
        for list in [&mut p.offsets, &mut p.counts] {
            list.clear();
            list.try_reserve_exact(self.per_plane * self.planes).map_err(|_| no_room())?;
        }
        for (k, y) in (0..self.planes as u64).flat_map(|k| (0..h).step_by(rows as usize).map(move |y| (k, y))) {
            p.offsets.push(start + (k * h + y) * row);
            p.counts.push(rows.min(h - y) * row);
        }
        p.seg_h = rows as u32;
        Ok(true)
    }

    /// What a task holds of its own for a piece of `planes` planes.
    fn task_bytes(&self, planes: usize, direct: bool) -> u64 {
        let p = &self.pieces;
        let each = [p.piece_w as u64, p.spec.spp as u64, p.spec.dtype.size as u64].iter().fold(p.seg_h as u64, |a, &b| a.saturating_mul(b));
        let piece = if direct { 0 } else { each.saturating_mul(planes as u64) };
        let steps = if p.spec.packed() { each } else { 0 };
        let bytes = if p.spec.codec != Codec::None && (p.spec.reverse || matches!(p.data, PieceData::Reads(_))) { p.counts.iter().copied().max().unwrap_or(0).min(p.data.size()) } else { 0 };
        [steps, bytes, self.dictionary].iter().fold(piece, |a, &b| a.saturating_add(b))
    }

    /// Workers for a picture of `made` bytes, `own` of their own each.
    fn workers(&self, own: u64, made: u64, budget: Budget) -> usize {
        let spare = (budget.ram as f64 - made as f64).max(0.0) * WORK_SHARE;
        let room = (made / 10).max(WORK_BYTES).min(spare as u64);
        workers_for_in(made as usize, WORKER_BYTES, budget.workers).min((room / own.max(1)).max(1).min(usize::MAX as u64) as usize)
    }

    /// Piece `j` of the first `planes` planes into `out`, one after another.
    fn unpack(&self, j: usize, planes: usize, read: &mut Vec<u8>, scratch: &mut Vec<u8>, out: &mut [u8]) -> Result<(), Error> {
        let (p, spec) = (&self.pieces, &self.pieces.spec);
        let (_, _, rows, cols) = p.shape(j);
        let stop = || self.cancel.load(Ordering::Relaxed) != 0;
        for (k, out) in out.chunks_exact_mut(spec.samples_len(rows, cols)).enumerate().take(planes) {
            let i = k * self.per_plane + j;
            if (p.offsets[i], p.counts[i]) == (0, 0) {
                out.fill(0); // (left out of the file: nothing is there)
                continue;
            }
            let want = out.len();
            let got = match &p.data {
                PieceData::Reads(file) if spec.codec == Codec::None && !self.cooked => {
                    let n = want.min(p.counts[i].try_into().unwrap_or(want));
                    file.read_exact_at(p.offsets[i], &mut out[..n])?;
                    Ok((n, want))
                }
                _ => {
                    let data = p.bytes(i, read)?;
                    let codec = |data: &[u8], out: &mut [u8]| match spec.codec {
                        Codec::Lzw => lzw::decode_until(data, out, stop).map_err(|e| e.to_string()),
                        Codec::Deflate => strips::inflate_until(data, out, STEP, stop),
                        Codec::PackBits => strips::packbits_until(data, out, stop),
                        Codec::Zstd => strips::zstd_until(data, out, stop),
                        Codec::Lzma => strips::lzma_until(data, out, spec.lzma, STEP / 4, stop),
                        _ => spec.codec_decode(data, (rows, cols), out, &mut None, self.cancel, self.each),
                    };
                    if self.cooked { spec.decode_by(data, rows, cols, scratch, out, codec) } else { codec(data, out).map(|n| (n, want)) }
                }
            };
            p.done(i);
            match got {
                _ if stop() => return Err(Error::cancelled()),
                Ok((got, want)) if got >= want => {}
                Ok((got, want)) => return Err(Error::damaged(format!("piece {i} decodes to {got} of its {want} bytes"))),
                Err(words) if words == jpeg::NO_ROOM => return Err(no_room()),
                Err(words) => return Err(Error::damaged(words)),
            }
        }
        Ok(())
    }

    /// A row of a piece's plane as `unpack` leaves it: its byte order and predictor.
    fn finish(&self, row: &mut [u8], line: &mut Vec<u8>) -> Result<(), Error> {
        let (spec, cols) = (&self.pieces.spec, self.pieces.piece_w as usize);
        if self.cooked {
            return Ok(());
        }
        if spec.predictor == 3 {
            let line = sized(line, row.len())?;
            line.copy_from_slice(row);
            samples::unpredict_float(line, row, 1, cols, spec.spp, spec.dtype.size);
            return Ok(());
        }
        if !spec.little {
            samples::swap(row, spec.dtype.size);
        }
        if spec.predictor == 2 {
            predictor::undo(row, 1, cols, spec.spp, spec.dtype.size);
        }
        Ok(())
    }

    /// The rows of the picture that strip `j` becomes. Its samples go to
    /// their end: the picture's rows are made from the start on, and never
    /// reach the ones still to be read.
    #[allow(clippy::mut_from_ref)]
    fn place<'t>(&self, j: usize, to: &'t Target) -> (&'t mut [u8], usize) {
        let (y, _, rows, cols) = self.pieces.shape(j);
        // SAFETY: a strip as wide as the picture, whose rows are the task's alone.
        let rows_of = unsafe { to.pixels(y as isize, 0, rows * cols) };
        let skip = rows_of.len() - self.pieces.spec.samples_len(rows, cols);
        (rows_of, skip)
    }

    /// Row `r` of strip `j` where `place` had it unpacked.
    fn placed<'t>(&self, j: usize, r: usize, to: &'t Target) -> &'t [u8] {
        let (y, _, rows, cols) = self.pieces.shape(j);
        let row = self.pieces.spec.samples_len(1, cols);
        // SAFETY: in the strip's rows of the picture, which nobody writes to while they are measured.
        unsafe { std::slice::from_raw_parts(to.pixel(y as isize, 0).add(rows * cols * to.px - (rows - r) * row), row) }
    }

    /// The pixels that the page's scale is measured on, those the plain road
    /// takes: at every so many rows and columns of the picture (`grid`), or of
    /// up to 64 pieces. With `to` the pieces are unpacked in their places
    /// there, as `finish` leaves them.
    fn sample<'s>(&'s self, conv: &Conv, grid: bool, to: Option<&'s Target>, made: u64, budget: Budget) -> Result<Picked<'s>, Error> {
        let p = &self.pieces;
        let (w, h, size) = (p.width as usize, p.height as usize, p.spec.dtype.size);
        let colours = if conv.grey { 1 } else { 3 };
        let step = grid.then(|| sample_step(h as u64, w as u64, colours as u64));
        let few = match step {
            // (A file may list more pieces than its picture has: they have no rows.)
            None => p.few().into_iter().filter(|&j| j < self.per_plane).collect(),
            Some(step) => {
                let asked = |&j: &usize| {
                    let (y, _, rows, _) = p.shape(j);
                    (y as usize).next_multiple_of(step) < h.min(y as usize + rows)
                };
                let mut few = Vec::new();
                few.try_reserve_exact(self.per_plane).map_err(|_| no_room())?;
                few.extend((0..self.per_plane).filter(asked));
                few
            }
        };
        let mut sample = Picked { page: self, colours, alpha: conv.alpha, premultiplied: conv.premultiplied, seen: false, few, step, pixels: 0, there: to, out: Vec::new() };
        sample.pixels = match step {
            Some(step) => h.div_ceil(step) * w.div_ceil(step),
            None => sample.few.iter().map(|&j| (sample.inside(j), sample.every(j))).map(|((rows, cols), every)| (rows * cols).div_ceil(every)).sum(),
        };
        let kept = [0, 1, 2].into_iter().take(colours).chain(conv.alpha);
        let px = sample.kept() * size;
        let (own, taken) = (self.task_bytes(self.planes, to.is_some()), if to.is_some() { 0 } else { sample.pixels * px });
        let (need, share) = (own.max(tone::memory(sample.count())).saturating_add(taken as u64) as f64, budget.ram as f64 * crate::RAM_SHARE);
        if need > share {
            return Err(Error::too_big(messages::check_need("TIFF", w as u64, h as u64, need, share)));
        }
        let mut out = Vec::new();
        out.try_reserve_exact(taken).map_err(|_| no_room())?;
        let (out, rooms) = (Mutex::new(out), Mutex::new(Vec::new()));
        run_tasks(sample.few.len(), self.workers(own, made, budget), self.cancel, |n| {
            let j = sample.few[n];
            let (_, _, rows, cols) = p.shape(j);
            let mut room: Room = rooms.lock().unwrap_or_else(|p| p.into_inner()).pop().unwrap_or_default();
            let each = p.spec.samples_len(rows, cols);
            let row = each / rows;
            let Room { read, scratch, piece, line, turned: got } = &mut room;
            let piece = match to {
                Some(to) => {
                    let (rows, skip) = self.place(j, to);
                    &mut rows[skip..]
                }
                None => sized(piece, each * self.planes)?,
            };
            self.unpack(j, self.planes, read, scratch, piece)?;
            got.clear();
            for r in 0..sample.inside(j).0 {
                if r % (STEP / row).clamp(1, 64) == 0 && self.cancel.load(Ordering::Relaxed) != 0 {
                    return Err(Error::cancelled());
                }
                let columns = sample.taken(j, r);
                if to.is_none() && columns.len() == 0 {
                    continue;
                }
                for k in 0..self.planes {
                    self.finish(&mut piece[k * each + r * row..][..row], line)?;
                }
                if to.is_some() {
                    continue;
                }
                let from = got.len();
                got.try_reserve(columns.len() * px).map_err(|_| no_room())?;
                got.resize(from + columns.len() * px, 0);
                for (c, px) in columns.zip(got[from..].chunks_exact_mut(px)) {
                    for (k, s) in kept.clone().zip(px.chunks_exact_mut(size)) {
                        let at = if self.planes > 1 { k * each + r * row + c * size } else { r * row + (c * p.spec.spp + k) * size };
                        s.copy_from_slice(&piece[at..][..size]);
                    }
                }
                if got.len() >= TAKEN {
                    out.lock().unwrap_or_else(|p| p.into_inner()).append(got);
                }
            }
            out.lock().unwrap_or_else(|p| p.into_inner()).append(got);
            rooms.lock().unwrap_or_else(|p| p.into_inner()).push(room);
            Ok(())
        })?;
        sample.out = out.into_inner().unwrap_or_else(|p| p.into_inner());
        Ok(sample)
    }

    /// Piece `j` into its place in the picture, where its samples are already when it is `ready`.
    fn piece(&self, j: usize, conv: &Conv, room: &mut Room, to: &Target, ready: bool) -> Result<(), Error> {
        let p = &self.pieces;
        let (y, x, rows, cols) = p.shape(j);
        let rows_in = rows.min((p.height - y) as usize);
        let cols_in = cols.min((p.width - x) as usize);
        let each = p.spec.samples_len(rows, cols);
        let size = p.spec.dtype.size;
        let Room { read, scratch, piece, line, turned } = room;
        let (buf, skip) = if self.direct { self.place(j, to) } else { (sized(piece, each * self.planes)?, 0) };
        if !ready {
            self.unpack(j, self.planes, read, scratch, &mut buf[skip..])?;
        }
        let row = each / rows;
        let (len, out) = (cols_in * conv.spp * size, cols_in * to.px);
        let look = (STEP / row).clamp(1, 64);
        for r in 0..rows_in {
            if r % look == 0 && self.cancel.load(Ordering::Relaxed) != 0 {
                return Err(Error::cancelled());
            }
            for k in (0..self.planes).filter(|_| !ready) {
                self.finish(&mut buf[skip + k * each + r * row..][..row], line)?;
            }
            if self.direct {
                if !conv.same() {
                    let line = sized(line, len)?;
                    line.copy_from_slice(&buf[skip + r * row..][..len]);
                    conv.row(line, &mut buf[r * out..][..out]);
                }
                continue;
            }
            let src: &[u8] = if self.planes == 1 {
                &buf[r * row..][..len]
            } else {
                let line = sized(line, len)?;
                for k in 0..self.planes {
                    weave(&buf[k * each + r * row..][..cols_in * size], line, k, self.planes, size);
                }
                line
            };
            if to.step == 1 {
                // SAFETY: a piece's part of a row, which no other piece has.
                conv.row(src, unsafe { to.pixels(y as isize + r as isize, x as isize, cols_in) });
                continue;
            }
            let (n, turned) = (r % TURNED, sized(turned, TURNED * out)?);
            conv.row(src, &mut turned[n * out..][..out]);
            if n + 1 == TURNED || r + 1 == rows_in {
                // SAFETY: as above, for these rows of the piece.
                unsafe { to.turn((y as usize + r - n) as isize, x as isize, n + 1, &turned[..(n + 1) * out]) };
            }
        }
        Ok(())
    }
}

/// The pixels a page's scale is measured on (`Reader::sample`).
struct Picked<'a> {
    page: &'a Reader<'a>,
    colours: usize,
    alpha: Option<usize>,
    premultiplied: bool,
    /// Only the pixels that can be seen count (their opacity is not 0 in 8
    /// bits), and in the colours they had before it was multiplied in.
    seen: bool,
    /// The pieces they are from.
    few: Vec<usize>,
    /// At every so many rows and columns of the picture; None: as `every` says.
    step: Option<usize>,
    pixels: usize,
    /// The picture that the pieces are unpacked in. Without it the pixels are
    /// in `out`, their colours and their opacity, if they have one, together.
    there: Option<&'a Target>,
    out: Vec<u8>,
}

impl Picked<'_> {
    /// Samples of a pixel in `out`.
    fn kept(&self) -> usize {
        self.colours + self.alpha.is_some() as usize
    }

    /// Rows and columns of piece `j` that lie in the picture.
    fn inside(&self, j: usize) -> (usize, usize) {
        let p = &self.page.pieces;
        let (y, x, rows, cols) = p.shape(j);
        (rows.min((p.height - y) as usize), cols.min((p.width - x) as usize))
    }

    /// Of piece `j`'s pixels every so many-th counts, when there is no `step`.
    fn every(&self, j: usize) -> usize {
        let (rows, cols) = self.inside(j);
        (self.few.len() * rows * cols * self.colours / 2_000_000).max(1)
    }

    /// The columns of piece `j` that count in its row `r`.
    fn taken(&self, j: usize, r: usize) -> std::iter::StepBy<std::ops::Range<usize>> {
        let (y, x, ..) = self.page.pieces.shape(j);
        let (rows, cols) = self.inside(j);
        let (before, by) = match self.step {
            _ if r >= rows => return (0..0).step_by(1),
            Some(step) if (y as usize + r) % step != 0 => return (0..0).step_by(1),
            Some(step) => (x as usize, step),
            None => (r * cols, self.every(j)),
        };
        (before.next_multiple_of(by) - before..cols).step_by(by)
    }

    /// The colours of the pixels `at` in `row`, whose pixels have `spp` samples.
    fn colours_of(&self, row: &[u8], at: impl Iterator<Item = usize>, spp: usize, alpha: Option<usize>, take: &mut dyn FnMut(&[f64])) {
        let dt = self.page.pieces.spec.dtype;
        match (dt.num, dt.size) {
            (Num::F, 2) => self.each_of(row, at, spp, alpha, |v| half(u16::from_le_bytes(v)) as f64, take),
            (Num::F, 4) => self.each_of(row, at, spp, alpha, |v| f32::from_le_bytes(v) as f64, take),
            (_, 1) => self.each_of(row, at, spp, alpha, |v: [u8; 1]| samples::value(dt, &v), take),
            (_, 2) => self.each_of(row, at, spp, alpha, |v: [u8; 2]| samples::value(dt, &v), take),
            (_, 4) => self.each_of(row, at, spp, alpha, |v: [u8; 4]| samples::value(dt, &v), take),
            _ => self.each_of(row, at, spp, alpha, |v: [u8; 8]| samples::value(dt, &v), take),
        }
    }

    fn each_of<const S: usize>(&self, row: &[u8], at: impl Iterator<Item = usize>, spp: usize, alpha: Option<usize>, value: impl Fn([u8; S]) -> f64, take: &mut dyn FnMut(&[f64])) {
        let dt = self.page.pieces.spec.dtype;
        let full = if dt.num == Num::F { 1.0 } else { dt.int_range().1 };
        let value = |px: &[u8], k: usize| value(px[k * S..][..S].try_into().expect("a sample"));
        let (mut some, mut n) = ([0.0; 768], 0);
        for px in at.map(|c| &row[c * spp * S..][..spp * S]) {
            let a = match alpha.filter(|_| self.seen).map(|a| value(px, a) / full) {
                Some(a) if a >= 0.5 / 255.0 => if self.premultiplied { a } else { 1.0 },
                Some(_) => continue, // (or no number)
                None => 1.0,
            };
            if n + self.colours > some.len() {
                take(&some[..n]);
                n = 0;
            }
            (0..self.colours).for_each(|k| some[n + k] = value(px, k) / a);
            n += self.colours;
        }
        take(&some[..n]);
    }
}

impl Measured for Picked<'_> {
    fn count(&self) -> usize {
        self.pixels * self.colours
    }

    fn parts(&self) -> usize {
        self.pixels.div_ceil(tone::PART / self.colours)
    }

    fn each(&self, part: usize, take: &mut dyn FnMut(&[f64])) {
        let p = &self.page.pieces;
        let Some(to) = self.there else {
            let (n, px) = (tone::PART / self.colours, self.kept() * p.spec.dtype.size);
            let part = self.out.chunks(n * px).nth(part).unwrap_or_default();
            return self.colours_of(part, 0..part.len() / px, self.kept(), self.alpha.map(|_| self.colours), take);
        };
        let rows = self.few.len() * p.seg_h as usize;
        let each = rows.div_ceil(self.parts());
        for i in part * each..rows.min((part + 1) * each) {
            let (j, r) = (self.few[i / p.seg_h as usize], i % p.seg_h as usize);
            let at = self.taken(j, r);
            if at.len() > 0 {
                self.colours_of(self.page.placed(j, r, to), at, p.spec.spp, self.alpha, take);
            }
        }
    }
}

/// The samples of plane `k` of `planes` into their places in `line`.
fn weave(plane: &[u8], line: &mut [u8], k: usize, planes: usize, size: usize) {
    fn of<const S: usize>(plane: &[u8], line: &mut [u8], k: usize, planes: usize) {
        for (s, d) in plane.chunks_exact(S).zip(line.chunks_exact_mut(planes * S)) {
            d[k * S..][..S].copy_from_slice(s);
        }
    }
    match size {
        1 => of::<1>(plane, line, k, planes),
        2 => of::<2>(plane, line, k, planes),
        4 => of::<4>(plane, line, k, planes),
        _ => of::<8>(plane, line, k, planes),
    }
}

/// The picture to fill, and where the page's pixels go in it (`places`), in
/// pixels of `px` bytes.
struct Target {
    at: *mut u8,
    first: isize,
    step: isize,
    stride: isize,
    px: usize,
}

// SAFETY: the tasks write to different pixels (each to its piece's), and the
// picture outlives them.
unsafe impl Sync for Target {}

impl Target {
    /// # Safety
    /// The pixels lie in the page.
    unsafe fn pixel(&self, y: isize, x: isize) -> *mut u8 {
        self.at.offset((self.first + y * self.stride + x * self.step) * self.px as isize)
    }

    /// `n` pixels from (`y`, `x`) on, of a picture whose rows aren't turned.
    ///
    /// # Safety
    /// They lie in the page, and are the caller's alone.
    #[allow(clippy::mut_from_ref)]
    unsafe fn pixels(&self, y: isize, x: isize, n: usize) -> &mut [u8] {
        std::slice::from_raw_parts_mut(self.pixel(y, x), n * self.px)
    }

    /// `n` packed rows of pixels, the first at (`y`, `x`).
    ///
    /// # Safety
    /// As `pixels`.
    unsafe fn turn(&self, y: isize, x: isize, n: usize, rows: &[u8]) {
        match self.px {
            4 => self.turn_of::<4>(y, x, n, rows),
            6 => self.turn_of::<6>(y, x, n, rows),
            8 => self.turn_of::<8>(y, x, n, rows),
            12 => self.turn_of::<12>(y, x, n, rows),
            _ => self.turn_of::<16>(y, x, n, rows),
        }
    }

    unsafe fn turn_of<const P: usize>(&self, y: isize, x: isize, n: usize, rows: &[u8]) {
        let row = rows.len() / n;
        for c in 0..row / P {
            for r in 0..n {
                let s = &rows[r * row + c * P..][..P];
                std::ptr::copy_nonoverlapping(s.as_ptr(), self.pixel(y + r as isize, x + c as isize), P);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn halves() {
        for h in 0..=u16::MAX {
            let (got, want) = (half(h), samples::half(h));
            assert!(got.to_bits() == want.to_bits() || (got.is_nan() && want.is_nan()), "{h:#x}: {got} for {want}");
        }
    }
}
