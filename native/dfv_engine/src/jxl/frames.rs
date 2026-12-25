//! The frames of an animated JPEG XL (`anim`, P6-F8b). libjxl lays them over
//! each other itself, parts of the canvas, blending and all, and gives the
//! whole canvas for each: its samples become RGBA here by the still picture's
//! own tables.

use super::*;
use crate::anim::{self, Info, Rect, Shown, Times};
use crate::error::ErrorKind;
use crate::RAM_SHARE;

/// So many frames are counted when it is opened; a film of more plays as well.
const COUNTED: u32 = 10_000;

/// The frames of an animated JPEG XL.
pub(crate) struct JxlFrames {
    /// (Before what it reads and calls: it goes first.)
    dec: Option<Decoder<'static>>,
    runner: Box<Runner>,
    /// Whose `cancel` is the step's own, while there is one.
    workers: Box<Workers<'static>>,
    data: Mapped,
    memory: Arc<Memory>,
    head: Head,
    /// Milliseconds of a tick.
    tick: f64,
    inks: [Ink; 2],
    info: Info,
    px: Vec<u8>,
    times: Times,
}

// SAFETY: the decoder and the runner point at the boxes, the memory and the
// file beside them, which come along and stay where they are.
unsafe impl Send for JxlFrames {}

static NEVER: AtomicI32 = AtomicI32::new(0);

/// What the file says of its picture, and how many frames it has if it is an
/// animation, as far as `most`; the last one may be cut short.
pub(super) fn counted(data: &[u8], budget: Budget, most: u32) -> Result<(Head, u32), Error> {
    with_memory(budget.ram as usize, |memory| {
        let head = Head::read(data, memory)?;
        let frames = if head.moves { count(data, memory, most)? } else { 0 };
        Ok((head, frames))
    })
}

fn count(data: &[u8], memory: &Arc<Memory>, most: u32) -> Result<u32, Failed> {
    let dec = Decoder::new(data, DEC_FRAME, memory.clone(), None)?;
    let mut n = 0;
    while n < most && dec.expect(DEC_FRAME).is_ok() {
        n += 1;
    }
    Ok(n)
}

/// What libjxl takes beside the canvas for `px` pixels of `channels`: the frame
/// it works on and the one that is kept for the next (floats all), and what
/// its threads have.
fn beside(px: u64, channels: usize) -> u64 {
    px * 4 * channels as u64 * 3 + (32 << 20)
}

impl JxlFrames {
    /// The frames of this JPEG XL; None when it has fewer than two.
    pub(crate) fn read(data: Mapped, budget: Budget) -> Result<Option<JxlFrames>, Error> {
        let (head, frames) = counted(&data, budget, COUNTED)?;
        if frames < 2 {
            return Ok(None);
        }
        let (w, h, channels) = (head.width, head.height, if head.grey { 1 } else { 3 } + head.alpha as usize);
        let px = u64::from(w) * u64::from(h);
        anim::fits(NAME, w, h, beside(px, channels), budget)?;
        let left = (budget.ram as f64 * RAM_SHARE) as u64 - px * 4;
        let workers = Box::new(Workers { most: budget.workers, cancel: &NEVER, done: None });
        let [ticks, per, loops, _] = head.animation;
        let info = Info {
            width: w,
            height: h,
            frames: Some(frames).filter(|&n| n < COUNTED),
            loops,
            alpha: head.alpha,
            turn: 1,
            icc: head.icc.as_deref().map(crate::room::profile),
        };
        Ok(Some(JxlFrames {
            dec: None,
            runner: Box::new(workers.runner()),
            workers,
            data,
            memory: Arc::new(Memory::new(left as usize)),
            inks: Ink::both(&head),
            tick: 1000.0 * f64::from(per) / f64::from(ticks.max(1)),
            head,
            info,
            px: Vec::new(),
            times: Times::default(),
        }))
    }

    /// The next frame into `px`: its time in ticks.
    fn frame(&mut self) -> Result<Option<u32>, Failed> {
        let dec = match &self.dec {
            Some(d) => d,
            None => {
                // SAFETY: `dec` is let go before the file and the runner, which
                // stay where they are (`data`: a mapping, or a Vec's bytes).
                let (data, runner) = unsafe { (&*(&self.data[..] as *const [u8]), &*(&*self.runner as *const Runner)) };
                let events = DEC_BASIC_INFO | DEC_COLOR_ENCODING | DEC_FRAME | DEC_FULL_IMAGE;
                let dec = Decoder::new(data, events, self.memory.clone(), Some(runner))?;
                dec.begin(&self.head)?;
                self.dec.insert(dec)
            }
        };
        match dec.go_on() {
            DEC_FRAME => {}
            DEC_SUCCESS => return Ok(None),
            got => return Err(returned("JxlDecoderProcessInput", got)),
        }
        let ticks = dec.ticks()?;
        let canvas = Canvas::<4>::new(&self.head, &self.inks, &mut self.px, &NoRows);
        let taker = Taker { channels: canvas.channels, sample: self.head.sample, run: canvas_run::<4>, user: &canvas as *const Canvas<4> as *mut c_void };
        // SAFETY: the canvas outlives the call, which ends with the picture or
        // an error, and its callback is safe on any thread.
        unsafe { dec.image(&self.head, &taker)? };
        Ok(Some(ticks))
    }
}

impl anim::Source for JxlFrames {
    fn info(&self) -> &Info {
        &self.info
    }

    fn step(&mut self, cancel: &AtomicI32) -> Result<Option<Shown>, Error> {
        if cancel.load(Ordering::Acquire) != 0 {
            return Err(Error::cancelled());
        }
        if self.px.is_empty() {
            self.px = anim::zeroed(self.info.width as usize * self.info.height as usize * 4)?;
        }
        ready();
        // SAFETY: libjxl calls the runner while it is called, and that is over
        // when `cancel` is taken back.
        self.workers.cancel = unsafe { &*(cancel as *const AtomicI32) };
        let memory = self.memory.clone();
        let got = judged(&memory, |_| self.frame());
        self.workers.cancel = &NEVER;
        if cancel.load(Ordering::Acquire) != 0 {
            return Err(Error::cancelled());
        }
        let got = got.map_err(|e| if e.kind == ErrorKind::Memory { e } else { Error::damaged(messages::damaged_said("its animation breaks off")) })?;
        let whole = Rect { x: 0, y: 0, w: self.info.width, h: self.info.height };
        Ok(got.map(|ticks| Shown { ms: self.times.next(f64::from(ticks) * self.tick), changed: whole }))
    }

    fn canvas(&self) -> &[u8] {
        &self.px
    }

    fn rewind(&mut self) {
        // (An error leaves it good for nothing else.)
        (self.dec, self.times) = (None, Times::default());
    }
}
