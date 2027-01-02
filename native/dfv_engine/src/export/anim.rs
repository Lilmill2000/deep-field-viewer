//! A moving picture written: GIF, WebP and APNG of whatever `anim` plays (item
//! F15). A file of many pages is `pages`' work.
//!
//! The frames are read, brought to their new size and colours (`rich::Cut`) and
//! compared one after the other; what is new in each is packed by a thread of
//! its own, and written in its turn (`flow`). Held are as many frames as threads
//! are at work, twice, or fewer where the memory is short; never all of them.
//!
//! What is written of a frame is the part in which it differs from what a player
//! shows by then (`Cels`):
//! - **WebP and PNG** put it over that, opacity and all. In a WebP what is the
//!   same within it is left out, as see-through pixels that let the one below
//!   show, where all of it is opaque. With loss that goes by squares of 16
//!   pixels, those of the codec, and a square that hardly changed counts as the
//!   same (`hardly`), measured from what was written last: small steps add up.
//! - **GIF** has pixels that are drawn or not, and can't take one away: before a
//!   frame in which something is gone the one before is made to be cleared
//!   away, its place covering all of that.
//!
//! A GIF's colours: every pixel is exact in a frame whose new ones have at most 256,
//! as those of any GIF do. What palette the file has for all frames is found out
//! first: the colours of the first frame, and of each other whose colours still find
//! room in it. A frame with any more has a palette of its own. (One palette for a
//! whole film would have to do for all its scenes.)
//!
//! Times are kept to the millisecond, in a GIF to 1/100 s: what is cut off goes to
//! the next frame, so that they stay in step.

use std::cell::Cell;
use std::collections::VecDeque;
use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use super::extra::quant::{lock, Counted, Image, Palette};
use super::extra::{gif, io_refusal, Pixels};
use super::pages::{self, List};
use super::progress::Stage;
use super::rich::{failed, Cut, Rows};
use super::webp::{Settings, Tags};
use super::{cancelled, is_memory, jpeg, or_no_memory, png, rich, steps, target, webp, Job, Lost, Refusal, Road, Saved};
use crate::anim::{Frames, Rect, TOO_SHORT_MS};
use crate::budget::Budget;
use crate::error::{Error, ErrorKind};
use crate::meta::wrap;
use crate::rich::{Picture, Samples};
use crate::room::{self, Buffered, Written};
use crate::sink::upright_size;
use crate::store::{Header, Store};
use crate::work::{panic_error, run_tasks};

/// Where the pictures come from.
pub enum Source<'a> {
    /// One moving picture, from its first frame on; `Store` opened its file.
    Frames(&'a Store, &'a mut dyn Frames),
    /// Pages of one file or of many, each opened when its turn comes.
    Pages(List<'a>),
}

/// Write them all to `out` in a format whose row in `extra::TABLE` says that it
/// `keeps` several. `ask` is what is wanted of each: of a moving picture it is
/// asked once, with the size of its canvas, of pages with each one's header.
/// (Format, part, progress and threads are the first one's.)
pub fn export_many(from: Source, ask: pages::Ask, out: &Path, cancel: &AtomicI32) -> Result<Saved, Refusal> {
    match from {
        Source::Frames(store, frames) => self::frames(store, frames, ask, out, cancel),
        Source::Pages(list) => pages::export(&list, ask, out, cancel),
    }
}

/// The formats that a moving picture can be saved in.
pub fn takes(key: &str) -> bool {
    matches!(key, "gif" | "webp" | "png")
}

/// The frames of the file that `store` has open, to be saved as `out` in the format
/// `key`; None when one picture is saved, for it doesn't move, or the format has
/// no animation. (Not to be saved is one thing, not to be read another.)
pub fn moving(store: &Store, key: &str, out: &Path, budget: Budget) -> Result<Option<Box<dyn Frames>>, Refusal> {
    let h = store.header();
    if !h.moves || !takes(key) {
        return Ok(None);
    }
    // (Windows lets nobody write over a file that is mapped.)
    if target::same_file(out, &h.file).map_err(Refusal::Words)? {
        if h.apart.is_some() {
            return Err(Refusal::Words(Error::value(super::NOT_THE_STILL)));
        }
        let data = std::fs::read(&h.file).map_err(|e| Refusal::Load(jpeg::io_error(&e)))?;
        return crate::anim::open_bytes(data, h.kind, budget).map_err(Refusal::Load);
    }
    crate::anim::open(&h.file, h.kind, budget).map_err(Refusal::Load)
}

fn frames(store: &Store, frames: &mut dyn Frames, ask: pages::Ask, out: &Path, cancel: &AtomicI32) -> Result<Saved, Refusal> {
    let info = frames.info().clone();
    let (width, height) = upright_size(info.turn, info.width, info.height);
    let h = Header { width, height, turn: info.turn, alpha: info.alpha, icc: info.icc.clone(), ..store.header().clone() };
    let req = &ask(&h)?;
    let s = steps(&h, req, out, req.ram, None)?;
    let cut = Cut::new(req, &s)?;
    let mut job = Job::new(store, req, out, &s, cancel)?;
    job.phases.road = Road::Rich;
    let kind = match req.fmt.key {
        "gif" => Kind::Gif,
        "png" => Kind::Png,
        "webp" if job.lossless => Kind::Webp,
        "webp" => Kind::Lossy,
        key => return Err(Refusal::Words(Error::internal(format!("{key} holds one picture")))),
    };
    let alpha = info.alpha || cut.corners();

    // What a frame takes until it is written: its canvas, and for the one that is
    // being packed its part of that, and what the packer needs.
    let canvas = s.out_w as f64 * s.out_h as f64 * 4.0;
    let each = 4.0 * canvas + req.fmt.working_memory_of(s.out_w.into(), s.out_h.into(), job.lossless, 1);
    let threads = ((s.room() / each) as usize).clamp(1, job.threads);
    let mut film = Film {
        kind,
        cut,
        threads,
        size: [s.out_w, s.out_h],
        alpha,
        tags: Tags { icc: job.embed, ppi: job.ppi, meta: &job.details.meta },
        details: &job.details.bytes,
        settings: match kind {
            // (What libwebp tries for a photo saves little and takes long; but frames are
            // small, and drawings: 1 to 21% off for a tenth more time.)
            Kind::Webp => Settings { quality: 50.0, method: 4, ..Settings::new(job.quality, true) },
            _ => Settings::asked(job.quality, job.own_quality, job.lossless),
        },
        cancel,
        spare: Arc::default(),
        see_through: AtomicBool::new(false),
        half: AtomicBool::new(false),
        frames: info.frames,
        cut_short: !target::same_file(out, &h.file).map_err(Refusal::Words)?,
        broken: AtomicBool::new(false),
    };
    let mut write = |film: &mut Film| {
        let stage = Stage::all(req.progress.as_deref());
        or_no_memory(cancel, || film.write(frames, info.loops, &job.part, stage)).inspect_err(|_| target::remove(&job.part))
    };
    let mut written = write(&mut film);
    if film.threads > 1 && !cancelled(cancel) && matches!(&written, Err(e) if is_memory(e)) {
        // (What was refused to one frame beside others isn't refused for good.)
        lock(&film.spare).clear();
        film.threads = 1;
        written = write(&mut film);
    }
    let written = written?;
    let half = film.half.load(Ordering::Relaxed);
    let broken = film.broken.load(Ordering::Relaxed);
    drop(film);
    job.lost.extend(h.apart.map(|_| Lost::Still));
    job.lost.extend(broken.then_some(Lost::Frames(written)));
    if kind == Kind::Gif {
        job.lost.retain(|l| *l != Lost::Transparency);
        job.lost.extend(half.then_some(Lost::Half));
    } else {
        let lost = rich::lost(&h, req.fmt, req.eight_bits, Some((alpha, 8)));
        job.lost.retain(|l| *l != Lost::Transparency || lost.contains(l));
    }
    let mut saved = job.finish((!s.whole(&h)).then_some("dfv_engine"))?;
    saved.pictures = written;
    Ok(saved)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Gif,
    Png,
    Webp,
    /// A WebP with loss.
    Lossy,
}

/// A canvas's pixels, RGBA. Its memory goes back to be used again.
struct Canvas {
    px: Vec<u8>,
    home: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl Drop for Canvas {
    fn drop(&mut self) {
        lock(&self.home).push(std::mem::take(&mut self.px));
    }
}

/// What is new in a frame.
struct Cel {
    /// Its number, from 0.
    number: u32,
    this: Arc<Canvas>,
    /// What a player shows when it comes. None: nothing.
    before: Option<Arc<Canvas>>,
    /// The part to write, on the canvas.
    part: Rect,
    /// The squares in it that changed, row by row, where it goes by squares; else empty.
    squares: Vec<bool>,
    ms: u32,
    /// Its part is cleared away afterwards.
    clears: bool,
}

/// The new file, and all that is the same for each frame.
struct Film<'a> {
    kind: Kind,
    cut: Cut<'a>,
    threads: usize,
    size: [u32; 2],
    /// Pixels may be see-through.
    alpha: bool,
    tags: Tags<'a>,
    /// A PNG's (`Details::bytes`).
    details: &'a [u8],
    settings: Settings,
    cancel: &'a AtomicI32,
    /// Canvases to use again.
    spare: Arc<Mutex<Vec<Vec<u8>>>>,
    /// Some part of a WebP has see-through pixels.
    see_through: AtomicBool,
    /// Some pixel of a GIF would have been half seen through.
    half: AtomicBool,
    /// How many there are, if that is known.
    frames: Option<u32>,
    /// Where the file is damaged the animation may end; and it did.
    cut_short: bool,
    broken: AtomicBool,
}

impl Film<'_> {
    /// All of the file, as `part`: how many frames it has.
    fn write(&mut self, frames: &mut dyn Frames, loops: u32, part: &Path, stage: Stage) -> Result<u32, Refusal> {
        frames.rewind();
        let mut palette = None;
        let mut stage = stage;
        if self.kind == Kind::Gif {
            palette = self.one_palette(frames, stage.upto(0.3))?;
            stage = stage.upto(1.0);
            frames.rewind();
        }
        let file = File::create(part).map_err(io_refusal)?;
        let mut out = Buffered::new(1 << 18, file).map_err(io_refusal)?;
        let [w, h] = self.size;
        let mut start = Vec::new();
        match self.kind {
            Kind::Gif => {
                let mut to = Written::default();
                gif::head(palette.as_ref().map(|(palette, _)| palette), w as usize, h as usize, &mut to).map_err(io_refusal)?;
                // (It says how often to begin again; without it, that is never.)
                if loops != 1 {
                    let again = (loops.saturating_sub(1).min(0xFFFF) as u16).to_le_bytes();
                    to.write_all(b"\x21\xFF\x0BNETSCAPE2.0\x03\x01").and_then(|()| to.write_all(&[again[0], again[1], 0])).map_err(io_refusal)?;
                }
                gif::xmp(self.tags.meta.xmp.as_deref(), &mut to).map_err(io_refusal)?;
                start = to.bytes;
            }
            Kind::Png => {}
            Kind::Webp | Kind::Lossy => {
                start = webp::head(w, h, webp::MOVES, &self.tags).map_err(|stop| jpeg::refusal(stop, self.cancel))?;
                // (The colour behind the canvas: none, and nobody heeds it.)
                start.extend(b"ANIM\x06\0\0\0\0\0\0\0");
                start.extend((loops.min(0xFFFF) as u16).to_le_bytes());
            }
        }
        out.write_all(&start).map_err(io_refusal)?;

        let mut cels = Cels::new(self, frames);
        let (mut count, mut size) = (0, start.len() as u64);
        let late = Cell::new(0);
        let hundredths = |cel: &Cel| hundredths(cel.ms, &late);
        let film = &*self;
        // (A GIF's times hang together: they are worked out in order.)
        let mut next = || Ok(cels.next()?.map(|cel| (if film.kind == Kind::Gif { hundredths(&cel) } else { 0 }, cel)));
        // Where a PNG says how many frames there are.
        let mut counted_at = 0;
        let work = |(time, cel): (u16, Cel)| match film.kind {
            Kind::Gif => film.gif(&cel, time, palette.as_ref()),
            Kind::Png => film.png(&cel, loops),
            Kind::Webp | Kind::Lossy => film.webp(&cel),
        };
        flow(film.threads, film.cancel, &mut next, &work, &mut |made| {
            if film.kind == Kind::Png && count == 0 {
                counted_at = chunks(&made).find(|c| c.name == b"acTL").map_or(0, |c| c.at) as u64;
            }
            count += 1;
            size += made.len() as u64;
            out.write_all(&made).map_err(io_refusal)?;
            stage.at(film.share(count));
            Ok(())
        })?;
        if count == 0 {
            return Err(Refusal::Words(Error::value(crate::messages::NOTHING_TO_SAVE)));
        }
        let put = |out: &mut Buffered<File>, at: u64, bytes: &[u8]| {
            out.seek(SeekFrom::Start(at)).and_then(|_| out.write_all(bytes)).map_err(io_refusal)
        };
        match self.kind {
            Kind::Gif => put(&mut out, size, gif::END)?,
            Kind::Png => {
                put(&mut out, size, &chunk(b"IEND", &[])?)?;
                put(&mut out, counted_at, &frame_count(count, loops)?)?;
            }
            Kind::Webp | Kind::Lossy => {
                put(&mut out, size, &[])?;
                let after = webp::tail(w, h, &self.tags, &mut |part| out.write_all(part)).map_err(io_refusal)?;
                let Ok(all) = u32::try_from(size + after - 8) else {
                    return Err(Refusal::Words(Error::value("A WebP can't be bigger than 4 GB. Save a smaller size, or with a lower quality.")));
                };
                put(&mut out, 4, &all.to_le_bytes())?;
                if self.see_through.load(Ordering::Relaxed) {
                    // (With the flags that are there: the profile's, the details'.)
                    put(&mut out, 20, &[start[20] | webp::ALPHA])?;
                }
            }
        }
        out.flush().map_err(io_refusal)?;
        if cancelled(self.cancel) { Err(Refusal::Cancelled) } else { Ok(count) }
    }

    /// How much of the frames `n` are.
    fn share(&self, n: u32) -> f64 {
        match self.frames {
            Some(all) => n as f64 / all.max(1) as f64,
            None => 1.0 - (-(n as f64) / 50.0).exp(),
        }
    }

    /// The palette for all frames that have no other colours; None: it would be of no
    /// use.
    fn one_palette(&self, frames: &mut dyn Frames, stage: Stage) -> Result<Option<(Palette, Counted)>, Refusal> {
        let (found, enough) = (Mutex::new(Vec::new()), AtomicBool::new(false));
        let (mut all, mut count, mut fit) = (Counted::default(), 0, 0);
        {
            let film = &*self;
            let mut cels = Cels::new(film, frames);
            let mut next = || if enough.load(Ordering::Relaxed) { Ok(None) } else { Ok(cels.next()?.map(|cel| (0, cel))) };
            let work = |(_, cel): (u16, Cel)| {
                let counted = film.counted(&film.drawn(&cel, false)?, film.clears(&cel))?;
                lock(&found).push((cel.number, counted));
                Ok(Vec::new())
            };
            flow(film.threads, film.cancel, &mut next, &work, &mut |_| {
                let mut found = lock(&found);
                let at = found.iter().position(|(n, _)| *n == count).expect("it was just counted");
                let (_, counted) = found.swap_remove(at);
                // (Those that come after the end was seen say nothing: how many they are
                // depends on the threads.)
                if !enough.load(Ordering::Relaxed) {
                    fit += all.joined(&counted) as u32;
                }
                count += 1;
                stage.at(film.share(count));
                // A film of photographs: soon it is plain that no two frames share theirs.
                if count >= 8 && count > 2 * fit {
                    enough.store(true, Ordering::Relaxed);
                }
                Ok(())
            })?;
        }
        if fit < 2 { Ok(None) } else { Ok(Some((all.choose(256, 1, self.cancel)?, all))) }
    }

    fn counted(&self, picture: &Picture, clears: bool) -> Result<Counted, Refusal> {
        let mut counted = Counted::default();
        counted.add(&Image::of(Pixels::Rich(picture))?, 1, self.cancel)?;
        if clears {
            // (Some readers clear with the see-through colour, if there is one. And Pillow
            // shows what is cleared later in black where the first frame had none.)
            counted.with_nothing();
        }
        Ok(counted)
    }

    /// Whether a frame's palette is to have the see-through colour in any case.
    fn clears(&self, cel: &Cel) -> bool {
        cel.clears || cel.number == 0 && self.alpha
    }

    /// A frame's part for a GIF. What is the same as before is left out, unless
    /// it is to be `whole`.
    fn drawn(&self, cel: &Cel, whole: bool) -> Result<Picture, Refusal> {
        let mut picture = self.taken(cel, true)?;
        let Samples::U8(px) = &mut picture.samples else { unreachable!("8 bits were asked for") };
        let Some(before) = cel.before.as_ref().filter(|_| !whole) else { return Ok(picture) };
        let row = cel.part.w as usize * 4;
        for (y, to) in px.chunks_exact_mut(row).enumerate() {
            let old = &before.px[self.place(cel.part, y)..][..row];
            for (to, old) in to.chunks_exact_mut(4).zip(old.chunks_exact(4)) {
                if alike(to, old) {
                    to.fill(0);
                }
            }
        }
        Ok(picture)
    }

    /// Where row `y` of `part` begins in a canvas.
    fn place(&self, part: Rect, y: usize) -> usize {
        ((part.y as usize + y) * self.size[0] as usize + part.x as usize) * 4
    }

    /// The part of its canvas that a frame writes, with its opacity or without.
    fn taken(&self, cel: &Cel, alpha: bool) -> Result<Picture, Refusal> {
        let part = cel.part;
        let mut picture = Picture::blank(part.w, part.h, alpha, 8).map_err(failed)?;
        let (Samples::U8(px), wide) = (&mut picture.samples, part.w as usize) else { unreachable!("8 bits were asked for") };
        for (y, to) in px.chunks_exact_mut(wide * if alpha { 4 } else { 3 }).enumerate() {
            let from = &cel.this.px[self.place(part, y)..][..wide * 4];
            if alpha {
                to.copy_from_slice(from);
            } else {
                to.chunks_exact_mut(3).zip(from.chunks_exact(4)).for_each(|(to, p)| to.copy_from_slice(&p[..3]));
            }
        }
        Ok(picture)
    }

    /// Whether all pixels of a frame's part are opaque.
    fn opaque(&self, cel: &Cel) -> bool {
        let row = |y: usize| &cel.this.px[self.place(cel.part, y)..][..cel.part.w as usize * 4];
        !self.alpha || (0..cel.part.h as usize).all(|y| row(y).chunks_exact(4).fold(255, |all, p| all & p[3]) == 255)
    }

    fn gif(&self, cel: &Cel, time: u16, all: Option<&(Palette, Counted)>) -> Result<Vec<u8>, Refusal> {
        let mut picture = self.drawn(cel, false)?;
        if self.alpha && !self.half.load(Ordering::Relaxed) {
            let Samples::U8(px) = &picture.samples else { unreachable!("8 bits were asked for") };
            if px.chunks_exact(4).any(|p| !matches!(p[3], 0 | 255)) {
                self.half.store(true, Ordering::Relaxed);
            }
        }
        let own;
        let mut counted = self.counted(&picture, self.clears(cel))?;
        let all = all.filter(|(_, colours)| counted.within(colours));
        let palette = match all {
            Some((palette, _)) => palette,
            None => {
                if counted.colours() == Some(257) && self.opaque(cel) {
                    // (256 colours and the one that is none: then nothing is left out.)
                    picture = self.drawn(cel, true)?;
                    counted = self.counted(&picture, false)?;
                }
                own = counted.choose(256, 1, self.cancel)?;
                &own
            }
        };
        let pixels = palette.draw(&Image::of(Pixels::Rich(&picture))?, 1, self.cancel, &|_| ())?;
        let [low, high] = time.to_le_bytes();
        let see = Some([if cel.clears { 8 } else { 4 }, low, high]);
        let place = gif::Place { at: [cel.part.x as u16, cel.part.y as u16], see, own: all.is_none(), whole: true };
        let mut out = Written::default();
        gif::frame(&place, palette, &pixels, cel.part.w as usize, 1, self.cancel, &|_| (), &mut out)?;
        Ok(out.bytes)
    }

    fn webp(&self, cel: &Cel) -> Result<Vec<u8>, Refusal> {
        let (part, opaque) = (cel.part, self.opaque(cel));
        let mut picture = self.taken(cel, true)?;
        // What is the same is left out, if there is any and it can be.
        let mut less = false;
        // (With loss a hole costs a mask, and saves little where it is small.)
        let worth = self.kind == Kind::Webp || 4 * cel.squares.iter().filter(|c| !**c).count() >= cel.squares.len();
        if let (Some(before), Samples::U8(px), true) = (&cel.before, &mut picture.samples, opaque && worth) {
            let row = part.w as usize * 4;
            for (y, to) in px.chunks_exact_mut(row).enumerate() {
                if self.kind == Kind::Lossy {
                    let of = y / SQUARE * (part.w as usize).div_ceil(SQUARE);
                    for (to, _) in to.chunks_mut(SQUARE * 4).zip(&cel.squares[of..]).filter(|(_, changed)| !**changed) {
                        to.fill(0);
                        less = true;
                    }
                } else {
                    let old = &before.px[self.place(part, y)..][..row];
                    for (to, _) in to.chunks_exact_mut(4).zip(old.chunks_exact(4)).filter(|(to, old)| to == old) {
                        to.fill(0);
                        less = true;
                    }
                }
            }
        }
        if less && self.kind == Kind::Lossy {
            crate::rich::change::calm_unseen(&mut picture, 1, self.cancel).map_err(failed)?;
        }
        let packed = |picture: &Picture| {
            let rows = Rows { picture, area: picture.whole() };
            webp::frame(&rows, self.settings, self.cancel).map_err(|stop| jpeg::refusal(stop, self.cancel))
        };
        let mut data = Vec::new();
        if less || !opaque {
            data = packed(&picture)?;
        }
        // (Without loss the holes may cost more than they save, as one colour more
        // than a palette holds. Only the two files tell.)
        if opaque && (!less || self.kind == Kind::Webp) {
            let whole = packed(&self.taken(cel, false)?)?;
            if !less || whole.len() < data.len() {
                (data, less) = (whole, false);
            }
        }
        if less || !opaque {
            self.see_through.store(true, Ordering::Relaxed);
        }
        let mut out = b"ANMF".to_vec();
        room::more(&mut out, 32 + data.len()).map_err(Refusal::Words)?;
        let three = |out: &mut Vec<u8>, n: u32| out.extend(&n.to_le_bytes()[..3]);
        out.extend((16 + data.len() as u32).to_le_bytes());
        for n in [part.x / 2, part.y / 2, part.w - 1, part.h - 1, cel.ms.min(0xFF_FFFF)] {
            three(&mut out, n);
        }
        // (It stays afterwards. 2: it takes the place of what was there, 0: it goes over that.)
        out.push(if less { 0 } else { 2 });
        out.extend(data);
        Ok(out)
    }

    fn png(&self, cel: &Cel, loops: u32) -> Result<Vec<u8>, Refusal> {
        let picture = self.taken(cel, self.alpha)?;
        let file = png::in_memory(&picture, self.tags.icc, self.tags.ppi, self.cancel)?;
        let mut out = Vec::new();
        room::more(&mut out, file.len() + self.details.len() + 100).map_err(Refusal::Words)?;
        if cel.number == 0 {
            out.extend(&file[..8]);
            let before = |c: &Chunk| !matches!(c.name, b"IDAT" | b"dfSL");
            chunks(&file).take_while(before).for_each(|c| out.extend(&file[c.at..c.at + c.data.len() + 12]));
            out.extend(self.details);
            out.extend(frame_count(1, loops)?);
        }
        // Each frame has two numbers: one to say where and how long, one for its data;
        // the first one's is the picture that other programs show.
        let number = (2 * cel.number).saturating_sub(1);
        let Rect { x, y, w, h } = cel.part;
        let [time, of] = seconds(cel.ms).map(u16::to_be_bytes);
        let place = [number, w, h, x, y].map(u32::to_be_bytes);
        // (It stays afterwards, and takes the place of what was there.)
        out.extend(chunk(b"fcTL", &[place.as_flattened(), &time, &of, &[0, 0]])?);
        let next = (number + 1).to_be_bytes();
        let mut parts: Vec<&[u8]> = chunks(&file).filter(|c| c.name == b"IDAT").map(|c| c.data).collect();
        let name = if cel.number == 0 {
            b"IDAT"
        } else {
            parts.insert(0, &next);
            b"fdAT"
        };
        let data = chunk(name, &parts)?;
        room::more(&mut out, data.len()).map_err(Refusal::Words)?;
        out.extend(data);
        Ok(out)
    }
}

/// `ms` as an APNG has it: a fraction of a second whose halves have 16 bits. Over 65.5 s
/// in lower terms if it goes in so, or else rounded down, to 10 ms (over 655 s: to 1 s).
fn seconds(ms: u32) -> [u16; 2] {
    let lowest = |by: &u32| ms % (1000 / by) == 0;
    let of = match ms {
        0..=0xFFFF => 1000,
        _ => [500, 250, 200, 125, 100, 50, 40, 25, 20, 10, 8, 5, 4, 2].into_iter().filter(lowest).find(|by| ms / (1000 / by) <= 0xFFFF).unwrap_or(if ms <= 0x9_FFFF { 100 } else { 1 }),
    };
    [(ms / (1000 / of)).min(0xFFFF) as u16, of as u16]
}

/// How far behind its source, in ms, a GIF makes up for.
const BEHIND: i64 = 50;

/// The time of a GIF's frame, in 1/100 s. What rounding took off or put on goes to
/// `late`, for the next. One that means "as fast as you can" stays that, and no
/// other becomes it: players take anything up to 1/100 s for it. (So a film of frames
/// under 20 ms runs slower than its source. That isn't made up for by a long frame
/// behind them, but for `BEHIND`.)
fn hundredths(ms: u32, late: &Cell<i64>) -> u16 {
    if ms <= TOO_SHORT_MS {
        return ms.div_ceil(10) as u16;
    }
    // (As many ms as the file is behind its source, or in front of it.)
    let due = ms as i64 + late.get();
    let time = ((due + 5).div_euclid(10)).clamp(2, 0xFFFF);
    late.set((due - time * 10).clamp(-BEHIND, 1000));
    time as u16
}

// -- A PNG's chunks ------------------------------------------------------------------

struct Chunk<'a> {
    /// Where it begins in the file, with its length.
    at: usize,
    name: &'a [u8; 4],
    data: &'a [u8],
}

/// Those of a PNG, or of a piece of one that begins with its signature.
fn chunks(file: &[u8]) -> impl Iterator<Item = Chunk<'_>> {
    let mut at = 8;
    std::iter::from_fn(move || {
        let (len, rest) = file.get(at..)?.split_first_chunk::<4>()?;
        let (name, rest) = rest.split_first_chunk::<4>()?;
        let data = rest.get(..u32::from_be_bytes(*len) as usize)?;
        let chunk = Chunk { at, name, data };
        at += data.len() + 12;
        Some(chunk)
    })
}

fn chunk(name: &[u8; 4], parts: &[&[u8]]) -> Result<Vec<u8>, Refusal> {
    wrap::chunk(name, parts).ok_or_else(|| Refusal::Words(Error::memory(crate::messages::NO_MEMORY_SAVE)))
}

fn frame_count(frames: u32, loops: u32) -> Result<Vec<u8>, Refusal> {
    chunk(b"acTL", &[&frames.to_be_bytes(), &loops.to_be_bytes()])
}

// -- What is new in each frame -------------------------------------------------------

/// A side of a WebP's squares.
const SQUARE: usize = 16;

impl Rect {
    /// In a WebP a part begins at steps of 2.
    fn even(self) -> Rect {
        let (x, y) = (self.x & !1, self.y & !1);
        Rect { x, y, w: self.w + self.x - x, h: self.h + self.y - y }
    }
}

/// Whether two pixels of a GIF are drawn alike.
#[inline(always)]
fn alike(a: &[u8], b: &[u8]) -> bool {
    match (a[3] < 128, b[3] < 128) {
        (false, false) => a[..3] == b[..3],
        (a, b) => a == b,
    }
}

/// A frame as it was read, or made of that.
struct Read {
    canvas: Arc<Canvas>,
    ms: u32,
    /// Outside of it nothing changed.
    changed: Rect,
}

/// The frames, compared one after the other.
struct Cels<'a> {
    film: &'a Film<'a>,
    frames: &'a mut dyn Frames,
    /// Read, and not given yet: some at once where they have to be made.
    read: VecDeque<Read>,
    ended: bool,
    number: u32,
    before: Option<Arc<Canvas>>,
    /// Some of `before` is cleared away.
    cleared: bool,
    /// Of a WebP with loss, the pixels that were written last.
    written: Vec<u8>,
}

impl<'a> Cels<'a> {
    fn new(film: &'a Film<'a>, frames: &'a mut dyn Frames) -> Cels<'a> {
        Cels { film, frames, read: VecDeque::new(), ended: false, number: 0, before: None, cleared: false, written: Vec::new() }
    }

    fn canvas(&self, px: Vec<u8>) -> Arc<Canvas> {
        Arc::new(Canvas { px, home: Arc::clone(&self.film.spare) })
    }

    /// A copy of a canvas.
    fn copy(&self, of: &[u8]) -> Result<Vec<u8>, Refusal> {
        let mut px = lock(&self.film.spare).pop().unwrap_or_default();
        px.clear();
        px.try_reserve_exact(of.len()).map_err(|_| Refusal::Words(Error::memory(crate::messages::NO_MEMORY_SAVE)))?;
        px.extend_from_slice(of);
        Ok(px)
    }

    /// Have `n` frames read, if there are so many.
    fn read(&mut self, n: usize) -> Result<(), Refusal> {
        if self.ended || self.read.len() >= n {
            return Ok(());
        }
        let film = self.film;
        let made = !film.cut.nothing();
        // (As many are made at once as there are threads.)
        let some = if made { film.threads } else { 1 };
        let mut came = Vec::new();
        while came.len() < some {
            let shown = match self.frames.next(film.cancel) {
                Ok(Some(shown)) => shown,
                Ok(None) => {
                    self.ended = true;
                    break;
                }
                Err(_) if cancelled(film.cancel) => return Err(Refusal::Cancelled),
                // (What can be read is saved, as it plays; but not over the file itself.)
                Err(e) if film.cut_short && self.number as usize + self.read.len() + came.len() > 0 && !matches!(e.kind, ErrorKind::Memory | ErrorKind::TooBig) => {
                    film.broken.store(true, Ordering::Relaxed);
                    self.ended = true;
                    break;
                }
                Err(e) => return Err(Refusal::Load(e)),
            };
            came.push((self.copy(self.frames.canvas())?, shown));
        }
        let [w, h] = film.size;
        if made {
            let slots: Vec<_> = came.iter_mut().map(|(px, _)| Mutex::new(px)).collect();
            run_tasks(slots.len(), film.threads, film.cancel, |i| {
                let mut px = lock(&slots[i]);
                **px = film.cut.of(std::mem::take(&mut **px), film.cancel)?;
                Ok(())
            })
            .map_err(failed)?;
        }
        for (px, shown) in came {
            let changed = if made { Rect { x: 0, y: 0, w, h } } else { shown.changed };
            let canvas = self.canvas(px);
            self.read.push_back(Read { canvas, ms: shown.ms, changed });
        }
        self.read(n)
    }

    fn next(&mut self) -> Result<Option<Cel>, Refusal> {
        // (Only a GIF has to know what comes next, and only where things can vanish.)
        let clears = self.film.kind == Kind::Gif && self.film.alpha;
        self.read(1 + clears as usize)?;
        let Some(Read { canvas, ms, changed }) = self.read.pop_front() else { return Ok(None) };
        let ([w, h], this) = (self.film.size, &canvas.px[..]);
        let whole = Rect { x: 0, y: 0, w, h };
        let before = self.before.take();
        let old = before.as_ref().map(|b| &b.px[..]);
        let within = if self.cleared || before.is_none() { whole } else { changed };
        let (mut part, mut squares) = (whole, Vec::new());
        match (old, self.film.kind) {
            (None, Kind::Lossy) => {
                self.written = room::copied(this).map_err(Refusal::Words)?;
                let n = (w as usize).div_ceil(SQUARE) * (h as usize).div_ceil(SQUARE);
                squares = room::collected(n, std::iter::repeat_n(true, n)).map_err(Refusal::Words)?;
            }
            (None, _) => {}
            (Some(_), Kind::Lossy) => (part, squares) = self.hardly(this, within)?,
            (Some(old), Kind::Gif) => part = differing(this, old, w, within, |a, b| !alike(a, b)),
            (Some(old), _) => part = differing(this, old, w, within, |a, b| a != b),
        }
        self.cleared = false;
        let mut after = Arc::clone(&canvas);
        if let Some(next) = self.read.front().filter(|_| clears) {
            let gone = differing(this, &next.canvas.px, w, next.changed, |a, b| a[3] >= 128 && b[3] < 128);
            if !gone.is_empty() {
                part = part.with(gone);
                let mut px = self.copy(this)?;
                for y in 0..part.h as usize {
                    px[self.film.place(part, y)..][..part.w as usize * 4].fill(0);
                }
                (after, self.cleared) = (self.canvas(px), true);
            }
        }
        if part.is_empty() {
            // (There is no frame of nothing.)
            (part, squares) = (Rect { x: 0, y: 0, w: 1, h: 1 }, vec![false]);
        }
        if self.film.kind == Kind::Webp {
            part = part.even();
        }
        self.before = Some(after);
        self.number += 1;
        Ok(Some(Cel { number: self.number - 1, this: canvas, before, part, squares, ms, clears: self.cleared }))
    }

    /// The part of a frame with loss, and its squares that changed so that one would
    /// see it, by libwebp's own measure for animations: the better the quality, the
    /// less it lets pass.
    fn hardly(&mut self, this: &[u8], within: Rect) -> Result<(Rect, Vec<bool>), Refusal> {
        let w = self.film.size[0];
        let fine = (self.film.settings.quality as f64 / 100.0).sqrt();
        let most = (31.0 * (1.0 - fine) + fine + 0.5) as i32;
        let near = |a: &[u8], b: &[u8]| a.iter().zip(b).fold(true, |near, (a, b)| near & ((*a as i32 - *b as i32).abs() <= most));
        let part = differing(this, &self.written, w, within, |a, b| !near(a, b)).even();
        // (The codec's squares begin where the part does.)
        let mut squares = Vec::new();
        room::more(&mut squares, (part.w as usize).div_ceil(SQUARE) * (part.h as usize).div_ceil(SQUARE)).map_err(Refusal::Words)?;
        let (right, down) = (part.x + part.w, part.y + part.h);
        for y in (part.y..down).step_by(SQUARE) {
            for x in (part.x..right).step_by(SQUARE) {
                let row = |y: u32| (y * w + x) as usize * 4..(y * w + right.min(x + SQUARE as u32)) as usize * 4;
                let rows = y..down.min(y + SQUARE as u32);
                // (Pixels at a time that the compiler makes one step of.)
                let same = |y: u32| this[row(y)].chunks(32).zip(self.written[row(y)].chunks(32)).all(|(a, b)| near(a, b));
                let changed = !rows.clone().all(same);
                if changed {
                    rows.for_each(|y| self.written[row(y)].copy_from_slice(&this[row(y)]));
                }
                squares.push(changed);
            }
        }
        // (Where pixels are see-through nothing is left out: all of it is written.)
        if self.film.alpha {
            let rows = (part.y..down).map(|y| (y * w + part.x) as usize * 4..(y * w + right) as usize * 4);
            if rows.clone().any(|row| this[row].chunks_exact(4).any(|p| p[3] != 255)) {
                rows.for_each(|row| self.written[row.clone()].copy_from_slice(&this[row]));
            }
        }
        Ok((part, squares))
    }
}

/// The smallest part that holds all pixels of `within` in which the canvases `a` and
/// `b`, `w` pixels wide, are `other`.
fn differing(a: &[u8], b: &[u8], w: u32, within: Rect, other: impl Fn(&[u8], &[u8]) -> bool) -> Rect {
    let Rect { x, y, w: wide, h } = within;
    let (mut left, mut right, mut top, mut down) = (wide as usize, 0, 0, 0);
    for k in 0..h {
        let start = ((y + k) as usize * w as usize + x as usize) * 4;
        let [a, b] = [a, b].map(|px| &px[start..start + wide as usize * 4]);
        if a == b {
            continue;
        }
        let differ = |(a, b): (&[u8], &[u8])| other(a, b);
        let Some(first) = a.chunks_exact(4).zip(b.chunks_exact(4)).position(differ) else { continue };
        // (There is one: at the latest this is the first.)
        let last = a.chunks_exact(4).zip(b.chunks_exact(4)).rposition(differ).unwrap_or(first);
        if right == 0 {
            top = k;
        }
        (left, right, down) = (left.min(first), right.max(last + 1), k + 1);
    }
    if right == 0 {
        return Rect::default();
    }
    Rect { x: x + left as u32, y: y + top, w: (right - left) as u32, h: down - top }
}

// -- One after the other, on all threads ---------------------------------------------

/// What `flow` has under way.
struct Way {
    /// What no thread is at yet, and whose turn it will be.
    waiting: VecDeque<(usize, Timed)>,
    /// From the one whose turn is next on, what is made.
    made: VecDeque<Option<Result<Vec<u8>, Refusal>>>,
    next: usize,
    threads: usize,
}

/// A frame, and its time in a GIF.
type Timed = (u16, Cel);

/// `work` on what `next` gives until there is no more, on `threads` threads, while
/// this one goes on with `next`. `put` gets what is made in its turn. No more than
/// twice as many are held as there are threads.
fn flow(
    threads: usize,
    cancel: &AtomicI32,
    next: &mut dyn FnMut() -> Result<Option<Timed>, Refusal>,
    work: &(dyn Fn(Timed) -> Result<Vec<u8>, Refusal> + Sync),
    put: &mut dyn FnMut(Vec<u8>) -> Result<(), Refusal>,
) -> Result<(), Refusal> {
    let way = Mutex::new(Way { waiting: VecDeque::new(), made: VecDeque::new(), next: 0, threads: 0 });
    let landed = Condvar::new();
    let done = |of: Timed| match cancelled(cancel) {
        true => Err(Refusal::Cancelled),
        false => catch_unwind(AssertUnwindSafe(|| work(of))).unwrap_or_else(|p| Err(Refusal::Words(panic_error(p)))),
    };
    let runner = || loop {
        let mut w = lock(&way);
        let Some((turn, of)) = w.waiting.pop_front() else {
            // (While it is locked: what comes from now on finds one thread fewer.)
            w.threads -= 1;
            return;
        };
        drop(w);
        let made = done(of);
        let mut w = lock(&way);
        let at = turn - w.next;
        w.made[at] = Some(made);
        drop(w);
        landed.notify_all();
    };
    if threads <= 1 {
        while let Some(of) = next()? {
            put(done(of)?)?;
        }
        return Ok(());
    }
    dfv_core::api::pool_for(threads).in_place_scope(|s| {
        let mut ended = false;
        let result = loop {
            let mut w = lock(&way);
            while matches!(w.made.front(), Some(None)) && (ended || w.made.len() >= 2 * threads) {
                w = landed.wait(w).unwrap_or_else(|p| p.into_inner());
            }
            if let Some(Some(_)) = w.made.front() {
                let made = w.made.pop_front().flatten();
                w.next += 1;
                drop(w);
                match made.map(|made| made.and_then(&mut *put)) {
                    Some(Err(e)) => break Err(e),
                    _ => continue,
                }
            }
            drop(w);
            if ended {
                break Ok(());
            }
            match next() {
                Err(e) => break Err(e),
                Ok(None) => ended = true,
                Ok(Some(of)) => {
                    let mut w = lock(&way);
                    let turn = w.next + w.made.len();
                    w.made.push_back(None);
                    w.waiting.push_back((turn, of));
                    if w.threads < threads {
                        w.threads += 1;
                        s.spawn(|_| runner());
                    }
                }
            }
        };
        if result.is_err() {
            lock(&way).waiting.clear();
        }
        result
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times() {
        // 60 frames a second and a last one of a second: that stays nearly as long.
        let late = Cell::new(0);
        let film: Vec<u16> = [16; 119].into_iter().chain([1000]).map(|ms| hundredths(ms, &late)).collect();
        assert_eq!((&film[..119], film[119]), (&[2u16; 119][..], 95));
        // What rounding took off comes back.
        let late = Cell::new(0);
        assert_eq!((0..300).map(|_| hundredths(33, &late) as u32).sum::<u32>(), 990);
        for (ms, want) in [(0, [0, 1000]), (65_535, [65_535, 1000]), (70_000, [35_000, 500]), (70_005, [14_001, 200]), (70_019, [7001, 100])] {
            assert_eq!(seconds(ms), want, "{ms}");
        }
        assert_eq!([seconds(700_500), seconds(700_501), seconds(u32::MAX)], [[35_025, 50], [700, 1], [65_535, 1]]);
    }
}
