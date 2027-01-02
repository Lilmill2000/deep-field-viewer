//! The rich road of a save (PHASE6_DESIGN 6.3, P6-E5): a picture that can be
//! seen through or has more than 8 bits is saved with what it has, as far as
//! the format keeps it. Every other goes the plain road, 8-bit RGB, which
//! `save` and `export` are; so does one that turns out to be damaged, has to be
//! brightened to be seen, or is too big for the memory.
//!
//! - `want` chooses, by the header alone (`Header::more`) and the format's row
//!   of `extra::TABLE`, but only for the formats of `TAKES`, whose writers are
//!   given more here. **To add one**: its key there, its writer in
//!   `Job::write_rich` if it isn't one of `extra`'s, and, if it reads as rich,
//!   its kind in `rich::read` and `Header::more`.
//! - `save` is that road: `Store::rich` reads the picture, `Job::from_rich`
//!   makes the pixels the file is to have in the order of the plain road (on
//!   white, crop or turn, colours) and has them written.
//! - `loses` is what the file won't have, said before; `Saved::lost` says it
//!   after. `keeps_line` puts it in a line.
//! - `memory` is what it takes.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::time::{Duration, Instant};

use super::anim::takes;
use super::colour_plan::Colour;
use super::extra::{self, Alpha, Colours, Keeps, Page, Pixels};
use super::follow::Source;
use super::formats::{self, SaveFormat};
use super::geometry::{axis_crop_pixels, is_level};
use super::parts::Crop;
use super::piece::{no_room, Calls};
use super::progress::{Stage, Told};
use super::tiff::Shape;
use super::{cancelled, conversion, loading_work, ms_since, png, refusal, steps, writing_work, Job, Refusal, Request, Road, Saved, Steps};
use crate::budget::Budget;
use crate::colour::{plan_deep, profile_is_srgb, profile_name, shown, ToSrgb};
use crate::error::{Error, ErrorKind};
use crate::messages;
use crate::meta::Blocks;
use crate::rich::change::{brought, by_rows, calm_unseen, crop, cut_corners, reaches_out, seen_through, tame, Mix, Row};
use crate::rich::read::upright;
use crate::rich::resize::{called, resized, turned};
use crate::rich::{Got, More, Picture, Samples};
use crate::sniff::Kind;
use crate::store::{Beside, Header, Store};
use crate::tiff::rich::measured;
use crate::tiff::tone::Stretch;

/// The formats whose writers are given transparency and more than 8 bits here,
/// as far as their rows in `extra::TABLE` say.
const TAKES: [&str; 24] = [
    "png", "tiff", "webp", "jxl", "avif", "jp2", "jxr", "tga", "qoi", "pam", "ppm", "pgm", "pfm", "gif", "ico", "exr", "hdr", "psd", "dds", "sgi",
    "icns", "cur", "xpm", "jls",
];

/// Those of them whose floats may be any numbers. Another's are light, and what is
/// scaled to be shown (`More::measured`) it gets as it is shown.
const NUMBERS: [&str; 5] = ["tiff", "jxr", "pfm", "exr", "hdr"];

/// What a file of format `key` has of a picture today (`dfv_app formats`): its row of
/// the table, less what no writer is given yet.
pub fn keeps(key: &str) -> Option<Keeps> {
    let row = extra::of(key)?.keeps;
    Some(Keeps { several: row.several, ..formats::save(key).and_then(given).unwrap_or(row) })
}

/// What a file of `fmt` is given: what the format keeps, or a plain picture.
fn given(fmt: &SaveFormat) -> Option<Keeps> {
    let keeps = extra::of(fmt.key)?.keeps;
    Some(if TAKES.contains(&fmt.key) { keeps } else { Keeps { alpha: Alpha::No, bits: 8, ..keeps } })
}

/// The picture that a file is to be written of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Want {
    /// With the picture's opacity.
    alpha: bool,
    /// Of each sample, at most, as the writer is given it: 8, 16 or 32 (float).
    bits: u8,
    /// The format has a place for opacity, whether the picture has any or not.
    holds_alpha: bool,
}

/// What a file of `fmt` can have of a picture beyond 8-bit RGB; None: nothing,
/// or there is nothing: the plain road. `eight_bits`: no more than that, but
/// its transparency.
fn want(more: Option<More>, fmt: &SaveFormat, eight_bits: bool) -> Option<Want> {
    let (more, keeps) = (more?, given(fmt)?);
    let most = match keeps.bits {
        _ if eight_bits => 8,
        32 if more.measured == Some(true) && !NUMBERS.contains(&fmt.key) => 16,
        // (AVIF's 10 are made of 16.)
        9..16 => 16,
        bits => bits,
    };
    let bits = more.bits.min(most);
    // (A brightened one is saved as it is shown, but where the numbers are floats as before.)
    if more.brightened && bits != 32 {
        return None;
    }
    let holds_alpha = keeps.alpha != Alpha::No;
    let alpha = more.alpha && holds_alpha;
    (alpha || bits > 8).then_some(Want { alpha, bits, holds_alpha })
}

/// Something of the picture that the file saved from it doesn't have.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub enum Lost {
    /// It has so many bits a channel, and 8 were written.
    Bits(u8),
    /// It has so many bits a channel, and so many were written.
    Depth(u8, u8),
    /// It has floats of so many bits, and whole numbers of 16 were written.
    Floats(u8),
    /// The same, of numbers that are scaled to be shown (`More::measured`).
    Scaled(u8),
    /// It has so many bits a channel, and the format's three colours share an
    /// exponent: about 8 bits of each are left (Radiance HDR).
    Shared(u8),
    /// It has opacity, and what can be seen through was saved on white. (After a
    /// save not said of a picture where that is nothing, if it is known.)
    Transparency,
    /// Each of its pixels is either seen through or not. (After a save not said of a
    /// picture that had no others.)
    Half,
    /// The format has only these colours. (Said before saving only: whether the
    /// picture has more isn't known, and the format's name says it too.)
    Colours(Colours),
    /// The format could have kept transparency (true), or more bits (false), but there
    /// was too little memory for it. (Said after a save only, beside what was lost by it.)
    Memory(bool),
    /// These of its EXIF, XMP and IPTC, or a part of them; and the format's name.
    /// (Said after a save only, as `Source` is: nothing looks for them before.)
    Details(Blocks, Why, &'static str),
    /// An animation's frames after so many: its file is damaged there. (Said after a
    /// save only.)
    Frames(u32),
    /// The pages of a TIFF behind so many, if there are any: it is damaged there. (Said
    /// after a save only.)
    Pages(u32),
    /// The still picture of a file that is none of its animation's frames, all of which
    /// are saved (`Header::apart`).
    Still,
    /// The animation of a file of which such a picture is saved.
    Film,
    /// All of its details: its file isn't the one any more that was opened, or isn't there.
    Source,
}

/// Why details are left out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Why {
    /// They can't be read.
    Damaged,
    /// The format has no place for them.
    NoPlace,
    /// The format has a place, and they are too long for it, or longer than what is
    /// taken along into any (`meta::MAX_BLOCK`).
    NoRoom,
}

impl Lost {
    /// The line about it.
    pub fn words(&self) -> String {
        match self {
            Lost::Bits(bits) => format!("The {bits}-bit original is saved with 8 bits per channel."),
            Lost::Depth(of, to) => format!("The {of}-bit original is saved with {to} bits per channel."),
            Lost::Floats(bits) => {
                format!("The {bits}-bit float original is saved with 16 bits per channel; what is brighter than white becomes white.")
            }
            Lost::Scaled(bits) => format!("The {bits}-bit float original is saved with 16 bits per channel, on the scale it is shown on."),
            Lost::Shared(bits) => format!("Radiance HDR keeps about 8 bits of detail in each colour of the {bits}-bit original."),
            Lost::Transparency => "Transparency is not kept: what can be seen through becomes white.".into(),
            Lost::Half => "Transparency is kept as on or off for each pixel, with nothing in between.".into(),
            Lost::Colours(_) => format!("The picture is saved with {}.", self.kept()),
            Lost::Memory(true) => "Too little memory is free to keep the transparency.".into(),
            Lost::Memory(false) => "Too little memory is free to keep more bits per channel.".into(),
            Lost::Details(blocks, why, format) => {
                let what = blocks.words();
                match why {
                    Why::Damaged => format!("The picture's {what} details are damaged and were left out."),
                    Why::NoPlace => format!("{format} has no place for the picture's {what} details: they were left out."),
                    Why::NoRoom => format!("{format} has no room for all of the picture's {what} details: some were left out."),
                }
            }
            Lost::Frames(n) => format!("The animation's file is damaged after frame {n}: the frames up to there are saved."),
            Lost::Pages(1) => "The file is damaged after its first page: only that is saved.".into(),
            Lost::Pages(n) => format!("The file is damaged after page {n}: the pages up to there are saved."),
            Lost::Still => "The still picture that the file holds beside the animation is left out.".into(),
            Lost::Film => "The animation that the file holds beside the picture is left out.".into(),
            Lost::Source => "The picture's file was changed or removed after it was opened: the details in it (EXIF, XMP, IPTC) were left out.".into(),
        }
    }

    /// This and `other`, of another picture, in one: with the most bits. None:
    /// they are not the same kind of loss. (Of details: not the same words.)
    pub fn with(self, other: Lost) -> Option<Lost> {
        let same = match (self, other) {
            (Lost::Depth(_, a), Lost::Depth(_, b)) => a == b,
            (Lost::Details(..), Lost::Details(..)) => self == other,
            _ => std::mem::discriminant(&self) == std::mem::discriminant(&other),
        };
        same.then(|| self.max(other))
    }

    /// What the format keeps of it, for `keeps_line`.
    fn kept(&self) -> String {
        match self {
            Lost::Bits(bits) => format!("8 of the {bits} bits"),
            Lost::Depth(of, to) => format!("{to} of the {of} bits"),
            Lost::Floats(bits) | Lost::Scaled(bits) => format!("16-bit whole numbers, not the {bits}-bit floats"),
            Lost::Shared(bits) => format!("about 8 of the {bits} bits"),
            Lost::Transparency => "no transparency".into(),
            Lost::Half => "transparency only as on or off".into(),
            Lost::Colours(Colours::Palette) => "256 colours".into(),
            Lost::Colours(Colours::Grey) => "only shades of grey".into(),
            Lost::Colours(_) => "only black and white".into(),
            Lost::Memory(_) => "what there is memory for".into(),
            Lost::Details(blocks, ..) => format!("no {} details", blocks.words()),
            Lost::Frames(n) => format!("only {n} frames"),
            Lost::Pages(n) => format!("only {n} pages"),
            Lost::Still => "no still picture beside the animation".into(),
            Lost::Film => "no animation beside the picture".into(),
            Lost::Source => "no details".into(),
        }
    }
}

/// What a file of `fmt` won't have of the picture that `h` was opened as, as far
/// as its header can say. `eight_bits`: asked for (`Request`), so no loss.
pub fn loses(h: &Header, fmt: &SaveFormat, eight_bits: bool) -> Vec<Lost> {
    let mut lost = lost(h, fmt, eight_bits, want(h.more, fmt, eight_bits).map(|w| (w.alpha, w.bits)));
    lost.extend((h.apart.is_some() && h.moves && takes(fmt.key)).then_some(Lost::Still));
    match given(fmt).map(|k| k.colours) {
        None | Some(Colours::All) => {}
        Some(Colours::Grey) if h.grey => {}
        Some(few) => lost.push(Lost::Colours(few)),
    }
    lost
}

/// `loses` in one line: "JPEG keeps 8 of the 14 bits, and no transparency."
/// None when nothing is lost. Where the format could have it, and it is lost on
/// the way there: "PNG is saved with 8 of the 16 bits."
pub fn keeps_line(h: &Header, fmt: &SaveFormat, eight_bits: bool) -> Option<String> {
    let lost = loses(h, fmt, eight_bits);
    let kept = Vec::from_iter(lost.iter().map(Lost::kept));
    let (last, others) = kept.split_last()?;
    let and = if others.is_empty() { "" } else { ", and " };
    let could = |keeps: Keeps| {
        lost.iter().any(|l| match l {
            Lost::Bits(_) => keeps.bits > 8,
            Lost::Transparency => keeps.alpha != Alpha::No,
            Lost::Still | Lost::Film => takes(fmt.key),
            _ => false,
        })
    };
    let keeps = if extra::of(fmt.key).is_some_and(|r| could(r.keeps)) { "is saved with" } else { "keeps" };
    Some(format!("{} {keeps} {}{and}{last}.", fmt.name(), others.join(", ")))
}

/// What of the picture isn't in a file whose pixels have opacity and so many
/// bits (None: 8-bit RGB).
pub(super) fn lost(h: &Header, fmt: &SaveFormat, eight_bits: bool, written: Option<(bool, u8)>) -> Vec<Lost> {
    let (alpha, bits) = written.unwrap_or((false, 8));
    let keeps = given(fmt);
    let bits = keeps.map_or(bits, |k| bits.min(k.bits));
    let floats = h.more.filter(|m| m.bits == 32);
    let depth = match bits {
        _ if h.bits <= 8 || eight_bits => None,
        8 => Some(Lost::Bits(h.bits)),
        // (What comes from such a file goes into one as it was.)
        _ if fmt.key == "hdr" => (h.kind != Kind::Rgbe).then_some(Lost::Shared(h.bits)),
        16 if floats.is_some_and(|m| m.measured == Some(true)) => Some(Lost::Scaled(h.bits)),
        16 if floats.is_some() => Some(Lost::Floats(h.bits)),
        _ => (h.bits > bits).then_some(Lost::Depth(h.bits, bits)),
    };
    let cover = match keeps.map(|k| k.alpha) {
        _ if !h.alpha || h.opaque.is() => None,
        Some(Alpha::OnOff) if alpha => Some(Lost::Half),
        _ => (!alpha).then_some(Lost::Transparency),
    };
    // (Of one that moves whoever saves it knows whether a frame is saved, or all.)
    let beside = h.apart.filter(|_| !h.moves).map(|b| match b {
        Beside::Still => Lost::Still,
        Beside::Film => Lost::Film,
    });
    depth.into_iter().chain(cover).chain(beside).collect()
}

// -- What it takes --------------------------------------------------------------------

/// The bytes of pixels a save on the rich road holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Memory {
    /// The picture as it is read.
    pub read: u64,
    /// The most at once before the writer begins, with what its reader takes.
    pub making: u64,
    /// Those the writer is given, and what of the picture is still held then.
    pub written: u64,
    pub held: u64,
    /// What it is given.
    pub given: Given,
}

/// The pixels of a picture of the rich road.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Given {
    pub width: u32,
    pub height: u32,
    pub alpha: bool,
    /// Of each sample: 8, 16 or 32 (float).
    pub bits: u8,
}

impl Given {
    pub fn pixels(&self) -> f64 {
        self.width as f64 * self.height as f64
    }

    pub fn bytes(&self) -> f64 {
        self.pixels() * (3.0 + self.alpha as u8 as f64) * self.bits as f64 / 8.0
    }
}

impl Memory {
    /// With what the writer of `fmt` takes on `threads`.
    pub fn peak(&self, fmt: &SaveFormat, lossless: bool, threads: usize) -> u64 {
        self.making.max(self.held + fmt.working_memory_rich(self.given, lossless, threads) as u64)
    }
}

/// What saving a picture of `size` as `fmt` holds on the rich road; None: it
/// goes the plain one. `made`: the size of the one it is made into, if it is
/// resized or turned; `cropped`: that of the part that is saved.
pub fn memory(more: Option<More>, size: (u32, u32), cropped: (u32, u32), made: Option<(u32, u32)>, fmt: &SaveFormat, eight_bits: bool) -> Option<Memory> {
    let (has, want) = (more?, want(more, fmt, eight_bits)?);
    let of = |(w, h): (u32, u32), alpha: bool, bits: u8| w as u64 * h as u64 * (3 + alpha as u64) * bits as u64 / 8;
    let read = of(size, has.alpha, has.bits);
    // (The readers' own: a tenth of the picture, or 12 MB.)
    let mut making = read + (read / 10).max(12_000_000);
    // As it is to be written, in a place of its own; a crop is made in place.
    let last = |size| of(size, want.alpha, want.bits);
    let mut held = read;
    if (has.alpha, has.bits) != (want.alpha, want.bits) {
        let part = if made.is_some() { size } else { cropped };
        making = making.max(read + last(part));
        held = last(part);
    }
    if let Some(made) = made {
        making = making.max(held + last(made));
        held = last(made);
    }
    let (width, height) = made.unwrap_or(cropped);
    let given = Given { width, height, alpha: want.alpha, bits: want.bits };
    Some(Memory { read, making, written: last((width, height)), held, given })
}

// -- The road -------------------------------------------------------------------------

/// Whether this save goes the rich road, if there is room.
pub(super) fn wanted(h: &Header, req: &Request) -> bool {
    // (`--test-dump-pixels` is of 8-bit RGB.)
    req.dump_pixels.is_none() && want(h.more, req.fmt, req.eight_bits).is_some()
}

/// Whether the new file holds floats.
pub(super) fn floats(h: &Header, req: &Request) -> bool {
    want(h.more, req.fmt, req.eight_bits).is_some_and(|want| want.bits == 32)
}

/// For a save that is only looked at (`piece`).
pub(super) struct Look {
    /// This much of it is written: x, y, width and height in the export's own
    /// pixels. None: all.
    pub piece: Option<Crop>,
    /// What the writer was given, as the viewer shows it: on white, 8-bit RGB.
    pub pixels: Vec<u8>,
    /// They are numbers that aren't display values, drawn on the scale the picture
    /// is shown on. The file has only a part of them, or others made of them, and
    /// may be shown on another.
    pub measured: bool,
}

/// `saved` by any road, with a word about it where what was lost was lost for want of
/// memory: `short`.
pub(super) fn told_why(mut saved: Saved, h: &Header, req: &Request, short: bool) -> Saved {
    // (What was read a few rows at a time came as 8-bit RGB for the same reason.)
    let Some(want) = want(h.more.or(h.left_out), req.fmt, req.eight_bits).filter(|_| short || h.left_out.is_some()) else { return saved };
    let of = |l: &Lost| match l {
        Lost::Transparency => want.alpha.then_some(true),
        Lost::Bits(_) => (want.bits > 8).then_some(false),
        _ => None,
    };
    if let Some(why) = saved.lost.iter().filter_map(of).max() {
        let after = saved.lost.iter().rposition(|l| of(l).is_some()).map_or(0, |at| at + 1);
        saved.lost.insert(after, Lost::Memory(why));
    }
    saved
}

/// `save` on the rich road; None: the plain one is to go on, and nothing was
/// done. `loaded`: it has the picture already. `look`: as `piece::save` has it.
/// `short` becomes true when there is too little memory for that, or for more than 8 bits
/// (`told_why`).
pub(super) fn save(
    store: &Store,
    loaded: bool,
    req: &Request,
    out: &Path,
    cancel: &AtomicI32,
    mut look: Option<&mut Look>,
    short: &mut bool,
) -> Option<Result<Saved, Refusal>> {
    let h = store.header();
    let mut eight_bits = req.eight_bits;
    // (With all the memory there is it may not have to be read a few rows at a time.)
    if req.all_or_none && self::want(h.left_out, req.fmt, eight_bits).is_some() {
        return Some(Err(Refusal::Words(Error::memory(""))));
    }
    let mut want = want(h.more, req.fmt, eight_bits).filter(|_| wanted(h, req))?;
    // (What is refused here is refused there, in its turn.)
    let mut s = steps(h, req, out, req.ram, None).ok()?;
    let mut how = How::new(h, &s, want);
    let room = s.room();
    let made = (!how.own).then_some((s.out_w, s.out_h));
    let takes = |cropped: (u32, u32), made: Option<(u32, u32)>, threads: usize, eight_bits: bool| {
        memory(h.more, (h.width, h.height), cropped, made, req.fmt, eight_bits).map(|m| m.peak(req.fmt, req.lossless(), threads) as f64)
    };
    let cropped = (how.crop[2], how.crop[3]);
    let fits = |eight_bits: bool| (1..=req.threads.max(1)).rev().find(|&t| takes(cropped, made, t, eight_bits).is_some_and(|m| m <= room));
    let mut threads = fits(eight_bits);
    if threads.is_none() {
        if req.all_or_none {
            return Some(Err(Refusal::Words(Error::memory(""))));
        }
        *short = true;
        // (Transparency is missed more than the finer half of the bits.)
        if let Some(less) = self::want(h.more, req.fmt, true).filter(|w| w.alpha) {
            (eight_bits, want, how.want) = (true, less, less);
            threads = fits(true);
        }
    }
    let threads = threads?;
    // What is written: of one that is looked at maybe a part, which beside the rest
    // takes its own 8-bit pixels and those read back from the file, with their halves.
    let (_, _, out_w, out_h) = look.as_ref().and_then(|l| l.piece).unwrap_or((0, 0, s.out_w, s.out_h));
    if look.is_some() {
        let (cropped, made) = if how.own { ((out_w, out_h), None) } else { (cropped, Some((out_w, out_h))) };
        let need = takes(cropped, made, threads, eight_bits)? + 2.0 * (out_w as f64 * out_h as f64 * 3.0) * 4.0 / 3.0;
        if need > room {
            return Some(Err(Refusal::Words(no_room(need, s.free))));
        }
    }
    let memory = memory(h.more, (h.width, h.height), cropped, made, req.fmt, eight_bits)?;

    let all = Stage::all(req.progress.as_deref());
    // (By the bytes, as if they were those of 8-bit RGB. A TIFF of these is
    // hardly ever one that lies there as it is.)
    let each = if h.kind == Kind::Tiff { 8.0 } else { 1.0 };
    let reading = each * loading_work(h) * memory.read as f64 / (3.0 * h.width as f64 * h.height as f64);
    // (A PNG is packed on all the threads there are. The other parts gain little beyond four,
    // which is what `guessed` reckons with: so of a PNG they are more of the time than of the work.
    // And 16 bits are packed five times as fast as as many bytes of 8, half of them being noise:
    // so with a noisy picture of 12 megapixels, 2026-12-27.)
    let faster = match req.fmt.key {
        "png" => threads.max(4) as f64 / 4.0 * if how.want.bits > 8 { 5.0 } else { 1.0 },
        _ => 1.0,
    };
    let writing = writing_work(req.fmt.key, req.lossless(), memory.written as f64 / 3.0) / faster;
    let share = reading / (reading + writing + if how.own { 0.0 } else { 10.0 * (s.out_w as f64 * s.out_h as f64) });
    let t = Instant::now();
    let budget = Budget { ram: s.free, workers: req.threads.max(1) };
    let mut got = guessed(all.upto(share), reading, || store.rich(want.bits == 32, budget, cancel));
    // (Only now it is known what these numbers are: then as they are shown.)
    let unknown = h.more.is_some_and(|m| m.measured.is_none());
    let mut scaled = false;
    if want.bits == 32
        && unknown
        && !NUMBERS.contains(&req.fmt.key)
        && matches!(&got, Ok(Some(got)) if !got.light && !matches!(measured(&got.picture, h.icc.as_deref(), budget.workers), Ok(None)))
    {
        (how.want.bits, scaled) = (16, true);
        drop(got);
        got = store.rich(false, budget, cancel);
    }
    if cancelled(cancel) {
        if let Ok(Some(got)) = got {
            got.picture.give_back();
        }
        return Some(Err(Refusal::Cancelled));
    }
    // (A reader says TooBig where it sees that before.)
    if matches!(&got, Err(e) if matches!(e.kind, ErrorKind::Memory | ErrorKind::TooBig)) {
        if req.all_or_none {
            return Some(Err(Refusal::Words(Error::memory(""))));
        }
        *short = true;
    }
    let got = got.ok().flatten();
    if got.is_none() && !loaded && store.changed() {
        // (The plain road would read what is there now, too.)
        return Some(Err(Refusal::Load(Error::value(messages::CHANGED_MEANWHILE))));
    }
    let got = got.filter(|got| (got.picture.width, got.picture.height) == (h.width, h.height))?;
    // Floats of a TIFF that aren't the values of a screen.
    let known = h.more.filter(|_| !got.light).map(|m| m.measured);
    let (measured, scale) = match known {
        Some(None | Some(true)) if known == Some(None) || look.is_some() => match measured(&got.picture, h.icc.as_deref(), budget.workers) {
            Ok(scale) => (scale.is_some(), scale),
            Err(e) => return Some(Err(failed(e))),
        },
        known => (known.flatten() == Some(true), None),
    };
    // (Before the job reads the details, which are to say of the colours what the file does.)
    let as_they_are = got.picture.bits().min(want.bits) == 32 && !got.light && stay(&mut s, req, measured, known == Some(Some(false)) && h.kind != Kind::Tiff);
    let floats = Floats { measured: measured || scaled, scale, as_they_are };
    let mut job = match Job::new(store, req, out, &s, cancel) {
        Ok(job) => job,
        Err(e) => return Some(Err(e)),
    };
    (job.out_w, job.out_h) = (out_w, out_h);
    job.phases.road = Road::Rich;
    job.phases.wait_ms = Some(ms_since(t));
    job.threads = threads;
    match job.from_rich(got, &how, &floats, &s, all, look.as_deref_mut()) {
        // (There was less memory than it had seemed. With fewer bits, there may
        // be enough; but not of a picture that is used up.)
        Err(Refusal::Words(e)) if e.kind == ErrorKind::Memory && (loaded || store.unread()) => {
            *short = true;
            None
        }
        Err(e) => Some(Err(e)),
        Ok(()) => {
            // (Its file may be the one that is replaced.)
            store.let_go();
            let resampler = job.phases.resample_ms.map(|_| "dfv_engine");
            Some(job.finish(resampler).map(|saved| told_why(saved, h, req, *short)))
        }
    }
}

/// Which pixels are written.
struct How {
    want: Want,
    /// Of a level box, the pixels in it; else all.
    crop: [u32; 4],
    level: bool,
    /// They are the picture's own.
    own: bool,
    /// The box is turned and reaches outside the picture: its corners there are
    /// see-through.
    corners: bool,
}

impl How {
    fn new(h: &Header, s: &Steps, want: Want) -> How {
        let level = is_level(s.angle);
        let (x, y, w, high) = axis_crop_pixels(s.b, h.width, h.height);
        let crop = if level { [x, y, w, high] } else { [0, 0, h.width, h.height] };
        let own = level && (w, high) == (s.out_w, s.out_h);
        let corners = !level && want.holds_alpha && reaches_out(s.b, s.angle, (h.width, h.height));
        How { want, crop, level, own, corners }
    }
}

/// The frames of a moving picture on their way into another (`anim`): what
/// `Job::from_rich` does to a picture is done to each, which is 8-bit RGBA.
pub(super) struct Cut<'a> {
    how: How,
    s: &'a Steps<'a>,
    turn: u8,
    linear: bool,
    to_srgb: Option<ToSrgb>,
}

impl<'a> Cut<'a> {
    pub(super) fn new(req: &Request, s: &'a Steps<'a>) -> Result<Cut<'a>, Refusal> {
        let how = How::new(s.header, s, Want { alpha: true, bits: 8, holds_alpha: true });
        let to_srgb = if s.convert { Some(conversion(s.icc, s.header.grey)?) } else { None };
        Ok(Cut { how, s, turn: s.header.turn, linear: req.linear, to_srgb })
    }

    /// Whether some pixels may be see-through that weren't in the picture.
    pub(super) fn corners(&self) -> bool {
        self.how.corners
    }

    /// Whether the frames stay as they are.
    pub(super) fn nothing(&self) -> bool {
        self.turn <= 1 && self.how.own && self.to_srgb.is_none() && self.s.whole(self.s.header)
    }

    /// `canvas`, as its file stores it, as it is to be: RGBA of the new size.
    pub(super) fn of(&self, canvas: Vec<u8>, cancel: &AtomicI32) -> Result<Vec<u8>, Error> {
        let (h, s) = (self.s.header, self.s);
        let (width, height) = h.stored_size();
        let mut picture = Picture { width, height, alpha: true, samples: Samples::U8(canvas) };
        picture = upright(picture, self.turn, 1, cancel)?;
        if self.how.own {
            crop(&mut picture, self.how.crop)?;
        } else if self.how.level {
            picture = resized(&picture, self.how.crop, s.out_w, s.out_h, self.linear, 1, cancel)?;
        } else {
            picture = turned(&picture, s.b, s.angle, s.out_w, s.out_h, self.linear, 1, cancel)?;
            if self.how.corners {
                cut_corners(&mut picture, (0, 0), (s.out_w, s.out_h), s.b, s.angle, (h.width, h.height), 1, cancel)?;
            }
        }
        let Samples::U8(mut px) = picture.samples else { return Err(Error::internal("8 bits went in")) };
        if let Some(to_srgb) = &self.to_srgb {
            to_screen(to_srgb, &mut px, 4);
        }
        Ok(px)
    }
}

/// Pixels of `c` samples brought to sRGB.
fn to_screen(to_srgb: &ToSrgb, px: &mut [u8], c: usize) {
    // (Neither can refuse whole pixels.)
    let _ = if c == 3 {
        to_srgb.convert(px)
    } else {
        px.chunks_exact_mut(4).for_each(|p| p.swap(0, 2));
        let done = to_srgb.convert_bgrx(px);
        px.chunks_exact_mut(4).for_each(|p| p.swap(0, 2));
        done
    };
}

/// What is known of a TIFF's floats before anything is done with them.
struct Floats {
    /// They are no display values (`More::measured`).
    measured: bool,
    /// The scale they are shown on then, where the file is looked at.
    scale: Option<Stretch>,
    /// The file has the very numbers, and says of their colours what the source does.
    as_they_are: bool,
}

/// The profile that is true of a TIFF's floats, if there is one. (It may say
/// nothing of them, or nothing that is true.)
fn profile_of_floats<'a>(s: &Steps<'a>) -> Option<&'a [u8]> {
    s.icc.filter(|icc| s.convert || s.embed == Some(icc) || profile_is_srgb(icc).unwrap_or(false))
}

/// Whether the floats in a file of `fmt` are light, as a PFM's, an OpenEXR's and an HDR's:
/// every reader takes a JPEG XR's so, too, and it has no profile then. A TIFF's are the values of a screen.
fn light(fmt: &SaveFormat, lossless: bool) -> bool {
    fmt.key == "jxr" || !fmt.carries_profile(lossless)
}

/// Whether a TIFF's floats stay the numbers they are in the new file; what that
/// says of their colours is in `s` then. So it is with those that are scaled to
/// be shown (`measured`) also when they were to be made sRGB: with its profile
/// they would be taken for what they aren't. Without a profile the values of a
/// screen (`shown`: the source is known to have those) are sRGB's, and tagged so:
/// a reader would scale them if any is below 0 or above 1.
fn stay(s: &mut Steps, req: &Request, measured: bool, shown: bool) -> bool {
    let auto = req.colour == Colour::Auto;
    if light(req.fmt, req.lossless()) || !(auto || measured) {
        return false;
    }
    if shown && s.icc.is_none() {
        return true;
    }
    s.embed = profile_of_floats(s);
    s.untold = s.embed.is_none();
    let name = s.embed.map(|icc| profile_name(Some(icc)).ok().flatten().unwrap_or_default());
    s.note = match name {
        Some(name) if auto => format!("kept {name}"),
        None if auto => "no profile in source".into(),
        Some(name) => format!("kept {name}: these numbers are scaled to be shown"),
        None => "no profile: these numbers are scaled to be shown, and stay as they are".into(),
    };
    true
}

pub(super) fn failed(e: Error) -> Refusal {
    match e.kind {
        ErrorKind::Cancelled => Refusal::Cancelled,
        _ => Refusal::Words(e),
    }
}

impl<'a> Job<'a> {
    /// The pixels made of the picture `got`, and written.
    fn from_rich(&mut self, mut got: Got, how: &How, floats: &Floats, s: &Steps<'a>, all: Stage, look: Option<&mut Look>) -> Result<(), Refusal> {
        let done = self.from_got(&mut got, how, floats, s, all, look);
        if matches!(done, Err(Refusal::Cancelled)) {
            got.picture.give_back();
        }
        done
    }

    /// `from_rich`, whose picture becomes what is written.
    fn from_got(&mut self, got: &mut Got, how: &How, floats: &Floats, s: &Steps<'a>, all: Stage, look: Option<&mut Look>) -> Result<(), Refusal> {
        let (req, cancel, workers) = (self.req, self.cancel, self.req.threads.max(1));
        let (got_light, mixes_light, picture) = (got.light, got.mixes_light, &mut got.picture);
        let (size, full) = ((picture.width, picture.height), (s.out_w, s.out_h));
        // (Nothing but the pixels that are looked at is made; what is lost is the whole
        // export's all the same.)
        let piece = look.as_ref().and_then(|l| l.piece);
        let mut area = match (how.crop, piece) {
            ([x0, y0, ..], Some((x, y, w, h))) if how.own => [x0 + x, y0 + y, w, h],
            (crop, _) => crop,
        };
        let mut in_all = None;
        if piece.is_some() && picture.alpha {
            let (some, between) = seen_through(picture, how.crop, workers, cancel).map_err(failed)?;
            in_all = Some(if how.own { between } else { some || how.corners });
        }

        // 1. The samples that the format takes; on white where it has no
        // transparency (as on the plain road, before anything else). A TIFF's
        // floats are the values that are shown, a PFM's are light.
        let light = got_light && light(req.fmt, self.lossless) && (picture.bits() == 32 || !req.fmt.carries_profile(self.lossless));
        if got_light && !light {
            let (c, row) = (picture.channels(), picture.width as usize * picture.channels());
            let made = |_, row: Row| {
                if let Row::F32(row) = row {
                    shown(row, c);
                }
            };
            by_rows(&mut picture.samples, 0..size.1, row, workers, cancel, &made).map_err(failed)?;
        }
        let (alpha, bits) = ((picture.alpha && how.want.alpha) || how.corners, picture.bits().min(how.want.bits));
        let (mut through, mut half) = (true, true);
        if (alpha, bits) != (picture.alpha, picture.bits()) {
            if picture.alpha && !alpha {
                (through, _) = seen_through(picture, how.crop, workers, cancel).map_err(failed)?;
            }
            let mix = match (light, mixes_light) {
                (false, true) => Mix::AsLight,
                (true, false) => Mix::AsShown,
                _ => Mix::AsItIs,
            };
            *picture = brought(picture, area, alpha, bits, mix, workers, cancel).map_err(failed)?;
            area = picture.whole();
        }

        // 2. Its size and its angle. (Light is resized as it is.)
        let writing = writing_work(req.fmt.key, self.lossless, picture.channels() as f64 * bits as f64 / 24.0 * self.out_w as f64 * self.out_h as f64);
        if !how.own {
            let t = Instant::now();
            let work = 2.0 * area[2] as f64 * area[3] as f64 + 10.0 * self.out_w as f64 * self.out_h as f64;
            let (w, h, linear) = (self.out_w, self.out_h, req.linear && !light);
            let mut made = guessed(all.upto(work / (work + writing)), work, || match (piece, how.level) {
                (None, true) => resized(picture, area, w, h, linear, workers, cancel),
                (None, false) => turned(picture, s.b, s.angle, w, h, linear, workers, cancel),
                (Some(piece), level) => {
                    let [x, y, wide, high] = area;
                    let calls = match level {
                        true => Calls::level((x, y, wide, high), full, linear),
                        false => Calls::turned(size, s.b, s.angle, full, linear)?,
                    };
                    let Calls { area: (x, y, w, h), resize, affine } = calls.cut(piece);
                    let area = resize.map_or([x, y, w, h], |call| call.region);
                    called(picture, area, resize.as_ref(), affine.as_ref(), workers, cancel)
                }
            })
            .map_err(failed)?;
            if how.corners {
                let at = piece.map_or((0, 0), |(x, y, ..)| (x, y));
                cut_corners(&mut made, at, full, s.b, s.angle, size, workers, cancel).map_err(failed)?;
            }
            (*picture, area) = (made, [0, 0, w, h]);
            self.phases.resample_ms = Some(ms_since(t));
        }

        // 3. Its colours.
        let t = Instant::now();
        let made = self.colours(picture, area, s, light, floats)?;
        if made {
            self.phases.colour_ms = Some(ms_since(t));
        }
        // (Values of a screen were made light for such a file.)
        let light = light || (made && picture.bits() == 32 && self::light(req.fmt, self.lossless));
        let mut lost = lost(s.header, req.fmt, req.eight_bits, Some((picture.alpha, picture.bits())));
        if lost.contains(&Lost::Half) {
            half = match in_all {
                Some(half) => half,
                None => seen_through(picture, area, workers, cancel).map_err(failed)?.1,
            };
        }
        lost.retain(|l| (through || *l != Lost::Transparency) && (half || *l != Lost::Half));
        for l in &mut lost {
            // (Of some only known since they were read.)
            if let (true, Lost::Floats(bits)) = (floats.measured, *l) {
                *l = Lost::Scaled(bits);
            }
        }
        // (In place of the plain road's. What else is lost stays: details.)
        self.lost.retain(|l| !s.lost.contains(l));
        self.lost.splice(0..0, lost);
        if let Some(look) = look {
            look.measured = floats.measured && picture.bits() == 32;
            let scale = floats.scale.filter(|_| look.measured);
            look.pixels = as_shown(picture, area, light, scale, workers, cancel).map_err(failed)?;
        }
        self.write_rich(picture, area, all.upto(1.0))
    }

    /// The part `area` of `picture` brought to sRGB where the plain road would
    /// do that. Whether there was anything to do.
    fn colours(&self, picture: &mut Picture, area: [u32; 4], s: &Steps, light: bool, floats: &Floats) -> Result<bool, Refusal> {
        let (req, grey) = (self.req, s.header.grey);
        let carries = !self::light(req.fmt, self.lossless);
        let (mut plain, mut deep) = (None, None);
        match &picture.samples {
            Samples::U8(_) if s.convert => plain = Some(conversion(s.icc, grey)?),
            Samples::U16(_) if s.convert => deep = Some(plan_deep(s.icc, grey).map_err(Refusal::Words)?),
            Samples::F32(_) => {
                let known = profile_of_floats(s);
                let nothing = if carries { known.is_none() || !s.convert } else { known.is_none() && floats.measured };
                if floats.as_they_are || light || nothing {
                    return Ok(false);
                }
                deep = Some(plan_deep(known, grey).map_err(Refusal::Words)?);
            }
            _ => return Ok(false),
        }
        let c = picture.channels();
        let (row, first) = (picture.width as usize * c, area[0] as usize * c);
        let within = first..first + area[2] as usize * c;
        by_rows(&mut picture.samples, area[1]..area[1] + area[3], row, req.threads.max(1), self.cancel, &|_, row| {
            let within = within.clone();
            match (row, &plain, &deep) {
                (Row::U8(v), Some(to_srgb), _) => to_screen(to_srgb, &mut v[within], c),
                (Row::U16(v), _, Some(to_srgb)) => to_srgb.convert(&mut v[within], c),
                (Row::F32(v), _, Some(to_srgb)) => to_srgb.convert_floats(&mut v[within], c, !carries),
                _ => {}
            }
        })
        .map_err(failed)?;
        Ok(true)
    }

    /// The part `area` of `picture` into the `.part` file, which is gone again
    /// after any failure.
    fn write_rich(&mut self, picture: &mut Picture, area: [u32; 4], stage: Stage) -> Result<(), Refusal> {
        let t = Instant::now();
        let told: Told = &|x| stage.at(x);
        let (key, embed, ppi, threads, cancel) = (self.req.fmt.key, self.embed, self.ppi, self.threads, self.cancel);
        // (libjxl gives up on what is no number, where it isn't to keep every bit.)
        if key == "jxl" && !self.lossless && picture.bits() == 32 {
            tame(picture, threads, cancel).map_err(failed)?;
        }
        // (What can't be seen may be of any colour, and with loss it shows in what is beside
        // it. libjxl sees to that itself; libwebp only where nothing is seen in a whole block.)
        // (A JPEG 2000 of quality 100 has no loss.)
        let mut area = area;
        if !self.lossless && (matches!(key, "webp" | "avif") || key == "jp2" && self.quality < 100) {
            crop(picture, area).map_err(failed)?;
            area = picture.whole();
            calm_unseen(picture, threads, cancel).map_err(failed)?;
        }
        let written = match key {
            "png" => png::write_rich_told(&self.part, picture, area, embed, ppi, &self.details.bytes, threads, cancel, told).map(drop),
            "tiff" | "webp" | "jxl" | "avif" => self.write_rows(&Rows { picture, area }, told).map_err(|stop| refusal(key, stop, cancel)),
            _ => {
                // (These take a picture whole.)
                crop(picture, area).map_err(failed)?;
                let page = Page {
                    pixels: Pixels::Rich(picture),
                    icc: embed,
                    ppi,
                    quality: self.quality,
                    own_quality: self.own_quality,
                    lossless: self.lossless,
                    meta: &self.details.meta,
                    threads,
                    cancel,
                    rows_done: &|rows| told(rows as f64 / area[3] as f64),
                };
                let done = self.write_page(&page);
                if key == "jxr" && done.is_ok() && embed.is_some() && !extra::jxr::tagged(&self.part) {
                    self.note = extra::jxr::words_without_profile(&self.note, picture.bits() == 32);
                }
                done
            }
        };
        self.phases.encode_ms = Some(ms_since(t));
        written
    }
}

/// The part `area` of `picture` as the viewer shows it, to a level: 8-bit RGB on white.
/// `light`: its floats are light; `scale`: they are shown on this one.
fn as_shown(picture: &mut Picture, area: [u32; 4], light: bool, scale: Option<Stretch>, threads: usize, cancel: &AtomicI32) -> Result<Vec<u8>, Error> {
    let made;
    let mut from = (&*picture, area);
    if let Samples::U16(v) = &picture.samples {
        // (The readers take the upper byte of each, of the opacity too.)
        let mut short = Picture::blank(area[2], area[3], picture.alpha, 8)?;
        let (c, [x, y, w, _]) = (picture.channels(), area.map(|v| v as usize));
        by_rows(&mut short.samples, 0..area[3], w * c, threads, cancel, &|k, row| {
            let at = ((y + k) * picture.width as usize + x) * c;
            row.bytes().iter_mut().zip(&v[at..]).for_each(|(to, v)| *to = (v >> 8) as u8);
        })?;
        made = short;
        from = (&made, made.whole());
    } else if light || scale.is_some() {
        let mut floats = brought(picture, area, picture.alpha, 32, Mix::AsItIs, threads, cancel)?;
        let (c, row) = (floats.channels(), floats.width as usize * floats.channels());
        by_rows(&mut floats.samples, 0..area[3], row, threads, cancel, &|_, row| {
            let Row::F32(row) = row else { return };
            match scale {
                Some(scale) => row.chunks_exact_mut(c).for_each(|p| p[..3].iter_mut().for_each(|v| *v = scale.byte(*v as f64) as f32 / 255.0)),
                None => shown(row, c),
            }
        })?;
        made = floats;
        from = (&made, made.whole());
    }
    match brought(from.0, from.1, false, 8, Mix::AsItIs, threads, cancel)?.samples {
        Samples::U8(rgb) => Ok(rgb),
        _ => Err(Error::internal("8 bits were asked for")),
    }
}

/// A part of a picture, for a writer that takes rows as their bytes.
pub(super) struct Rows<'a> {
    pub picture: &'a Picture,
    pub area: [u32; 4],
}

impl Source for Rows<'_> {
    fn width(&self) -> u32 {
        self.area[2]
    }
    fn height(&self) -> u32 {
        self.area[3]
    }
    fn shape(&self) -> Shape {
        Shape { channels: self.picture.channels(), bits: self.picture.bits() as u16 }
    }
    fn stride(&self) -> usize {
        self.picture.width as usize * self.shape().size()
    }
    fn rows(&self, y0: u32, y1: u32) -> &[u8] {
        let [x, y, w, _] = self.area.map(|v| v as usize);
        let (stride, px) = (self.stride(), self.shape().size());
        let start = (y + y0 as usize) * stride + x * px;
        &self.picture.samples.bytes()[start..start + (y1 - y0 - 1) as usize * stride + w * px]
    }
    fn first_row(&self) -> *const u8 {
        self.rows(0, 1).as_ptr()
    }
}

/// `work`, which can't say how far it is, and takes about `ns` for one thread:
/// where somebody looks on, the bar goes on by the time that has gone by, ever
/// more slowly.
fn guessed<T>(stage: Stage, ns: f64, work: impl FnOnce() -> T) -> T {
    if !stage.watched() {
        return work();
    }
    /// (Said though `work` panics.)
    struct Over<'a>(&'a AtomicBool);
    impl Drop for Over<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }
    let over = AtomicBool::new(false);
    // (Windows gives a thread the processor for 30 ms at a time, its Server for up to 180:
    // where more of them read than there are processors, the bar stood still for most of
    // the load. Its thread works for some millionths of a second in each thousandth: so
    // it goes before the others, and is there before they begin.)
    #[cfg(windows)]
    let (here, begins) = std::sync::mpsc::sync_channel::<()>(1);
    let follow = move |over: &AtomicBool| {
        #[cfg(windows)]
        {
            use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL};
            // SAFETY: this thread, which ends with this function.
            let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) };
            let _ = here.try_send(());
        }
        let begun = Instant::now();
        while !over.load(Ordering::Acquire) {
            stage.follow(0.8 * (1.0 - (-begun.elapsed().as_secs_f64() / (0.05 + ns / 4e9)).exp()));
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    std::thread::scope(|s| {
        let _over = Over(&over);
        // (Without that thread, the bar waits.)
        let _follow = dfv_core::api::room_for_a_helper().and_then(|()| std::thread::Builder::new().spawn_scoped(s, || follow(&over)));
        #[cfg(windows)]
        if _follow.is_ok() {
            let _ = begins.recv();
        }
        work()
    })
}
