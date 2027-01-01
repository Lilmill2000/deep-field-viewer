//! The frames of an APNG (`anim`, P6-F8b), named .png or .apng. Each is a PNG
//! of its own but for its wrapping: that is put about its data, and dfv_core
//! decodes it as it decodes the still picture, so a frame's pixels are the
//! still's. What becomes of them on the canvas is what the specification says
//! and browsers do.
//!
//! A picture that comes before the first `fcTL` is no part of the film: it is
//! the still that is shown and saved. As browsers have it too, a first frame
//! that is to be disposed of by what was there before leaves nothing.

use std::ops::Range;
use std::sync::atomic::{AtomicI32, Ordering};

use dfv_core::api::{self, PngInto, PngMore};

use super::{apng, be32, chunks_before_idat, exif_facts, libpng_icc, png_decode_threads, png_decode_work, rich, SIG};
use crate::anim::{self, After, Alpha, Canvas, Info, Rect, Shown, Times};
use crate::budget::Budget;
use crate::error::Error;
use crate::mapped::Mapped;
use crate::messages;
use crate::room;
use crate::sniff::Kind;
use crate::work::png_threads;
use crate::{PAGE, RAM_SHARE};

/// The frames of an APNG.
pub(crate) struct ApngFrames {
    data: Mapped,
    info: Info,
    /// How many frames `acTL` tells, and how many were drawn.
    told: u32,
    drawn: u32,
    /// The chunk to go on with.
    at: usize,
    /// What the pixels hold beside 8-bit RGB.
    more: Option<PngMore>,
    /// IHDR, PLTE and tRNS as they lie in the file: what comes before every frame's data.
    head: Vec<u8>,
    /// A frame as a PNG file, and its pixels (of 16 bits where they have an opacity too).
    png: Vec<u8>,
    px: Vec<u8>,
    deep: Vec<u16>,
    canvas: Canvas,
    /// The frame before: where it is, what becomes of it, and what it covers.
    before: Option<(Rect, After)>,
    covered: Vec<u8>,
    times: Times,
    workers: usize,
}

/// A frame as its `fcTL` has it, with its data.
struct Frame {
    at: Rect,
    /// In milliseconds.
    lasts: f64,
    after: After,
    over: bool,
    /// Its data's bytes, and the chunks they are in.
    bytes: usize,
    chunks: Range<usize>,
}

/// What comes next in the file.
enum Next {
    Frame(Frame),
    End,
    /// The file ends too soon, or it says what can't be.
    Broken,
}

/// The chunk at `at`, if all of it is there: its name, body, and the next one's place.
fn chunk(data: &[u8], at: usize) -> Option<(&[u8; 4], Range<usize>, usize)> {
    let head = data.get(at..at.checked_add(8)?)?;
    let end = (at + 8).checked_add(be32(head) as usize)?;
    (end.checked_add(4)? <= data.len()).then_some((head[4..8].try_into().unwrap(), at + 8..end, end + 4))
}

/// `fcTL` of a picture of `size`; None: it breaks the rules.
fn control(b: &[u8], size: (u32, u32)) -> Option<Frame> {
    if b.len() != 26 {
        return None;
    }
    let [w, h, x, y] = [4, 8, 12, 16].map(|k| be32(&b[k..]));
    let at = Rect { x, y, w, h };
    if at.is_empty() || x.checked_add(w)? > size.0 || y.checked_add(h)? > size.1 {
        return None;
    }
    let part = |k: usize| f64::from(u16::from_be_bytes([b[k], b[k + 1]]));
    let after = [After::Stays, After::Clear, After::Back].get(usize::from(b[24])).copied()?;
    let lasts = part(20) * 1000.0 / if part(22) == 0.0 { 100.0 } else { part(22) };
    Some(Frame { at, lasts, after, over: b[25] == 1, bytes: 0, chunks: 0..0 }).filter(|_| b[25] < 2)
}

/// The next frame from the chunk at `at` on.
fn next(data: &[u8], mut at: usize, size: (u32, u32)) -> Next {
    let mut frame: Option<Frame> = None;
    loop {
        let begun = frame.as_ref().is_some_and(|f| f.bytes > 0);
        let Some((tag, body, end)) = chunk(data, at) else {
            // (Whole, if it is not its own data that is cut short.)
            let more = data.get(at + 4..at + 8).is_some_and(|t| matches!(t, b"IDAT" | b"fdAT"));
            return match frame {
                Some(f) if begun && !more => Next::Frame(f),
                _ => Next::Broken,
            };
        };
        match (tag, &mut frame) {
            (b"fcTL" | b"IEND", Some(_)) if begun => return Next::Frame(frame.unwrap()),
            (b"IEND", None) => return Next::End,
            (b"fcTL", None) => match control(&data[body], size) {
                Some(f) => frame = Some(f),
                None => return Next::Broken,
            },
            (b"fcTL" | b"IEND", Some(_)) => return Next::Broken,
            (b"IDAT" | b"fdAT", Some(f)) => {
                let still = tag == b"IDAT";
                if still && (f.at.w, f.at.h) != size || !still && body.len() < 4 {
                    return Next::Broken;
                }
                if !begun {
                    f.chunks.start = at;
                }
                f.bytes += body.len() - if still { 0 } else { 4 };
                f.chunks.end = end;
            }
            _ => {}
        }
        at = end;
    }
}

/// Whether two frames at least can be played, of a file whose `acTL` tells more than one.
pub(super) fn moves(data: &[u8]) -> bool {
    let Ok(head) = api::png_probe(data) else { return false };
    let size = (head.width, head.height);
    matches!(next(data, SIG.len(), size), Next::Frame(f) if matches!(next(data, f.chunks.end, size), Next::Frame(_)))
}

fn broken() -> Error {
    Error::damaged(messages::damaged_said("its animation breaks off"))
}

impl ApngFrames {
    /// The frames of this PNG; None when it has fewer than two whole ones.
    pub(crate) fn read(file: Mapped, kind: Kind, budget: Budget) -> Result<Option<ApngFrames>, Error> {
        let before = chunks_before_idat(&file);
        if before.frames < 2 {
            return Ok(None);
        }
        // What the still picture's road makes of these chunks (`plan_any_png`).
        let trns = |data: &[u8]| before_data(data).any(|(tag, _)| tag == b"tRNS");
        let reader = match kind {
            Kind::Apng if before.exif.is_some() || !before.iccp.is_empty() || trns(&file) => apng::reader(&file),
            Kind::Apng => apng::Reader::Imagecodecs { drop: None },
            _ => apng::Reader::Libvips { cut: false },
        };
        let turn = || exif_facts(before.exif.as_deref()).0;
        let probe = api::png_probe(&file).map_err(rich::said)?;
        let (w, h) = (probe.width, probe.height);
        let (drop, turn, icc) = match reader {
            apng::Reader::Imagecodecs { drop } => (drop, 1, None),
            apng::Reader::Pillow { drop, icc, grey16 } => (drop, turn(), icc.filter(|_| !grey16)),
            apng::Reader::Libvips { .. } => (None, turn(), libpng_icc(&file, &before.iccp, !matches!(probe.color_type, 0 | 4))),
        };
        let data = match drop {
            Some(drop) => Mapped::from_vec(apng::without(&file, &drop)?),
            None => file,
        };
        let more = api::png_more(&data).map_err(rich::said)?;
        let see_through = more.is_some_and(|m| m.alpha);

        let mut alpha = Alpha::new(w, h);
        let (mut at, mut frames, mut store, mut bytes) = (SIG.len(), 0, 0u64, 0);
        while let Next::Frame(f) = next(&data, at, (w, h)) {
            let after = if frames == 0 && f.after == After::Back { After::Clear } else { f.after };
            alpha.frame(f.at, see_through, !f.over, after);
            let px = u64::from(f.at.w) * u64::from(f.at.h);
            // (`draw`'s and `step`'s: the pixels, and what is under them.)
            store = store.max(px * pixel(more) as u64 + if after == After::Back { px * 4 } else { 0 });
            bytes = bytes.max(f.bytes);
            (at, frames) = (f.chunks.end, frames + 1);
            if frames == before.frames {
                break;
            }
        }
        if frames < 2 {
            return Ok(None);
        }
        let beside = store + bytes as u64;
        anim::fits("PNG", w, h, beside + png_decode_work(1) as u64, budget)?;
        let room = budget.ram as f64 * RAM_SHARE - w as f64 * h as f64 * 4.0 - beside as f64;
        let mut head = Vec::new();
        for (_, r) in before_data(&data).filter(|(tag, _)| matches!(*tag, b"IHDR" | b"PLTE" | b"tRNS")) {
            room::more(&mut head, r.len())?;
            head.extend_from_slice(&data[r]);
        }
        let info = Info { width: w, height: h, frames: Some(frames), loops: before.plays, alpha: alpha.alpha, turn, icc };
        Ok(Some(ApngFrames {
            told: before.frames,
            drawn: 0,
            at: SIG.len(),
            more,
            head,
            png: Vec::new(),
            px: Vec::new(),
            deep: Vec::new(),
            canvas: Canvas::new(&info),
            before: None,
            covered: Vec::new(),
            times: Times::default(),
            workers: png_decode_threads(room, budget.workers),
            data,
            info,
        }))
    }

    /// `f` as a PNG file, in `png`.
    fn wrap(&mut self, f: &Frame) -> Result<(), Error> {
        self.png.clear();
        self.png.try_reserve(SIG.len() + self.head.len() + f.bytes + 24).map_err(|_| Error::memory(messages::NO_MEMORY_TO_READ))?;
        let png = &mut self.png;
        png.extend_from_slice(SIG);
        png.extend_from_slice(&self.head);
        // (IHDR comes first: its size is the frame's now.)
        png[16..20].copy_from_slice(&f.at.w.to_be_bytes());
        png[20..24].copy_from_slice(&f.at.h.to_be_bytes());
        let sum = apng::crc32(b"IHDR", &png[16..29]);
        png[29..33].copy_from_slice(&sum.to_be_bytes());
        let mut put = |tag: &[u8; 4], parts: &mut dyn FnMut(&mut Vec<u8>)| {
            let from = png.len();
            png.extend_from_slice(&[0; 4]);
            png.extend_from_slice(tag);
            parts(png);
            let len = (png.len() - from - 8) as u32;
            png[from..from + 4].copy_from_slice(&len.to_be_bytes());
            let sum = apng::crc32(tag, &png[from + 8..]);
            png.extend_from_slice(&sum.to_be_bytes());
        };
        put(b"IDAT", &mut |png| {
            let mut at = f.chunks.start;
            while let Some((tag, body, end)) = chunk(&self.data, at).filter(|_| at < f.chunks.end) {
                match tag {
                    b"IDAT" => png.extend_from_slice(&self.data[body]),
                    b"fdAT" => png.extend_from_slice(&self.data[body.start + 4..body.end]),
                    _ => {}
                }
                at = end;
            }
        });
        put(b"IEND", &mut |_| {});
        Ok(())
    }

    /// Decode `f` and lay it into the canvas; `over` what is there, or in its place.
    fn draw(&mut self, f: &Frame, over: bool, cancel: &AtomicI32) -> Result<(), Error> {
        // (A PNG's chunk is no longer than this.)
        if f.bytes > i32::MAX as usize {
            return Err(broken());
        }
        self.wrap(f)?;
        let (w, h, n) = (f.at.w, f.at.h, f.at.w as usize * f.at.h as usize);
        let threads = png_threads((n * pixel(self.more)) as u64, self.workers) as i32;
        // (dfv_core ends the program where it can't have its tables: the room for
        // them is seen to be there, and given back.)
        let work = || anim::room((threads as usize + 1) * (4 << 20)).map(drop);
        // The opacity is asked for where there is one; else RGB, as the still picture is.
        let alpha = self.more.filter(|m| m.alpha);
        let rich = |into: PngInto, at: (usize, isize, isize), more: PngMore| {
            work()?;
            api::png_decode_rich(None, &self.png, into, at, w, h, more, threads, cancel).map(drop).map_err(rich::said)
        };
        let row = w as usize;
        match alpha {
            Some(m) if !m.sixteen && !over => {
                let cw = self.canvas.w as usize;
                return rich(PngInto::U8(&mut self.canvas.px), (f.at.y as usize * cw + f.at.x as usize, 1, cw as isize), m);
            }
            Some(m) if !m.sixteen => {
                grown(&mut self.px, n * 4)?;
                rich(PngInto::U8(&mut self.px[..n * 4]), (0, 1, row as isize), m)?;
            }
            Some(m) => {
                grown(&mut self.deep, n * 4)?;
                rich(PngInto::U16(&mut self.deep[..n * 4]), (0, 1, row as isize), m)?;
            }
            None => {
                grown(&mut self.px, n * 3)?;
                work()?;
                let px = &mut self.px[..n * 3];
                api::png_decode(&self.png, px, row * 3, w, h, PAGE, threads, h as i32, cancel, &mut |_, _| false).map_err(|(e, _)| rich::said(e))?;
            }
        }
        for y in 0..h as usize {
            let line = self.canvas.row(f.at, y).as_chunks_mut::<4>().0;
            match alpha {
                None => line.iter_mut().zip(self.px[y * row * 3..].as_chunks::<3>().0).for_each(|(d, &[r, g, b])| *d = [r, g, b, 255]),
                Some(m) if m.sixteen => {
                    // (The high bytes, as the still picture has them.)
                    let from = self.deep[y * row * 4..].as_chunks::<4>().0;
                    line.iter_mut().zip(from).for_each(|(d, s)| lay(s.map(|v| (v >> 8) as u8), d, over));
                }
                Some(_) => line.iter_mut().zip(self.px[y * row * 4..].as_chunks::<4>().0).for_each(|(d, s)| lay(*s, d, over)),
            }
        }
        Ok(())
    }
}

/// The chunks before the picture's data: their names, and where they lie whole.
fn before_data(data: &[u8]) -> impl Iterator<Item = (&[u8; 4], Range<usize>)> {
    let mut at = SIG.len();
    std::iter::from_fn(move || {
        let (tag, _, end) = chunk(data, at).filter(|c| c.0 != b"IDAT")?;
        Some((tag, std::mem::replace(&mut at, end)..end))
    })
}

/// Bytes of a pixel as `draw` has it decoded.
fn pixel(more: Option<PngMore>) -> usize {
    more.filter(|m| m.alpha).map_or(3, PngMore::size)
}

/// `v` made to hold `n`; what it held is let go first.
fn grown<T: Copy + Default>(v: &mut Vec<T>, n: usize) -> Result<(), Error> {
    if v.len() < n {
        *v = Vec::new();
        v.try_reserve_exact(n).map_err(|_| Error::memory(messages::NO_MEMORY_TO_READ))?;
        v.resize(n, T::default());
    }
    Ok(())
}

/// Pixel `s` in the place of `d`, or `over` it: neither is multiplied by its
/// opacity. (Rounded down, as in apngdis, OpenCV and imagecodecs.)
#[inline(always)]
fn lay(s: [u8; 4], d: &mut [u8; 4], over: bool) {
    if !over || s[3] == 255 {
        *d = s;
    } else if s[3] != 0 {
        let (a, below) = (u32::from(s[3]) * 255, (255 - u32::from(s[3])) * u32::from(d[3]));
        let all = a + below;
        for k in 0..3 {
            d[k] = ((u32::from(s[k]) * a + u32::from(d[k]) * below) / all) as u8;
        }
        d[3] = (all / 255) as u8;
    }
}

impl anim::Source for ApngFrames {
    fn info(&self) -> &Info {
        &self.info
    }

    fn step(&mut self, cancel: &AtomicI32) -> Result<Option<Shown>, Error> {
        if cancel.load(Ordering::Relaxed) != 0 {
            return Err(Error::cancelled());
        }
        if self.drawn == self.told {
            return Ok(None);
        }
        let mut f = match next(&self.data, self.at, (self.info.width, self.info.height)) {
            Next::Frame(f) => f,
            Next::End => return Ok(None),
            Next::Broken => return Err(broken()),
        };
        let first = self.drawn == 0;
        let mut gone = Rect::default();
        match self.before.take() {
            _ if first => {
                self.canvas.begin()?;
                gone = self.canvas.whole();
                if f.after == After::Back {
                    f.after = After::Clear;
                }
            }
            Some((r, After::Clear)) => {
                self.canvas.clear(r);
                gone = r;
            }
            Some((r, After::Back)) => {
                let row = r.w as usize * 4;
                (0..r.h as usize).for_each(|y| self.canvas.row(r, y).copy_from_slice(&self.covered[y * row..][..row]));
                gone = r;
            }
            _ => {}
        }
        if f.after == After::Back {
            let row = f.at.w as usize * 4;
            grown(&mut self.covered, row * f.at.h as usize)?;
            self.covered.chunks_exact_mut(row).take(f.at.h as usize).enumerate().for_each(|(y, to)| to.copy_from_slice(self.canvas.row(f.at, y)));
        }
        self.draw(&f, f.over && !first, cancel)?;
        (self.at, self.drawn) = (f.chunks.end, self.drawn + 1);
        self.before = Some((f.at, f.after));
        Ok(Some(Shown { ms: self.times.next(f.lasts), changed: gone.with(f.at) }))
    }

    fn canvas(&self) -> &[u8] {
        &self.canvas.px
    }

    fn rewind(&mut self) {
        (self.at, self.drawn, self.before, self.times) = (SIG.len(), 0, None, Times::default());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pixel_over_another_is_less_than_a_level_off() {
        let mut worst = 0.0f64;
        for (i, (a, b)) in (0..256u32).flat_map(|a| (0..256u32).map(move |b| (a, b))).enumerate() {
            let (s, under) = ((i * 7 % 256) as u8, (i * 31 % 256) as u8);
            let mut d = [under, 0, 255, b as u8];
            lay([s, 255, 255, a as u8], &mut d, true);
            let (fa, fb) = (a as f64 / 255.0, b as f64 / 255.0);
            let all = fa + (1.0 - fa) * fb;
            worst = worst.max((d[3] as f64 - all * 255.0).abs());
            if a > 0 {
                worst = worst.max((d[0] as f64 - (s as f64 * fa + under as f64 * (1.0 - fa) * fb) / all).abs());
                assert_eq!(d[2], 255);
            }
        }
        assert!(worst < 1.0, "{worst}");
        let mut d = [1, 2, 3, 4];
        lay([9, 9, 9, 0], &mut d, true);
        assert_eq!(d, [1, 2, 3, 4]);
        lay([9, 9, 9, 0], &mut d, false);
        assert_eq!(d, [9, 9, 9, 0]);
    }
}
