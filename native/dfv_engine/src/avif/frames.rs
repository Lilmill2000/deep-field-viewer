//! The frames of an AVIF sequence (`anim`, P6-F8b): the pictures of its track,
//! one after the other by a decoder that keeps what it has seen, with those of
//! the track of their transparency beside it. They become pixels as the still
//! picture's do (`yuv.rs`), but for the page.

use super::*;
use crate::anim::{self, Info, Rect, Shown, Times};
use crate::isobmff::{At, Samples};
use crate::room;

/// The frames of an AVIF sequence.
pub(crate) struct AvifFrames {
    /// Of the colours and the transparency. (Before what they read: they go first.)
    decoders: [Option<Decoder<'static>>; 2],
    data: Mapped,
    picture: Picture,
    tracks: [Option<Samples>; 2],
    /// Where each stands.
    at: [At; 2],
    threads: usize,
    workers: usize,
    info: Info,
    px: Vec<u8>,
    times: Times,
}

// SAFETY: dav1d's context may be used from any thread, one at a time; what it
// reads comes along.
unsafe impl Send for AvifFrames {}

/// How many pictures at a time a decoder has: the eight that later ones may be
/// made from, the one it works on and the one it gave.
const HELD: u128 = 10;

/// And what it takes itself, by its threads.
const DECODER: u64 = 6 << 20;
const THREAD: u64 = 2 << 20;

fn broken() -> Error {
    Error::damaged(messages::damaged_said("its animation breaks off"))
}

impl AvifFrames {
    /// The frames of this AVIF; None when it has fewer than two whole ones.
    pub(crate) fn read(data: Mapped, budget: Budget) -> Result<Option<AvifFrames>, Error> {
        // (Brands and all as the still picture is found: `Picture::read`.)
        if data.get(8..12) != Some(b"avis") {
            return Ok(None);
        }
        let Ok(found) = Tracks::find(&data) else { return Ok(None) };
        let Ok(picture) = found.picture(&data, &|_, _| true) else { return Ok(None) };
        let tracks = found.samples();
        // (As for `Picture::moves`: a track whose tables can't be used plays nothing.)
        if tracks[0].is_none() || picture.alpha.is_some() && tracks[1].is_none() {
            return Ok(None);
        }
        let (mut frames, mut largest) = (u32::MAX, 0);
        for t in tracks.iter().flatten() {
            let (mut at, mut n) = (At::default(), 0);
            while let Ok(Some(s)) = t.next(&data, &mut at) {
                (n, largest) = (n + 1, largest.max(s.data.1 - s.data.0));
            }
            frames = frames.min(n);
        }
        if frames < 2 {
            return Ok(None);
        }
        let layers = [Some(&picture.colour), picture.alpha.as_ref()];
        let samples: u128 = layers.iter().flatten().map(|l| l.bytes() / if l.stream.format.bits > 8 { 2 } else { 1 }).sum();
        let (_, threads) = decoders(budget.workers, 1, samples, largest as u128);
        let beside: u128 = layers.iter().flatten().map(|l| l.bytes() * HELD + u128::from(DECODER + THREAD * threads as u64)).sum();
        let (w, h) = (picture.place.size.0 as u32, picture.place.size.1 as u32);
        anim::fits("AVIF", w, h, beside as u64, budget)?;
        let info = Info {
            width: w,
            height: h,
            frames: Some(frames),
            loops: tracks[0].as_ref().map_or(0, |t| t.plays),
            alpha: picture.alpha.is_some(),
            turn: 1,
            icc: picture.icc.as_deref().map(crate::room::profile),
        };
        Ok(Some(AvifFrames {
            decoders: [None, None],
            data,
            tracks,
            at: Default::default(),
            threads,
            workers: budget.workers,
            picture,
            info,
            px: Vec::new(),
            times: Times::default(),
        }))
    }

    /// The next picture of track `which`, and how long it is shown.
    fn picture(&mut self, which: usize) -> Result<Option<(Frame, f64)>, Failed> {
        let bad = |why: &str| Failed::Bad(why.to_string());
        let (Some(track), Some(layer)) = (&self.tracks[which], if which == 0 { Some(&self.picture.colour) } else { self.picture.alpha.as_ref() }) else {
            return Err(bad("a track is missing"));
        };
        let Some(s) = track.next(&self.data, &mut self.at[which]).map_err(|e| Failed::Bad(e.to_string()))? else { return Ok(None) };
        // SAFETY: the decoders are let go before the file, whose bytes stay
        // where they are (`data`: a mapping, or a Vec's).
        let coded = unsafe { &*(&self.data[s.data.0..s.data.1] as *const [u8]) };
        let open = &mut self.decoders[which];
        let decoder = match open {
            Some(d) => d,
            None => open.insert(Decoder::open(self.threads, layer.tile, layer.point, layer.shown)?),
        };
        let frame = decoder.go_on(Cow::Borrowed(coded))?;
        let ((w, h), (tw, th)) = (frame.size(), layer.tile);
        if frame.format() != layer.stream.format || w > tw || h > th {
            return Err(bad("a picture's data is not what its header says"));
        }
        let frame = if (w, h) == (tw, th) { frame } else { frame.scaled(layer.tile)? };
        Ok(Some((frame, s.ticks as f64 * 1000.0 / f64::from(track.per_second))))
    }

    /// The next frame into `px`: how long it is shown.
    fn frame(&mut self, cancel: &AtomicI32) -> Result<Option<f64>, Failed> {
        let Some((colours, lasts)) = self.picture(0)? else { return Ok(None) };
        let cover = match self.picture.alpha {
            Some(_) if cancel.load(Ordering::Acquire) == 0 => match self.picture(1)? {
                Some((frame, _)) => Some(frame),
                None => return Ok(None),
            },
            _ => None,
        };
        // (Rust ends in a panic where the threads that turn it into pixels can't
        // be started: the room for them is seen to be there, and given back.)
        drop(anim::room(4 << 20).map_err(|_| Failed::Memory)?);
        let (lit, sheet);
        let out: &dyn Out = if self.picture.light.is_some() {
            lit = lit::Lit::<4>::new(&self.picture, self.picture.place, &mut self.px);
            lit.as_ref().expect("it has a curve")
        } else {
            sheet = Sheet { canvas: Canvas::of(&mut self.px, self.picture.place) };
            &sheet
        };
        let job = Job::new(&self.picture, &self.data, out, cancel, self.workers, &Unheard).map_err(|_| Failed::Memory)?;
        for (which, frame) in [Some(colours), cover].into_iter().enumerate() {
            if let Some(frame) = frame {
                job.landed(which, 0, frame);
            }
        }
        Ok(Some(lasts))
    }
}

/// RGBA, 8 bit, not premultiplied.
struct Sheet<'a> {
    canvas: Canvas<'a, 4>,
}

impl Out for Sheet<'_> {
    fn convert(&self, job: &Job, x: Range<usize>, y: Range<usize>) {
        let deep = job.p.colour.stream.format.bits > 8;
        let p = job.p;
        let (colours, alpha) = job.tiles();
        let alpha = alpha.map(|a| (levels(a.layer.stream.format.bits, a.layer.stream.full_range), a));
        let (mut uv, mut rgb, mut cover) = (Vec::new(), Vec::new(), Vec::new());
        if !(room::had(&mut uv, 2 * x.len() + 8) && room::had(&mut rgb, 3 * x.len()) && room::had(&mut cover, x.len())) {
            return;
        }
        rgb.resize(3 * x.len(), 0);
        cover.resize(x.len(), 255);
        let line = |y: usize, out: &mut [u8]| {
            if deep {
                colours.line::<u16>(p, x.clone(), y, &mut uv, &mut rgb);
            } else {
                colours.line::<u8>(p, x.clone(), y, &mut uv, &mut rgb);
            }
            match &alpha {
                Some((levels, a)) if a.layer.stream.format.bits > 8 => a.opacity::<u16>(levels, x.clone(), y, &mut cover),
                Some((levels, a)) => a.opacity::<u8>(levels, x.clone(), y, &mut cover),
                None => {}
            }
            for ((d, &[r, g, b]), &a) in out.as_chunks_mut::<4>().0.iter_mut().zip(rgb.as_chunks::<3>().0).zip(&cover) {
                *d = [r, g, b, a];
            }
            if p.premultiplied {
                out.as_chunks_mut::<4>().0.iter_mut().for_each(|p| *p = divided(*p));
            }
        };
        // SAFETY: each row is given out once, and its tasks part it (`Out::convert`).
        unsafe { self.canvas.put(x.clone(), y, line) }
    }
}

/// A pixel whose colours are multiplied by its opacity, without that: such that
/// on the page it is what `on_page` makes of it.
fn divided([r, g, b, a]: [u8; 4]) -> [u8; 4] {
    let of = |c: u8| match u32::from(a) {
        0 => 0,
        n => ((u32::from(c.min(a)) * 255 + n / 2) / n) as u8,
    };
    [of(r), of(g), of(b), a]
}

impl anim::Source for AvifFrames {
    fn info(&self) -> &Info {
        &self.info
    }

    /// `cancel` is asked between the coded pictures and between the rows
    /// turned into pixels, as for the still picture.
    fn step(&mut self, cancel: &AtomicI32) -> Result<Option<Shown>, Error> {
        let cancelled = || cancel.load(Ordering::Acquire) != 0;
        if cancelled() {
            return Err(Error::cancelled());
        }
        if self.px.is_empty() {
            self.px = anim::zeroed(self.info.width as usize * self.info.height as usize * 4)?;
        }
        let got = self.frame(cancel);
        if cancelled() {
            return Err(Error::cancelled());
        }
        let whole = Rect { x: 0, y: 0, w: self.info.width, h: self.info.height };
        match got {
            Ok(lasts) => Ok(lasts.map(|ms| Shown { ms: self.times.next(ms), changed: whole })),
            Err(Failed::Memory) => Err(Error::memory(messages::NO_MEMORY_TO_READ)),
            Err(Failed::Bad(_)) => Err(broken()),
        }
    }

    fn canvas(&self) -> &[u8] {
        &self.px
    }

    fn rewind(&mut self) {
        // (An error leaves a decoder in the middle of something.)
        (self.decoders, self.at, self.times) = ([None, None], Default::default(), Times::default());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_was_multiplied_looks_the_same_on_the_page() {
        for a in 0..=255u8 {
            for c in 0..=a {
                let (mut was, [r, _, _, _]) = ([c; 3], divided([c, c, c, a]));
                let mut now = [r; 3];
                on_page(&mut was, a, true);
                on_page(&mut now, a, false);
                assert_eq!(was, now, "{c} at {a}");
            }
        }
    }
}
