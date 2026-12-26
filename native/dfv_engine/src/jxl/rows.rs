//! A JPEG XL too big for the memory (`big/jxl.rs`): libjxl decodes a row of its
//! groups at a time (256 rows of pixels, as a rule), any of them and any number of
//! times, from the state the whole picture shares, which it decodes once (0.6 bytes
//! a pixel at the most: an eighth of the size, and what the filters need).
//!
//! That is libjxl with DFV's own calls (`JxlDecoderDfvBegin`, build_deps.py). It does
//! for every picture whose groups are pixels by themselves: not for one that is
//! stored as a smaller one and what it lacks ("squeeze": lossless with
//! `--progressive`, or lossy without DCT), as differences from colours of a palette, or
//! that is laid over others.

use std::collections::VecDeque;

use super::*;
use crate::error::ErrorKind;
use crate::meta::holders::boxes;
use crate::sink::Frame;

/// The picture, for rows in any order.
pub(crate) struct ByRows {
    data: Arc<Code>,
    /// Its size is as stored.
    head: Head,
    turn: u8,
    /// It has more frames; these are the first one's rows.
    moves: bool,
    /// Rows of pixels in a row of groups.
    unit: usize,
    ram: u64,
    threads: usize,
    /// Strips kept.
    most: usize,
    now: Mutex<Now>,
}

/// How far it is.
#[derive(Default)]
struct Now {
    /// None once a decode failed or was stopped.
    open: Option<Open>,
    /// The row of groups decoded last.
    last: Option<usize>,
    /// Rows that wait for the groups below; None until it is known.
    border: Option<usize>,
    /// The strips decoded last, the newest at the end: whoever asks a little out of
    /// turn finds his there.
    strips: VecDeque<Strip>,
}

/// Rows `first..end` as RGB.
struct Strip {
    first: usize,
    end: usize,
    px: Vec<u8>,
}

/// libjxl at work.
struct Open {
    /// (Before what it reads and calls: it goes first.)
    dec: Decoder<'static>,
    canvas: Box<Canvas<'static, 3>>,
    _inks: Box<[Ink; 2]>,
    _runner: Box<Runner>,
    workers: Box<Workers<'static>>,
    memory: Arc<Memory>,
    _data: Arc<Code>,
}

/// What libjxl reads: the file, or the codestream alone in a scratch file where the file
/// has it in several boxes (`jxlp`, as a writer makes them that goes by parts itself).
/// libjxl would put it together in memory, in a buffer that grows by its own size.
struct Code {
    file: Arc<Mapped>,
    joined: Option<(Frame, usize)>,
}

impl Code {
    /// None: it isn't one for `ByRows`. The error is the disk's, which didn't take the scratch file, or lack of memory.
    fn of(file: &Arc<Mapped>) -> Result<Option<Code>, Error> {
        let parts = || boxes(file).take_while(|(kind, _)| kind != b"jxlc").filter(|(kind, _)| kind == b"jxlp").map(|(_, part)| part);
        if !file.starts_with(b"\0\0\0\x0cJXL ") || parts().nth(1).is_none() {
            return Ok(Some(Code { file: file.clone(), joined: None }));
        }
        let len = parts().map(|part| part.len().saturating_sub(4)).sum::<usize>();
        let Ok(rows) = u32::try_from(len.div_ceil(3 << 20)) else { return Ok(None) };
        let out = match crate::reduced::spill_frame(1 << 20, rows, None) {
            Err(e) if matches!(e.kind, ErrorKind::Os | ErrorKind::Memory) => return Err(e),
            made => made.ok(),
        };
        let Some(out) = out else { return Ok(None) };
        let mut at = 0;
        for (i, part) in parts().enumerate() {
            let Some((number, part)) = part.split_first_chunk::<4>() else { return Ok(None) };
            // (The last says so in the highest bit. Out of their order: libjxl reads the file whole.)
            if (u32::from_be_bytes(*number) & 0x7fff_ffff) as usize != i {
                return Ok(None);
            }
            // SAFETY: inside the frame, which has room for all of them; nobody else has it yet.
            unsafe { std::ptr::copy_nonoverlapping(part.as_ptr(), out.as_ptr().cast_mut().add(at), part.len()) };
            at += part.len();
        }
        Ok(Some(Code { file: file.clone(), joined: Some((out, len)) }))
    }

    fn bytes(&self) -> &[u8] {
        match &self.joined {
            // SAFETY: nobody writes to it any more.
            Some((all, len)) => unsafe { &all.rows_shared()[..*len] },
            None => &self.file,
        }
    }
}

// SAFETY: as `JxlFrames`: the decoder, the canvas and the runner point at the boxes
// and the file beside them, which come along and stay where they are. The canvas
// writes to a strip only while `ByRows::next` holds it.
unsafe impl Send for Open {}

static NEVER: AtomicI32 = AtomicI32::new(0);

/// What libjxl keeps of a picture of so many pixels, and `strips` strips of `unit` rows.
fn takes(px: u128, width: usize, unit: usize, strips: usize, threads: usize) -> u128 {
    // (Beside the strips, what lies along the edges of two rows of groups; and each thread
    // has a group, as wide as it is high, as numbers of 4 bytes, before and after its filters.)
    px * 6 / 10 + (width * unit) as u128 * (8 + 3 * strips as u128) + (threads * unit * unit) as u128 * 36
}

impl ByRows {
    /// The picture, and what `room` makes of its size, the rows decoded together and all that
    /// it takes. None: libjxl can't, or it isn't wanted (`wants` its size), or there is no
    /// `room`. An error: as `Code::of` has it.
    pub(crate) fn open(
        data: &Arc<Mapped>, ram: u64, threads: usize, wants: impl FnOnce(usize, usize) -> bool, room: impl Fn((usize, usize), usize, u128) -> Option<usize>,
    ) -> Result<Option<(ByRows, usize)>, Error> {
        let budget = Budget { ram, workers: 1 };
        let mut head = match frames::counted(data, budget, 0) {
            Ok((head, _)) => head,
            Err(e) if e.kind == ErrorKind::Memory => return Err(e),
            Err(_) => return Ok(None),
        };
        let (w, px) = (head.width as usize, head.width as u128 * head.height as u128);
        // (Groups are 128 rows high at the least. This is before the scratch file is made.)
        if !wants(w, head.height as usize) || room((w, head.height as usize), 128, takes(px, w, 128, 2, 1)).is_none() {
            return Ok(None);
        }
        let Some(mut this) = ByRows::of(data, &head, ram, threads)? else { return Ok(None) };
        let Ok((mut open, turn, unit)) = this.begin(&mut head, &NEVER) else { return Ok(None) };
        (this.turn, this.unit) = (turn, unit);
        this.head = head;
        let size = this.size();
        // As many threads as there is room for, and a strip for each of those who may ask at a time.
        let fewer = std::iter::successors(Some(threads), |n| (*n > 1).then_some(n / 2));
        let mut ways = fewer.flat_map(|n| (2..=threads + 1).rev().map(move |strips| (n, strips)));
        let Some((n, strips, each)) = ways.find_map(|(n, strips)| Some((n, strips, room(size, unit, takes(px, size.0, unit, strips, n))?))) else { return Ok(None) };
        (this.threads, this.most) = (n, strips);
        open.workers.most = n;
        this.now = Mutex::new(Now { open: Some(open), ..Now::default() });
        this.moves = this.head.moves && frames::counted(this.data.bytes(), budget, 2).is_ok_and(|(_, n)| n > 1);
        Ok(Some((this, each)))
    }

    fn of(data: &Arc<Mapped>, head: &Head, ram: u64, threads: usize) -> Result<Option<ByRows>, Error> {
        let Some(code) = Code::of(data)? else { return Ok(None) };
        Ok(Some(ByRows { data: Arc::new(code), turn: 1, moves: false, unit: 0, ram, threads, most: 2, now: Mutex::default(), head: head.clone() }))
    }

    /// Whether this one can't come by its rows, however much memory there is: libjxl says so,
    /// or asks for whole planes before it has begun. (One that can takes a fraction of a
    /// byte a pixel by then.)
    pub(super) fn never(data: &Arc<Mapped>, head: &Head, ram: u64) -> bool {
        let ram = ram.max(u64::from(head.width) * u64::from(head.height) + (64 << 20));
        let before = crate::room::left_out();
        let not = ByRows::of(data, head, ram, 1).is_ok_and(|this| this.is_some_and(|this| this.begin(&mut head.clone(), &NEVER).is_err()));
        not && crate::room::left_out() == before
    }

    pub(crate) fn size(&self) -> (usize, usize) {
        (self.head.width as usize, self.head.height as usize)
    }

    pub(crate) fn turn(&self) -> u8 {
        self.turn
    }

    pub(crate) fn unit(&self) -> usize {
        self.unit
    }

    pub(crate) fn moves(&self) -> bool {
        self.moves
    }

    /// Bits a sample, grey, and what of the picture its rows leave out.
    pub(crate) fn look(&self) -> (u8, bool, bool, Option<crate::rich::More>, Option<Vec<u8>>) {
        let head = &self.head;
        (head.shown_bits, head.grey, head.alpha, rich::more(head), head.icc.as_deref().map(crate::room::profile))
    }

    /// libjxl over the file as far as its groups; how the picture is turned, and the
    /// rows of a row of groups. `head` gets its size as stored.
    fn begin(&self, head: &mut Head, cancel: &AtomicI32) -> Result<(Open, u8, usize), Error> {
        // SAFETY: `Open` holds the file, and lets go of the decoder first; `JxlFrames` too.
        let (data, stopped) = unsafe { (&*(self.data.bytes() as *const [u8]), &*(cancel as *const AtomicI32)) };
        let memory = Arc::new(Memory::new(self.ram as usize));
        let mut workers = Box::new(Workers { most: self.threads, cancel: stopped, done: None, own: true });
        let runner = Box::new(workers.runner());
        let inks = Box::new(Ink::both(head));
        let (mut turn, mut unit) = (1, 0);
        let got = judged(&memory, |memory| {
            // SAFETY: as above.
            let runner = unsafe { &*(&*runner as *const Runner) };
            let events = DEC_BASIC_INFO | DEC_COLOR_ENCODING | DEC_FULL_IMAGE;
            let dec = Decoder::new(data, events, memory.clone(), Some(runner))?;
            // SAFETY: a live decoder, before its first event.
            if unsafe { JxlDecoderSetKeepOrientation(dec.dec.dec, 1) } != DEC_SUCCESS {
                return Err(Failed::Said(String::new()));
            }
            dec.expect(DEC_BASIC_INFO)?;
            let info = dec.basic_info()?;
            (head.width, head.height, turn) = (info.xsize, info.ysize, info.orientation as u8);
            dec.colours(head)?;
            // SAFETY: `Open` holds the inks as well. The canvas has no rows yet.
            let inks = unsafe { &*(&*inks as *const [Ink; 2]) };
            let canvas = Box::new(Canvas::<3>::strip(head, inks));
            let taker = Taker { channels: canvas.channels, sample: head.sample, run: canvas_run::<3>, user: &*canvas as *const Canvas<3> as *mut c_void };
            // SAFETY: the canvas goes after the decoder, and `next` alone gives it rows.
            unsafe {
                dec.to(head, &taker)?;
                match JxlDecoderDfvBegin(dec.dec.dec, &mut unit) {
                    DEC_SUCCESS => Ok((dec, canvas)),
                    status => Err(returned("JxlDecoderDfvBegin", status)),
                }
            }
        });
        // (`big::plan` and `never` ask whether it was that, or can't be done.)
        let (dec, canvas) = got.inspect_err(|e| {
            if e.kind == ErrorKind::Memory && !memory.capped() {
                crate::room::leave_out();
            }
        })?;
        workers.cancel = &NEVER;
        Ok((Open { dec, canvas, _inks: inks, _runner: runner, workers, memory, _data: self.data.clone() }, turn, unit))
    }

    /// RGB of rows `y0..y1` into `out`, packed.
    pub(crate) fn rows(&self, y0: usize, y1: usize, out: &mut [u8], cancel: &AtomicI32) -> Result<(), Error> {
        let mut now = self.now.lock().unwrap_or_else(|e| e.into_inner());
        let (row, mut y) = (self.head.width as usize * 3, y0);
        while y < y1 {
            match now.strips.iter().rev().find(|s| s.first <= y && y < s.end) {
                Some(s) => {
                    let n = s.end.min(y1) - y;
                    out[(y - y0) * row..][..n * row].copy_from_slice(&s.px[(y - s.first) * row..][..n * row]);
                    y += n;
                }
                None => self.next(&mut now, y, cancel)?,
            }
        }
        Ok(())
    }

    /// The next strip on the way to row `y`.
    fn next(&self, now: &mut Now, y: usize, cancel: &AtomicI32) -> Result<(), Error> {
        let (width, height, unit) = (self.head.width as usize, self.head.height as usize, self.unit);
        let stopped = || cancel.load(Ordering::Acquire) != 0;
        if stopped() {
            return Err(Error::cancelled());
        }
        let mut open = match now.open.take() {
            Some(open) => open,
            None => {
                now.last = None;
                self.begin(&mut self.head.clone(), cancel)?.0
            }
        };
        let at = y / unit;
        let border = now.border.unwrap_or(0);
        // (The rows above `at`'s own that wait for it, or those at its top, need the row before.)
        let begin = if at > 0 && y < at * unit + border { at - 1 } else { at };
        let end = |r: usize| if (r + 1) * unit >= height { height } else { (r + 1) * unit - border };
        let row = match now.last {
            Some(l) if y >= end(l) && (l..=l + 2).contains(&begin) => l + 1,
            _ => begin,
        };
        let on = row == 0 || now.last == Some(row - 1);
        let rows = |border: usize| {
            let first = if row == 0 { 0 } else if on { row * unit - border } else { row * unit + border };
            (first, if (row + 1) * unit >= height { height } else { (row + 1) * unit - border })
        };
        let (first, last) = rows(border);
        let mut px = if now.strips.len() >= self.most { now.strips.pop_front().map(|s| s.px).unwrap_or_default() } else { Vec::new() };
        let bytes = last.saturating_sub(first) * width * 3;
        px.clear();
        px.try_reserve_exact(bytes).map_err(|_| Error::memory(messages::NO_MEMORY_TO_READ))?;
        px.resize(bytes, 0);
        (open.canvas.out, open.canvas.top, open.canvas.height) = (px.as_mut_ptr(), first, last.saturating_sub(first));
        // SAFETY: libjxl calls the runner while it is called, and that is over when
        // `cancel` is taken back; so are its writes to the strip.
        open.workers.cancel = unsafe { &*(cancel as *const AtomicI32) };
        let mut found = 0;
        let memory = open.memory.clone();
        ready();
        // SAFETY: a decoder that `begin` got to its groups.
        let got = judged(&memory, |_| match unsafe { JxlDecoderDfvRow(open.dec.dec.dec, row, &mut found) } {
            DEC_SUCCESS => Ok(()),
            status => Err(returned("JxlDecoderProcessInput", status)),
        });
        open.workers.cancel = &NEVER;
        (open.canvas.out, open.canvas.height) = (std::ptr::null_mut(), 0);
        if stopped() {
            return Err(Error::cancelled());
        }
        got.map_err(|e| if e.kind == crate::error::ErrorKind::Memory { e } else { Error::damaged(messages::DAMAGED_PART) })?;
        (now.open, now.last) = (Some(open), Some(row));
        now.border = Some(found);
        // (At the very first it wasn't known yet which rows these would be.)
        let ((from, to), line) = (rows(found), width * 3);
        px.drain(..(from - first).min(last - first) * line);
        px.truncate(to.saturating_sub(from) * line);
        now.strips.push_back(Strip { first: from, end: to.max(from), px });
        Ok(())
    }
}
