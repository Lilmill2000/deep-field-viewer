//! The frames of a moving picture, one after the other: GIF and WebP by item
//! F8 (`small::nsgif`, `small::webp`), APNG, AVIF and JPEG XL by F8b
//! (`png::frames`, `avif::frames`, `jxl::frames`). The player (V14) shows them
//! and F15 writes them.
//!
//! The reader has the canvas. It draws a frame over the one before, only where
//! it changes, and says where that is ([`Shown::changed`]): a player turns that
//! part into what it shows and no more, a writer writes that part. Held are the
//! canvas, room for one frame beside it, and the file's mapping; never a list
//! of the frames. A reader is `Send`, so a player reads a frame ahead on a
//! thread of its own: `next`, copy the changed part, wait until it is due.
//!
//! What a frame looks like is what browsers make of it, which is Pillow's
//! picture but for a few files that Pillow shows wrongly (PHASE6_DESIGN 6.2,
//! the note on F8).

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::sync::atomic::AtomicI32;

use crate::avif::frames::AvifFrames;
use crate::budget::Budget;
use crate::error::Error;
use crate::jxl::frames::JxlFrames;
use crate::mapped::{Mapped, Reading};
use crate::messages;
use crate::png::frames::ApngFrames;
use crate::small::nsgif::GifFrames;
use crate::small::webp::WebpFrames;
use crate::sniff::Kind;
use crate::work::{or_no_memory, panic_error, unless_no_memory};
use crate::RAM_SHARE;

/// What is known of a moving picture before its first frame is drawn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Info {
    /// The canvas, as stored (`turn` not applied). It can be larger than the
    /// still picture (`Header`): a GIF's still is only as large as its first
    /// frame reaches when libnsgif doesn't believe the screen's size (six old
    /// ones, 640 x 480 and so on, and any with a side of 0 or over 2,048).
    pub width: u32,
    pub height: u32,
    /// How many whole frames there are, when the file says it without being
    /// decoded. (Of a JPEG XL the last one may be cut short.)
    pub frames: Option<u32>,
    /// How often it plays, the first time counted; 0: for ever.
    pub loops: u32,
    /// Some pixels may be see-through. If not, every one has opacity 255.
    pub alpha: bool,
    /// The way up, as `Header::turn` (1: as stored).
    pub turn: u8,
    pub icc: Option<Vec<u8>>,
}

/// A part of the canvas, in pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// The frame `next` has drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shown {
    /// How long it is shown, in milliseconds, as the file says it: for a
    /// writer. A player asks `play_ms`.
    pub ms: u32,
    /// All pixels outside are as the frame before left them. The first frame
    /// changes the whole canvas; a frame may change nothing (`w` and `h` 0).
    pub changed: Rect,
}

/// Up to this many milliseconds a file means "as fast as you can", and is
/// played at `UNSAID_MS` instead: so do all browsers, for every kind of file
/// (Chrome, Firefox and Safari alike), and the makers count on it.
pub const TOO_SHORT_MS: u32 = 10;
pub const UNSAID_MS: u32 = 100;

impl Shown {
    /// How long a player shows the frame.
    pub fn play_ms(&self) -> u32 {
        if self.ms <= TOO_SHORT_MS {
            UNSAID_MS
        } else {
            self.ms
        }
    }
}

/// A moving picture, read from its first frame to its last.
pub trait Frames: Send {
    fn info(&self) -> &Info;

    /// Draw the next frame onto the canvas; None after the last one, with the
    /// canvas as it was. `cancel` (not 0) stops it early.
    ///
    /// An error is given when the frames that are whole have been: again and
    /// again until `rewind`, and the canvas then holds no frame. A player goes
    /// on with the frames it had, as at the end.
    fn next(&mut self, cancel: &AtomicI32) -> Result<Option<Shown>, Error>;

    /// The canvas with the frame `next` gave last: RGBA, 8 bit, not
    /// premultiplied, `width * height * 4` bytes; empty before the first.
    fn canvas(&self) -> &[u8];

    /// Back to before the first frame.
    fn rewind(&mut self);
}

/// The frames of the file, or None when it holds a single picture (or is of a
/// kind whose frames aren't read yet). Nothing is drawn yet, and the canvas
/// not taken; one that wouldn't fit in `budget` is refused.
pub fn open(path: &Path, kind: Kind, budget: Budget) -> Result<Option<Box<dyn Frames>>, Error> {
    opened(kind, budget, Box::new(|name| Mapped::open(path, budget.ram, name)))
}

/// The same of a file read into memory (it is not in `budget`). While one is
/// mapped, Windows lets nobody put it in the recycle bin or write a shorter
/// one over it, and a drive that goes away ends the film.
pub fn open_bytes(file: Vec<u8>, kind: Kind, budget: Budget) -> Result<Option<Box<dyn Frames>>, Error> {
    opened(kind, budget, Box::new(|_| Ok(Mapped::from_vec(file))))
}

// (Boxes: so there is one of it, and of `Reader`, in the program.)
fn opened(kind: Kind, budget: Budget, file: Box<dyn FnOnce(&str) -> Result<Mapped, Error> + '_>) -> Result<Option<Box<dyn Frames>>, Error> {
    fn boxed<S: Source + 'static>(source: S) -> Box<dyn Source> {
        Box::new(source)
    }
    let reading = Reading::default();
    // (A panic here would be the player's thread's end.)
    let read = AssertUnwindSafe(|| match kind {
        Kind::Gif => Ok(GifFrames::read(file("GIF")?, budget)?.map(boxed)),
        Kind::Webp => Ok(WebpFrames::read(file("WebP")?, budget)?.map(boxed)),
        Kind::Png | Kind::Apng => Ok(ApngFrames::read(file("PNG")?, kind, budget)?.map(boxed)),
        Kind::Avif => Ok(AvifFrames::read(file("AVIF")?, budget)?.map(boxed)),
        Kind::JpegXl => Ok(JxlFrames::read(file("JPEG XL")?, budget)?.map(boxed)),
        _ => Ok(None),
    });
    let source = unless_no_memory(messages::NO_MEMORY_OPEN, || reading.run(|| catch_unwind(read).unwrap_or_else(|p| Err(panic_error(p)))))?;
    Ok(source.map(|source| Box::new(Reader { source, reading, failed: None }) as Box<dyn Frames>))
}

// -----------------------------------------------------------------------------
// What the readers share.

/// A kind's own part of `Frames`. After an error `step` is not called again
/// before `rewind`.
pub(crate) trait Source: Send {
    fn info(&self) -> &Info;
    fn step(&mut self, cancel: &AtomicI32) -> Result<Option<Shown>, Error>;
    fn canvas(&self) -> &[u8];
    fn rewind(&mut self);
}

struct Reader {
    source: Box<dyn Source>,
    /// The film's file, if it is mapped.
    reading: Reading,
    failed: Option<Error>,
}

impl Frames for Reader {
    fn info(&self) -> &Info {
        self.source.info()
    }

    fn next(&mut self, cancel: &AtomicI32) -> Result<Option<Shown>, Error> {
        if let Some(e) = &self.failed {
            return Err(e.clone());
        }
        let source = &mut self.source;
        // (A film that lacks memory is no film that breaks off: P6-W5b.)
        let r = or_no_memory(cancel, messages::NO_MEMORY_TO_READ, || {
            self.reading.run(|| catch_unwind(AssertUnwindSafe(|| source.step(cancel))).unwrap_or_else(|p| Err(panic_error(p))))
        });
        self.failed = r.as_ref().err().cloned();
        r
    }

    fn canvas(&self) -> &[u8] {
        self.source.canvas()
    }

    fn rewind(&mut self) {
        self.failed = None;
        self.source.rewind();
    }
}

impl Rect {
    pub fn is_empty(self) -> bool {
        self.w == 0 || self.h == 0
    }

    /// The part of it that lies on a canvas of `w` x `h`.
    pub(crate) fn on(self, w: u32, h: u32) -> Rect {
        if self.x >= w || self.y >= h {
            return Rect::default();
        }
        let r = Rect { w: self.w.min(w - self.x), h: self.h.min(h - self.y), ..self };
        if r.is_empty() {
            Rect::default()
        } else {
            r
        }
    }

    /// The smallest that holds both (an empty one holds nothing): what changed
    /// in several frames, for a player that shows the last of them.
    pub fn with(self, o: Rect) -> Rect {
        if self.is_empty() {
            return o;
        }
        if o.is_empty() {
            return self;
        }
        let (x, y) = (self.x.min(o.x), self.y.min(o.y));
        let (r, b) = ((self.x + self.w).max(o.x + o.w), (self.y + self.h).max(o.y + o.h));
        Rect { x, y, w: r - x, h: b - y }
    }

    fn holds(self, o: Rect) -> bool {
        o.is_empty() || self.with(o) == self
    }
}

/// What becomes of a frame before the next is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum After {
    Stays,
    /// Its part becomes see-through.
    Clear,
    /// Its part becomes what it was before the frame.
    Back,
}

/// Times that aren't whole milliseconds, as whole ones: the film lasts as long
/// as the file says, what one frame has too much the next has less (30 a
/// second: 33, 34, 33 ms).
#[derive(Default)]
pub(crate) struct Times {
    owed: f64,
}

impl Times {
    /// The next frame's time, `exact` ms in the file.
    pub(crate) fn next(&mut self, exact: f64) -> u32 {
        let due = exact + self.owed;
        // (A time that a player keeps to isn't made one that it doesn't.)
        let least = if exact > TOO_SHORT_MS as f64 { TOO_SHORT_MS as f64 + 1.0 } else { 0.0 };
        let ms = due.round().max(least);
        self.owed = (due - ms).clamp(-1.0, 1.0);
        ms as u32
    }
}

/// Whether a see-through pixel can come about, told frame by frame.
pub(crate) struct Alpha {
    /// The part that holds nothing when the next frame comes.
    bare: Option<Rect>,
    pub alpha: bool,
}

impl Alpha {
    pub(crate) fn new(w: u32, h: u32) -> Alpha {
        Alpha { bare: Some(Rect { x: 0, y: 0, w, h }), alpha: false }
    }

    /// A frame at `r` (on the canvas), itself see-through in places or not;
    /// `replaces`: such places are taken as they are, not laid over what is there.
    pub(crate) fn frame(&mut self, r: Rect, see_through: bool, replaces: bool, after: After) {
        self.alpha |= see_through && (replaces || self.bare.is_some()) || self.bare.is_some_and(|b| !r.holds(b));
        match after {
            After::Stays => self.bare = None,
            After::Clear => self.bare = Some(r),
            After::Back => {}
        }
    }
}

/// The canvas: RGBA, taken when the first frame is drawn.
pub(crate) struct Canvas {
    pub w: u32,
    pub h: u32,
    /// A pixel nothing was drawn on.
    blank: [u8; 4],
    pub px: Vec<u8>,
}

impl Canvas {
    pub(crate) fn new(info: &Info) -> Canvas {
        // (Without see-through pixels only a damaged frame leaves one of these.)
        Canvas { w: info.width, h: info.height, blank: [0, 0, 0, if info.alpha { 0 } else { 255 }], px: Vec::new() }
    }

    pub(crate) fn whole(&self) -> Rect {
        Rect { x: 0, y: 0, w: self.w, h: self.h }
    }

    /// Before the first frame, the first time and after a `rewind`.
    pub(crate) fn begin(&mut self) -> Result<(), Error> {
        if self.px.is_empty() {
            self.px = zeroed(self.w as usize * self.h as usize * 4)?;
            if self.blank == [0; 4] {
                return Ok(());
            }
        }
        self.clear(self.whole());
        Ok(())
    }

    /// Row `y` of `r`, which lies on the canvas.
    pub(crate) fn row(&mut self, r: Rect, y: usize) -> &mut [u8] {
        let at = ((r.y as usize + y) * self.w as usize + r.x as usize) * 4;
        &mut self.px[at..at + r.w as usize * 4]
    }

    pub(crate) fn clear(&mut self, r: Rect) {
        let blank = self.blank;
        for y in 0..r.h as usize {
            let line = self.row(r, y);
            if blank == [0; 4] {
                line.fill(0);
            } else {
                line.chunks_exact_mut(4).for_each(|p| p.copy_from_slice(&blank));
            }
        }
    }
}

/// Room for `n` bytes, or the words for no memory.
pub(crate) fn room(n: usize) -> Result<Vec<u8>, Error> {
    let mut v = Vec::new();
    v.try_reserve_exact(n).map_err(|_| Error::memory(messages::NO_MEMORY_TO_READ))?;
    Ok(v)
}

/// `n` bytes of 0, or the words for no memory.
pub(crate) fn zeroed(n: usize) -> Result<Vec<u8>, Error> {
    let mut v = room(n)?;
    v.resize(n, 0);
    Ok(v)
}

/// Refuse a canvas that, with `beside` bytes for the frame being read, is more
/// than an open may take of the free memory.
pub(crate) fn fits(kind: &str, w: u32, h: u32, beside: u64, budget: Budget) -> Result<(), Error> {
    let need = w as f64 * h as f64 * 4.0 + beside as f64;
    let spare = budget.ram as f64 * RAM_SHARE;
    if need > spare || need > isize::MAX as f64 {
        return Err(Error::too_big(messages::check_need(kind, w.into(), h.into(), need, spare)));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(x: u32, y: u32, w: u32, h: u32) -> Rect {
        Rect { x, y, w, h }
    }

    #[test]
    fn rects() {
        assert_eq!(r(8, 8, 10, 10).on(10, 9), r(8, 8, 2, 1));
        assert_eq!(r(10, 0, 5, 5).on(10, 9), Rect::default());
        assert_eq!(r(0, 0, 0, 5).on(10, 9), Rect::default());
        assert_eq!(r(1, 2, 3, 4).with(r(0, 5, 1, 1)), r(0, 2, 4, 4));
        assert_eq!(r(1, 2, 3, 4).with(Rect::default()), r(1, 2, 3, 4));
        assert!(r(0, 0, 5, 5).holds(r(1, 1, 4, 4)) && !r(0, 0, 5, 5).holds(r(1, 1, 5, 4)));
    }

    #[test]
    fn short_times_are_played_as_browsers_do() {
        let ms = |ms| Shown { ms, changed: Rect::default() }.play_ms();
        assert_eq!([0, 10, 11, 20, 70_000].map(ms), [100, 100, 11, 20, 70_000]);
    }

    #[test]
    fn times_add_up() {
        let of = |exact: f64, n: usize| {
            let mut t = Times::default();
            (0..n).map(|_| t.next(exact)).collect::<Vec<_>>()
        };
        assert_eq!(of(1000.0 / 30.0, 6), [33, 34, 33, 33, 34, 33]);
        assert_eq!(of(1000.0 / 24.0, 24).iter().sum::<u32>(), 1000);
        assert_eq!((of(40.0, 3), of(0.0, 3), of(8.0, 2)), (vec![40; 3], vec![0; 3], vec![8; 2]));
        assert_eq!(of(1000.0 / 96.0, 3), [11; 3], "not 10, which is played as 100");
        assert_eq!(of(1e30, 2), [u32::MAX; 2]);
    }

    #[test]
    fn see_through_only_where_it_can_be() {
        let of = |frames: &[(Rect, bool, bool, After)]| {
            let mut a = Alpha::new(10, 10);
            frames.iter().for_each(|&(r, s, over, after)| a.frame(r, s, over, after));
            a.alpha
        };
        let (all, part) = (r(0, 0, 10, 10), r(2, 2, 3, 3));
        // A whole first frame, then see-through ones laid over it.
        assert!(!of(&[(all, false, false, After::Stays), (all, true, false, After::Stays), (part, true, false, After::Back)]));
        assert!(of(&[(all, true, false, After::Stays)]) && of(&[(part, false, false, After::Stays)]));
        assert!(of(&[(all, false, false, After::Stays), (part, true, true, After::Stays)]));
        // A cleared part that the next frame covers, or doesn't.
        assert!(!of(&[(all, false, false, After::Clear), (all, false, false, After::Stays)]));
        assert!(!of(&[(all, false, false, After::Stays), (part, false, false, After::Clear), (part, false, false, After::Stays)]));
        assert!(of(&[(all, false, false, After::Clear), (part, false, false, After::Stays)]));
        assert!(of(&[(all, false, false, After::Clear), (all, true, false, After::Stays)]));
        // Back to before a frame that covered a bare part.
        assert!(of(&[(all, false, false, After::Back), (part, false, false, After::Stays)]));
        // What the last frame leaves is not shown.
        assert!(!of(&[(all, false, false, After::Clear)]));
    }
}
