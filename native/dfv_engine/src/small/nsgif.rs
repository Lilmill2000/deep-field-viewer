//! libvips' gifload as Python reaches it first (`_plan_vips`, imaging.py:
//! 1227-1270; `_load_vips`, 1548-1636): libnsgif's scan of the file and its
//! decode of the first frame (PHASE5_DESIGN 4.6, P5-6). Every rule here was
//! checked against the app's libvips 8.18 on hand-made files (both
//! `fail_on` settings, the warnings it logs, the bands it gives, the pixels):
//!
//! - The canvas is the logical screen, except that 640 x 480, 640 x 512,
//!   800 x 600, 1024 x 768, 1280 x 1024 and 1600 x 1200, a side of 0 and a
//!   side over 2048 are taken for an editor's screen and become 1 x 1; the
//!   first frame then grows it to cover itself. Later frames never do.
//! - The scan walks the blocks: extensions (a graphic control extension
//!   sets its frame's transparency), image descriptors, colour tables and
//!   the LZW data's sub-blocks, to the trailer. A file that ends before the
//!   first frame's data is whole is libvips' error with `fail_on=error`
//!   ("Unexpected end of GIF source data"); without it, a warning, and a
//!   first frame with some data counts, as transparent. A file that ends
//!   later is no complaint at all. Anything else wrong in the blocks (an
//!   image descriptor without its 0x2C, an LZW code size of 12 or more) is
//!   a warning ("Invalid frame data") and ends the scan. No frame: "no
//!   frames in GIF".
//! - The first frame is decoded onto a transparent canvas, which Python lays
//!   on PAGE: its transparent index is left so (a GIF without a global table
//!   has black and white for 0 and 1). The LZW is libnsgif's: a first code
//!   after a clear that is not a colour (the end code included) or a code
//!   past the table is "Invalid frame data", an error at load with either
//!   setting; an end code later, a block terminator, or data that runs out
//!   ends the frame there, the rest left transparent.
//!
//! Not as libvips (P6-V14's review, PHASE6_DESIGN 6.2; as browsers do, and as
//! the frames of an animation below): what the first frame leaves is PAGE in
//! every file. libvips gives 3 bands when no frame it counted has the
//! transparency flag, and there it is black. And an index past the colour
//! table is black in every file; under 4 bands libvips has it transparent.

use std::sync::atomic::{AtomicI32, Ordering};

use crate::anim::{self, After, Alpha, Canvas, Info, Rect, Shown};
use crate::budget::Budget;
use crate::error::Error;
use crate::mapped::Mapped;
use crate::messages;
use crate::rich::change::{by_rows, Row};
use crate::rich::read::blank;
use crate::rich::Picture;
use crate::sniff::Kind;
use crate::PAGE;

/// libnsgif's words, as libvips gives them on.
pub(crate) const CUT: &str = "Unexpected end of GIF source data";
pub(crate) const BAD_FRAME: &str = "Invalid frame data";
pub(crate) const NO_FRAMES: &str = "no frames in GIF";
const TOO_MANY: &str = "Excessive number of frames";

/// What `nsgif__process_frame` and the parts before it returned.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Res {
    Ok,
    /// The trailer: the scan is done.
    Trailer,
    Cut,
    BadFrame,
    TooMany,
}

/// A frame the scan reached.
#[derive(Clone, Debug)]
pub(crate) struct Frame {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
    pub interlaced: bool,
    /// A graphic control extension set the transparency flag (or libnsgif
    /// did, for a first frame cut short).
    pub transparency: bool,
    /// The transparent index a graphic control extension gave.
    pub index: Option<u8>,
    /// The local colour table: its place and entries.
    pub lct: Option<(usize, usize)>,
    /// The place of the LZW minimum code size.
    pub start: usize,
    /// Bytes of LZW data the scan found (libnsgif's `lzw_data_length`).
    pub lzw: usize,
}

impl Frame {
    /// The index that isn't drawn.
    pub fn skipped(&self) -> Option<u8> {
        self.index.filter(|_| self.transparency)
    }
}

/// libnsgif's scan of a GIF, and what libvips makes of it at open.
#[derive(Clone, Debug)]
pub(crate) struct Scan {
    pub width: u32,
    pub height: u32,
    /// The global colour table: its place and entries.
    pub gct: Option<(usize, usize)>,
    /// Every frame begun (`frame_count_partial`).
    pub frames: Vec<Frame>,
    /// Frames counted at the end of the scan (`frame_count`).
    pub count: usize,
    /// The scan ended on the data running out before any frame was whole.
    pub cut: bool,
    /// What libvips logs of the scan (with either setting).
    pub warning: Option<&'static str>,
}

/// The screen sizes libnsgif takes for an editor's screen, not the picture's.
fn quirk(w: u32, h: u32) -> bool {
    matches!((w, h), (640, 480) | (640, 512) | (800, 600) | (1024, 768) | (1280, 1024) | (1600, 1200))
        || w == 0
        || h == 0
        || w > 2048
        || h > 2048
}

impl Scan {
    /// `nsgif_data_scan`, then libvips' look at its result: `Ok` the scan
    /// for libvips to read with `fail_on=error` (`strict`) or with none,
    /// `Err` its words for the file (an error at open).
    pub(crate) fn open(&self, strict: bool) -> Result<Scan, &'static str> {
        if self.cut && strict {
            return Err(CUT);
        }
        let mut s = self.clone();
        if self.cut {
            s.warning = Some(CUT);
        }
        // `nsgif_data_complete`: a frame begun with some data counts; the
        // first one, so cut, as transparent.
        if let Some(f) = (s.count..s.frames.len()).find(|&f| s.frames[f].lzw > 0) {
            s.count = f + 1;
            if f == 0 {
                s.frames[0].transparency = true;
            }
        }
        if s.count == 0 {
            return Err(NO_FRAMES);
        }
        Ok(s)
    }

    /// Whether the page can be seen through the first frame, or around it.
    pub(crate) fn see_through(&self) -> bool {
        let f = &self.frames[0];
        f.transparency || f.x > 0 || f.y > 0 || f.w < self.width || f.h < self.height
    }
}

/// Before a walk from sub-block to sub-block, 256 bytes at a time. On a
/// file's fresh mapping every page it reaches is a fault, and taken so
/// they cost about twice what touching the pages in order first does
/// (photo.gif, 8.3 MB in a new process: scan 3.4 ms; touch 1.6 ms, then
/// scan 0.3 ms; P5-6). The LZW reads every page at load anyway.
fn touch(data: &[u8]) {
    for at in (0..data.len()).step_by(4096) {
        std::hint::black_box(data[at]);
    }
}

/// `nsgif_data_scan` on the whole file.
pub(crate) fn scan(data: &[u8]) -> Scan {
    touch(data);
    let mut s = Scan { width: 0, height: 0, gct: None, frames: Vec::new(), count: 0, cut: false, warning: None };
    let res = scan_into(data, &mut s);
    match res {
        Res::Ok | Res::Trailer => {}
        // The data running out after a whole frame is no complaint.
        Res::Cut if s.count > 0 => {}
        Res::Cut => s.cut = true,
        Res::BadFrame => s.warning = Some(BAD_FRAME),
        Res::TooMany => s.warning = Some(TOO_MANY),
    }
    s
}

fn scan_into(data: &[u8], s: &mut Scan) -> Res {
    if data.len() < 13 {
        return Res::Cut;
    }
    let (w, h) = (u16::from_le_bytes([data[6], data[7]]) as u32, u16::from_le_bytes([data[8], data[9]]) as u32);
    (s.width, s.height) = if quirk(w, h) { (1, 1) } else { (w, h) };
    let flags = data[10];
    let mut pos = 13;
    if flags & 0x80 != 0 {
        let n = 2usize << (flags & 7);
        if data.len() - pos < n * 3 {
            return Res::Cut;
        }
        s.gct = Some((pos, n));
        pos += n * 3;
    }
    loop {
        match frame(data, s, &mut pos) {
            Res::Ok => {}
            other => return other,
        }
    }
}

/// `nsgif__process_frame` for the scan: frame `s.count` from `pos`.
fn frame(data: &[u8], s: &mut Scan, pos: &mut usize) -> Res {
    let end = data.len();
    let mut p = *pos;
    if p < end && data[p] == 0x3B {
        return Res::Trailer;
    }
    let idx = s.count;
    if idx > 4096 {
        return Res::TooMany;
    }
    if idx >= s.frames.len() {
        s.frames.push(Frame { x: 0, y: 0, w: 0, h: 0, interlaced: false, transparency: false, index: None, lct: None, start: 0, lzw: 0 });
    }
    // The extensions.
    while p < end && data[p] == 0x21 {
        p += 1;
        let bytes = end - p;
        if bytes == 0 {
            return Res::Cut;
        }
        let mut step = true;
        match data[p] {
            0xF9 => {
                if bytes < 6 {
                    return Res::Cut;
                }
                if data[p + 2] & 1 != 0 {
                    s.frames[idx].transparency = true;
                    s.frames[idx].index = Some(data[p + 5]);
                }
            }
            0xFF => {
                if bytes < 17 {
                    return Res::Cut;
                }
            }
            0xFE => {
                p += 1;
                step = false;
            }
            _ => {}
        }
        if step {
            if bytes < 2 {
                return Res::Cut;
            }
            p += 2 + data[p + 1] as usize;
        }
        while p < end && data[p] != 0 {
            p += data[p] as usize + 1;
            if p >= end {
                return Res::Cut;
            }
        }
        p += 1;
    }
    p = p.min(end);
    // The image descriptor.
    if end - p < 10 {
        return Res::Cut;
    }
    if data[p] != 0x2C {
        return Res::BadFrame;
    }
    let f = &mut s.frames[idx];
    let at = |k: usize| u16::from_le_bytes([data[p + k], data[p + k + 1]]) as u32;
    (f.x, f.y, f.w, f.h) = (at(1), at(3), at(5), at(7));
    let flags = data[p + 9];
    f.interlaced = flags & 0x40 != 0;
    if s.count == 0 {
        s.width = s.width.max(f.x + f.w);
        s.height = s.height.max(f.y + f.h);
    }
    p += 10;
    // The local colour table.
    if flags & 0x80 != 0 {
        let n = 2usize << (flags & 7);
        if end - p < n * 3 {
            return Res::Cut;
        }
        s.frames[idx].lct = Some((p, n));
        p += n * 3;
    }
    // The image data.
    *pos = p;
    let len = end - p;
    let trailer = |k: usize| data[p + k] == 0x3B;
    match len {
        0 => return Res::Cut,
        1 => return if trailer(0) { Res::Ok } else { Res::Cut },
        2 => return if trailer(1) || trailer(0) { Res::Ok } else { Res::Cut },
        _ if trailer(0) => return Res::Ok,
        _ => {}
    }
    if data[p] >= 12 {
        return Res::BadFrame;
    }
    s.frames[idx].start = p;
    let mut q = p + 1;
    let mut left = len - 1;
    loop {
        if left < 1 {
            return Res::Cut;
        }
        let block = data[q] as usize + 1;
        if block > left {
            s.frames[idx].lzw += left;
            return Res::Cut;
        }
        left -= block;
        q += block;
        s.frames[idx].lzw += block;
        if block == 1 {
            break;
        }
    }
    *pos = q;
    s.count = idx + 1;
    Res::Ok
}

/// How the LZW stopped short of a whole frame.
pub(crate) enum Stop {
    /// An end code, a block terminator or the end of the data: the frame
    /// ends there.
    End,
    /// "Invalid frame data".
    Bad,
}

/// libnsgif's code reader: LZW codes from the sub-blocks after `start`.
#[derive(Clone)]
struct Codes {
    next_block: usize,
    block: usize,
    bit: usize,
    bits: usize,
}

impl Codes {
    /// `lzw__block_advance`: the next sub-block, or why there is none.
    fn advance(&mut self, data: &[u8]) -> Result<(), Stop> {
        let next = self.next_block;
        if next >= data.len() {
            return Err(Stop::End);
        }
        let size = data[next] as usize;
        if next + size >= data.len() {
            return Err(Stop::End);
        }
        self.bit = 0;
        self.bits = size * 8;
        if size == 0 {
            self.next_block += 1;
            return Err(Stop::End);
        }
        self.block = next + 1;
        self.next_block += size + 1;
        Ok(())
    }

    /// `width` bits, low bits first, across sub-blocks.
    fn read(&mut self, data: &[u8], width: u32) -> Result<u32, Stop> {
        let (mut code, mut got) = (0u32, 0u32);
        while got < width {
            if self.bit >= self.bits {
                self.advance(data)?;
                continue;
            }
            let byte = data[self.block + (self.bit >> 3)] as u32;
            let off = (self.bit & 7) as u32;
            let take = (8 - off).min(width - got);
            code |= ((byte >> off) & ((1 << take) - 1)) << got;
            got += take;
            self.bit += take as usize;
        }
        Ok(code)
    }
}

/// libnsgif's LZW dictionary and output stack.
#[derive(Clone)]
pub(crate) struct Lzw {
    codes: Codes,
    clear: u32,
    eoi: u32,
    initial: u32,
    width: u32,
    width_max: u32,
    entry: u32,
    prev: u32,
    prev_first: u8,
    first: Vec<u8>,
    last: Vec<u8>,
    link: Vec<u16>,
    stack: Vec<u8>,
}

impl Lzw {
    pub(crate) fn new(data: &[u8], start: usize) -> Lzw {
        let m = data[start] as u32;
        let clear = 1u32 << m;
        let mut first = vec![0u8; 4096];
        let mut last = vec![0u8; 4096];
        for i in 0..clear as usize {
            first[i] = i as u8;
            last[i] = i as u8;
        }
        Lzw {
            codes: Codes { next_block: start + 1, block: 0, bit: 0, bits: 0 },
            clear,
            eoi: clear + 1,
            initial: m,
            width: 0,
            width_max: 0,
            entry: 0,
            prev: 0,
            prev_first: 0,
            first,
            last,
            link: vec![0u16; 4096],
            stack: Vec::with_capacity(4096),
        }
    }

    /// `lzw__clear_codes`: the dictionary reset, clear codes skipped, and
    /// the first code, which must be a colour, on the stack.
    pub(crate) fn clear_codes(&mut self, data: &[u8]) -> Result<(), Stop> {
        self.width = self.initial + 1;
        self.width_max = (1 << self.width) - 1;
        self.entry = (1 << self.initial) + 2;
        let mut code;
        loop {
            code = self.codes.read(data, self.width)?;
            if code != self.clear {
                break;
            }
        }
        if code > self.clear {
            return Err(Stop::Bad);
        }
        self.prev_first = code as u8;
        self.prev = code;
        self.stack.push(code as u8);
        Ok(())
    }

    /// `lzw_decode_continue`: the next code's string on the stack (last
    /// value first, so that popping gives it in order).
    fn next(&mut self, data: &[u8]) -> Result<(), Stop> {
        let code = self.codes.read(data, self.width)?;
        if code == self.clear {
            return self.clear_codes(data);
        }
        if code == self.eoi {
            return Err(Stop::End);
        }
        let entry = self.entry;
        if code > entry {
            return Err(Stop::Bad);
        }
        let (mut out, last_value) = if code < entry {
            (code, self.first[code as usize])
        } else {
            self.stack.push(self.prev_first);
            (self.prev, self.prev_first)
        };
        if entry < 4096 {
            let e = entry as usize;
            self.last[e] = last_value;
            self.first[e] = self.prev_first;
            self.link[e] = self.prev as u16;
            self.entry += 1;
        }
        if entry == self.width_max && self.width < 12 {
            self.width += 1;
            self.width_max = (1 << self.width) - 1;
        }
        self.prev_first = self.first[code as usize];
        self.prev = code;
        while out > self.clear {
            self.stack.push(self.last[out as usize]);
            out = self.link[out as usize] as u32;
        }
        self.stack.push(self.last[out as usize]);
        Ok(())
    }

    /// The next indices, as many as `out` holds: how many there are, before the
    /// data ends or is damaged.
    pub(crate) fn fill(&mut self, data: &[u8], out: &mut [u8]) -> usize {
        let mut n = 0;
        while n < out.len() {
            if self.stack.is_empty() {
                if self.next(data).is_err() {
                    return n;
                }
            }
            let k = self.stack.len().min(out.len() - n);
            let from = self.stack.len() - k;
            for (o, v) in out[n..n + k].iter_mut().zip(self.stack[from..].iter().rev()) {
                *o = *v;
            }
            self.stack.truncate(from);
            n += k;
        }
        n
    }

    /// The place in the file: everything before it is read.
    pub(crate) fn at(&self) -> usize {
        self.codes.block
    }
}

/// The first frame's colours: RGB for each index, black where the table has none.
fn colours(data: &[u8], scan: &Scan) -> [[u8; 3]; 256] {
    let mut t = [[0; 3]; 256];
    let table = scan.frames[0].lct.or(scan.gct);
    match table {
        Some((at, n)) => {
            for (i, c) in t.iter_mut().enumerate().take(n.min(256)) {
                *c = [data[at + 3 * i], data[at + 3 * i + 1], data[at + 3 * i + 2]];
            }
        }
        None => t[1] = [255, 255, 255],
    }
    t
}

/// The first frame's rows in the order the file holds them.
fn rows(h: usize, interlaced: bool) -> Box<dyn Iterator<Item = usize>> {
    if interlaced {
        Box::new([(0, 8), (4, 8), (2, 4), (1, 2)].into_iter().flat_map(move |(s, k)| (s..h).step_by(k)))
    } else {
        Box::new(0..h)
    }
}

/// The first frame decoded into `out` (the canvas as RGB, `scan.width * 3`
/// bytes a row) and laid on PAGE. Gives whether it covers all of that.
/// Err: libvips' error at load ("Invalid frame data").
pub(crate) fn decode(data: &[u8], scan: &Scan, out: &mut [u8]) -> Result<bool, &'static str> {
    for px in out.chunks_exact_mut(3) {
        px.copy_from_slice(&PAGE);
    }
    let f = &scan.frames[0];
    let (cw, ch) = (scan.width as usize, scan.height as usize);
    let (x0, y0) = (f.x as usize, f.y as usize);
    if x0 >= cw || y0 >= ch {
        return Ok(false);
    }
    let (w, h) = ((f.w as usize).min(cw - x0), (f.h as usize).min(ch - y0));
    if w == 0 || h == 0 || f.start == 0 {
        return Ok(false);
    }
    let lut = colours(data, scan);
    let skip = f.skipped().map(usize::from);
    let mut lzw = Lzw::new(data, f.start);
    match lzw.clear_codes(data) {
        Ok(()) => {}
        Err(Stop::End) => return Ok(false),
        Err(Stop::Bad) => return Err(BAD_FRAME),
    }
    let mut left = cw * ch;
    for y in rows(f.h as usize, f.interlaced) {
        let mut x = 0;
        while x < f.w as usize {
            let Some(v) = lzw.stack.pop() else {
                match lzw.next(data) {
                    Ok(()) => continue,
                    Err(Stop::End) => return Ok(false),
                    Err(Stop::Bad) => return Err(BAD_FRAME),
                }
            };
            if y < h && x < w && skip != Some(v as usize) {
                let at = ((y0 + y) * cw + x0 + x) * 3;
                out[at..at + 3].copy_from_slice(&lut[v as usize]);
                left -= 1;
            }
            x += 1;
        }
    }
    Ok(left == 0)
}

/// The first frame, what of it is see-through and what lies beside it empty,
/// by the animations' decoder (below), which gives the same pixels. The
/// Damaged error where its data end too soon: such a file is saved as `decode`
/// shows it.
pub(crate) fn decode_rgba(data: &[u8], scan: &Scan, budget: Budget, cancel: &AtomicI32) -> Result<Picture, Error> {
    let f = &scan.frames[0];
    let damaged = || Error::damaged(messages::damaged_said(BAD_FRAME));
    let sound = f.start > 0 && data.get(f.start).is_some_and(|&size| size < 12) && skip(data, f.start + 1).is_some();
    let (cw, ch, fw, fh) = (scan.width as usize, scan.height as usize, f.w as usize, f.h as usize);
    if !sound || f.x as usize + fw > cw || f.y as usize + fh > ch {
        return Err(damaged());
    }
    let len = ROOTS + fw * fh + SPARE;
    let mut picture = blank(Kind::Gif, 1, (scan.width, scan.height), true, 8, len as u64, budget)?;
    let mut store = anim::zeroed(len)?;
    if unpack(data, f.start, &mut store, cancel)? < fw * fh {
        return Err(damaged());
    }
    if fw == 0 || fh == 0 {
        return Ok(picture);
    }
    // (Where in the file each row is.)
    let mut place = crate::room::filled::<u32>(fh)?;
    (0..fh).for_each(|k| place[row_at(k, fh, f.interlaced)] = k as u32);
    let (lut, clear) = (palette(data, f.lct.or(scan.gct), f.skipped()), f.skipped());
    by_rows(&mut picture.samples, f.y..f.y + f.h, cw * 4, budget.workers, cancel, &|y, line| {
        if let Row::U8(line) = line {
            let row = &store[ROOTS + place[y] as usize * fw..][..fw];
            paint(&mut line[f.x as usize * 4..][..fw * 4], row, &lut, clear);
        }
    })?;
    Ok(picture)
}

/// The lut the gif crate's indices go through on the fast road: the same
/// colours as `decode` gives.
pub(crate) fn lut(data: &[u8], scan: &Scan) -> [[u8; 3]; 256] {
    let mut lut = colours(data, scan);
    if let Some(i) = scan.frames[0].skipped() {
        lut[i as usize] = PAGE;
    }
    lut
}

// -----------------------------------------------------------------------------
// The frames of an animation (P6-F8; the contract is `anim`'s).
//
// What browsers do, asked of Chrome 159's own decoder with files made for it,
// and Pillow does otherwise only where PHASE6_DESIGN 6.2 (the note on F8) says:
// the canvas is the screen, and a first frame that reaches further makes it
// larger, a later one is cut off; a frame that "restores the background" leaves
// its part see-through, whatever the background's index says; a disposal of 4 is
// 3, and 5 to 7 are 0; an index past the colour table is black; of two graphic
// control extensions before an image the later one counts; and the loop count
// is how often it plays again.

/// A frame as its blocks tell it.
struct Head {
    /// Where it lies, perhaps partly outside the canvas.
    at: Rect,
    interlaced: bool,
    /// The see-through index.
    clear: Option<u8>,
    after: After,
    ms: u32,
    lct: Option<(usize, usize)>,
    /// The place of the LZW minimum code size, and that after its sub-blocks.
    start: usize,
    end: usize,
}

enum Found {
    Frame(Head),
    /// The trailer, or the file's end between two blocks.
    End,
    Damaged(&'static str),
}

/// Past the sub-blocks at `at`; None when the file ends in them.
fn skip(data: &[u8], mut at: usize) -> Option<usize> {
    loop {
        match *data.get(at)? {
            0 => return Some(at + 1),
            n => at += n as usize + 1,
        }
    }
}

/// The next frame from `at` on. How often it plays goes to `again`, wherever
/// in the file that is said.
fn find(data: &[u8], mut at: usize, again: &mut Option<u16>) -> Found {
    let cut = Found::Damaged(CUT);
    let mut head = Head { at: Rect::default(), interlaced: false, clear: None, after: After::Stays, ms: 0, lct: None, start: 0, end: 0 };
    let mut promised = false;
    loop {
        match data.get(at) {
            Some(0x21) => {
                let label = data.get(at + 1);
                at += 2;
                let sub = |at: usize| data.get(at).and_then(|&n| data.get(at + 1..at + 1 + n as usize));
                let Some(first) = sub(at) else { return cut };
                if label == Some(&0xF9) && first.len() >= 4 {
                    promised = true;
                    // (All of it: a second one before the same image takes the first one's place.)
                    head.clear = (first[0] & 1 != 0).then_some(first[3]);
                    head.after = match first[0] >> 2 & 7 {
                        2 => After::Clear,
                        3 | 4 => After::Back,
                        _ => After::Stays,
                    };
                    head.ms = u16::from_le_bytes([first[1], first[2]]) as u32 * 10;
                }
                if label == Some(&0xFF) && (first.starts_with(b"NETSCAPE2.0") || first.starts_with(b"ANIMEXTS1.0")) {
                    if let Some([1, a, b, ..]) = sub(at + 1 + first.len()) {
                        *again = Some(u16::from_le_bytes([*a, *b]));
                    }
                }
                let Some(next) = skip(data, at) else { return cut };
                at = next;
            }
            Some(0x2C) => {
                let Some(d) = data.get(at + 1..at + 10) else { return cut };
                let side = |k: usize| u16::from_le_bytes([d[k], d[k + 1]]) as u32;
                head.at = Rect { x: side(0), y: side(2), w: side(4), h: side(6) };
                head.interlaced = d[8] & 0x40 != 0;
                at += 10;
                if d[8] & 0x80 != 0 {
                    let n = 2usize << (d[8] & 7);
                    head.lct = Some((at, n));
                    at += n * 3;
                }
                head.start = at;
                let Some(&size) = data.get(at) else { return cut };
                let Some(end) = skip(data, at + 1) else { return cut };
                if size >= 12 {
                    return Found::Damaged(BAD_FRAME);
                }
                head.end = end;
                return Found::Frame(head);
            }
            // (Zeros after the last frame are padding.)
            None if promised => return cut,
            None | Some(0x3B | 0) => return Found::End,
            Some(_) => return Found::Damaged(BAD_FRAME),
        }
    }
}

/// The `k`th row the file holds of a frame `h` high.
fn row_at(k: usize, h: usize, interlaced: bool) -> usize {
    if !interlaced {
        return k;
    }
    let mut k = k;
    for (from, step) in [(0, 8), (4, 8), (2, 4)] {
        let n = h.saturating_sub(from).div_ceil(step);
        if k < n {
            return from + k * step;
        }
        k -= n;
    }
    1 + 2 * k
}

/// The strings of one value each, in front of a frame's indices, where the
/// LZW table's first entries point: 2,048 for the largest code size, 11, and
/// the clear code's place. And room behind the indices for copies of 16.
const ROOTS: usize = 2049;
const SPARE: usize = 16;

/// What of a frame is unpacked, and where in the store beside the canvas.
/// The store holds the frame's indices; for a frame that goes back to what was
/// there before it, that takes their place row by row, so it is never larger
/// than the canvas (but for `ROOTS`, `SPARE`, and what lies outside).
struct Unpacked {
    /// The part on the canvas.
    on: Rect,
    /// Rows to unpack, in the file's order: up to the last that is on the canvas.
    rows: usize,
    /// Where `ROOTS` lies in the store, and how long the store must be.
    from: usize,
    len: u64,
}

fn unpacked(f: &Head, w: u32, h: u32) -> Unpacked {
    let on = f.at.on(w, h);
    let (fw, fh, vh) = (f.at.w as usize, f.at.h as usize, on.h as usize);
    // (In four passes: the last has the odd rows, behind all the even ones.)
    let rows = if f.interlaced && vh > 1 { fh.div_ceil(2) + vh / 2 } else { vh };
    // Row k of what is kept ends before row k + 1 of the indices begins.
    let from = if f.after == After::Back { (on.w as usize * 4).saturating_sub(fw) * vh } else { 0 };
    Unpacked { on, rows, from, len: (from + ROOTS + SPARE) as u64 + fw as u64 * rows as u64 }
}

/// The bits of a frame's sub-blocks, low bits first.
struct Bits<'a> {
    data: &'a [u8],
    at: usize,
    /// Bytes of this sub-block still to come.
    left: usize,
    acc: u64,
    n: u32,
    cancel: &'a AtomicI32,
}

/// So many codes are read at a time, when the bits of as many are there.
const AT_ONCE: usize = 4;

impl Bits<'_> {
    /// Enough for `AT_ONCE` codes of 12 bits; fewer when the data end, or on a cancel.
    #[inline(always)]
    fn fill(&mut self) {
        if self.left >= 8 {
            let word: [u8; 8] = self.data[self.at..self.at + 8].try_into().unwrap();
            self.acc |= u64::from_le_bytes(word) << self.n;
            let whole = (63 - self.n) / 8;
            self.at += whole as usize;
            self.left -= whole as usize;
            self.n += whole * 8;
        } else {
            self.byte_by_byte();
        }
    }

    /// (In place, like all of this: a call would keep the bits in memory, and
    /// they are wanted for every code.)
    #[inline(always)]
    fn byte_by_byte(&mut self) {
        if self.cancel.load(Ordering::Relaxed) != 0 {
            return;
        }
        while self.n <= 56 {
            if self.left == 0 {
                // (`find` has walked these sub-blocks: the empty one that ends
                // them is there, and this stays on it.)
                self.left = self.data[self.at] as usize;
                if self.left == 0 {
                    break;
                }
                self.at += 1;
            }
            self.acc |= (self.data[self.at] as u64) << self.n;
            self.at += 1;
            self.left -= 1;
            self.n += 8;
        }
    }

    #[inline(always)]
    fn take(&mut self, width: u32) -> usize {
        let code = self.acc & ((1 << width) - 1);
        self.acc >>= width;
        self.n -= width;
        code as usize & 4095
    }
}

/// The LZW data at `start` unpacked: at most `out.len() - ROOTS - SPARE` indices
/// after the roots. Gives how many came; fewer when the data ends early, which
/// is no complaint, as for the first frame (`decode`).
///
/// A code adds the string of the code before it and the value after that to the
/// table, and both stand in what was unpacked already, one behind the other. So
/// the table is where each code's string begins there: it ends one value into
/// the next one's, and is copied, not followed link by link.
fn unpack(data: &[u8], start: usize, out: &mut [u8], cancel: &AtomicI32) -> Result<usize, Error> {
    let size = data[start] as u32;
    let clear = 1usize << size;
    // (A frame has less than 2^32 indices, the roots included.)
    let mut table = [0u32; 4098];
    for v in 0..=clear {
        table[v] = v as u32;
        out[v] = v as u8;
    }
    let mut bits = Bits { data, at: start + 1, left: 0, acc: 0, n: 0, cancel };
    let end = out.len() - SPARE;
    let mut at = ROOTS;
    'clear: loop {
        let (mut width, mut next) = (size + 1, clear + 2);
        loop {
            // The codes of this width: up to the one after which the table's
            // next place has a number too long for it. (A code size of 1 or 0,
            // which there shouldn't be, starts with one such code.) In a full
            // table, which changes no more: all up to a clear code.
            let full = next > 4096;
            let mut run = if full { usize::MAX } else { ((1 << width) + 1usize).saturating_sub(next).max(1) };
            while run > 0 {
                bits.fill();
                let codes = if bits.n >= 12 * AT_ONCE as u32 { run.min(AT_ONCE) } else { (bits.n >= width) as usize };
                if codes == 0 {
                    break 'clear;
                }
                run -= codes;
                for _ in 0..codes {
                    let code = bits.take(width);
                    if at > end {
                        break 'clear;
                    }
                    if code.wrapping_sub(clear) < 2 || code >= next {
                        if code == clear {
                            continue 'clear;
                        }
                        if code == clear + 1 || at == end {
                            break 'clear;
                        }
                        return Err(Error::damaged(messages::damaged_said(BAD_FRAME)));
                    }
                    table[next] = at as u32;
                    let from = table[code] as usize;
                    let len = table[code + 1] as usize - from + (code > clear) as usize;
                    out.copy_within(from..from + 16, at);
                    if len > 16 || code + 1 == next {
                        for k in (16..len.min(end - at)).step_by(16) {
                            out.copy_within(from + k..from + k + 16, at + k);
                        }
                        if code + 1 == next && at + len <= end {
                            // (Its last value is its first, which wasn't there yet.)
                            out[at + len - 1] = out[at];
                        }
                    }
                    at += len;
                    next += !full as usize;
                }
            }
            width = (width + 1).min(12);
        }
    }
    if cancel.load(Ordering::Relaxed) != 0 {
        return Err(Error::cancelled());
    }
    Ok(at.min(end) - ROOTS)
}

/// The part of `row` between its first and its last value that isn't `t`.
fn between(row: &[u8], t: u8) -> Option<(usize, usize)> {
    const STEP: usize = 32;
    let nothing = |c: &[u8]| c.iter().fold(true, |all, &v| all & (v == t));
    let from = row.chunks(STEP).position(|c| !nothing(c))? * STEP;
    let to = row.len() - row.rchunks(STEP).position(|c| !nothing(c))? * STEP;
    Some((from + row[from..].iter().position(|&v| v != t)?, 1 + row[..to].iter().rposition(|&v| v != t)?))
}

/// `row`'s colours over `line` (RGBA), but for the see-through index: what of it was drawn.
fn paint(line: &mut [u8], row: &[u8], lut: &[u32; 256], clear: Option<u8>) -> Option<(usize, usize)> {
    let (from, to) = clear.map_or(Some((0, row.len())), |t| between(row, t)).filter(|(from, to)| from < to)?;
    let px = line[from * 4..to * 4].chunks_exact_mut(4).zip(&row[from..to]);
    match clear {
        None => px.for_each(|(o, &i)| o.copy_from_slice(&lut[i as usize].to_ne_bytes())),
        Some(t) => px.for_each(|(o, &i)| {
            let there = u32::from_ne_bytes([o[0], o[1], o[2], o[3]]);
            let v = if i == t { there } else { lut[i as usize] };
            o.copy_from_slice(&v.to_ne_bytes());
        }),
    }
    Some((from, to))
}

/// A frame's part of the canvas, and what becomes of it before the next.
struct Before {
    after: After,
    on: Rect,
    height: usize,
    interlaced: bool,
}

/// The frames of a GIF (`anim`).
pub(crate) struct GifFrames {
    data: Mapped,
    info: Info,
    gct: Option<(usize, usize)>,
    /// The first block, and the one to go on with.
    first: usize,
    at: usize,
    canvas: Canvas,
    /// See `Unpacked`.
    store: Vec<u8>,
    before: Option<Before>,
}

impl GifFrames {
    /// The frames of this GIF; None when it has fewer than two whole ones.
    pub(crate) fn read(file: Mapped, budget: Budget) -> Result<Option<GifFrames>, Error> {
        let data = file.bytes();
        if data.len() < 13 || !data.starts_with(b"GIF8") {
            return Ok(None);
        }
        let mut first = 13;
        let mut gct = None;
        if data[10] & 0x80 != 0 {
            let n = 2usize << (data[10] & 7);
            gct = Some((first, n));
            first += n * 3;
        }
        touch(data);
        let mut again = None;
        let Found::Frame(head) = find(data, first, &mut again) else { return Ok(None) };
        let side = |k: usize| u16::from_le_bytes([data[k], data[k + 1]]) as u32;
        let (w, h) = (side(6).max(head.at.x + head.at.w).max(1), side(8).max(head.at.y + head.at.h).max(1));
        // The whole file, once.
        let mut alpha = Alpha::new(w, h);
        let (mut at, mut frames, mut store) = (first, 0, 0);
        while let Found::Frame(f) = find(data, at, &mut again) {
            let u = unpacked(&f, w, h);
            alpha.frame(u.on, f.clear.is_some(), false, f.after);
            store = store.max(u.len);
            at = f.end;
            frames += 1;
        }
        if frames < 2 {
            return Ok(None);
        }
        anim::fits("GIF", w, h, store, budget)?;
        let loops = again.map_or(1, |n| if n == 0 { 0 } else { n as u32 + 1 });
        let info = Info { width: w, height: h, frames: Some(frames), loops, alpha: alpha.alpha, turn: 1, icc: None };
        let canvas = Canvas::new(&info);
        Ok(Some(GifFrames { data: file, info, gct, first, at: first, canvas, store: Vec::new(), before: None }))
    }

    /// What the frame before leaves behind: the part of the canvas that changes.
    fn go_back(&mut self) -> Rect {
        let Some(b) = self.before.take() else { return Rect::default() };
        match b.after {
            After::Stays => return Rect::default(),
            After::Clear => self.canvas.clear(b.on),
            After::Back => {
                let row = b.on.w as usize * 4;
                let there = (0..b.height).map(|k| row_at(k, b.height, b.interlaced)).filter(|&y| y < b.on.h as usize);
                for (y, kept) in there.zip(self.store.chunks_exact(row.max(1))) {
                    self.canvas.row(b.on, y).copy_from_slice(kept);
                }
            }
        }
        b.on
    }
}

/// The colours of a frame's indices, the see-through one's bytes all 0.
fn palette(data: &[u8], table: Option<(usize, usize)>, clear: Option<u8>) -> [u32; 256] {
    let mut lut = [u32::from_ne_bytes([0, 0, 0, 255]); 256];
    match table {
        Some((at, n)) => {
            for (o, c) in lut.iter_mut().zip(data[at..at + n * 3].chunks_exact(3)) {
                *o = u32::from_ne_bytes([c[0], c[1], c[2], 255]);
            }
        }
        // (libnsgif's two colours, as in `colours`.)
        None => lut[1] = u32::MAX,
    }
    if let Some(t) = clear {
        lut[t as usize] = 0;
    }
    lut
}

impl anim::Source for GifFrames {
    fn info(&self) -> &Info {
        &self.info
    }

    fn step(&mut self, cancel: &AtomicI32) -> Result<Option<Shown>, Error> {
        let f = match find(&self.data, self.at, &mut None) {
            Found::Frame(f) => f,
            Found::End => return Ok(None),
            Found::Damaged(words) => return Err(Error::damaged(messages::damaged_said(words))),
        };
        let mut changed = if self.at == self.first {
            self.canvas.begin()?;
            self.canvas.whole()
        } else {
            self.go_back()
        };
        let u = unpacked(&f, self.info.width, self.info.height);
        let len = u.len as usize;
        if self.store.len() < len {
            self.store = Vec::new();
            self.store = anim::zeroed(len)?;
        }
        let got = unpack(&self.data, f.start, &mut self.store[u.from..len], cancel)?;
        let lut = palette(&self.data, f.lct.or(self.gct), f.clear);
        let (vw, fw) = (u.on.w as usize, f.at.w as usize);
        let mut row = anim::zeroed(if f.after == After::Back { vw } else { 0 })?;
        let mut kept = 0;
        for k in 0..u.rows {
            let y = row_at(k, f.at.h as usize, f.interlaced);
            if y >= u.on.h as usize {
                continue;
            }
            let from = u.from + ROOTS + k * fw;
            let came = got.saturating_sub(k * fw).min(vw);
            let line = self.canvas.row(u.on, y);
            let indices = if f.after == After::Back {
                row.copy_from_slice(&self.store[from..from + vw]);
                self.store[kept..kept + vw * 4].copy_from_slice(line);
                kept += vw * 4;
                &row[..came]
            } else {
                &self.store[from..from + came]
            };
            if let Some((a, b)) = paint(line, indices, &lut, f.clear) {
                changed = changed.with(Rect { x: u.on.x + a as u32, y: u.on.y + y as u32, w: (b - a) as u32, h: 1 });
            }
        }
        self.at = f.end;
        self.before = Some(Before { after: f.after, on: u.on, height: f.at.h as usize, interlaced: f.interlaced });
        Ok(Some(Shown { ms: f.ms, changed }))
    }

    fn canvas(&self) -> &[u8] {
        &self.canvas.px
    }

    fn rewind(&mut self) {
        self.at = self.first;
        self.before = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A GIF: screen `sw` x `sh`, a 4-colour global table, one frame
    /// (`x`, `y`, `w`, `h`) whose LZW data is `lzw` (min code size 2) in
    /// one sub-block, `gce` its graphic control extension's flags and
    /// index if any.
    fn file(sw: u16, sh: u16, rect: (u16, u16, u16, u16), lzw: &[u8], gce: Option<(u8, u8)>, trailer: bool) -> Vec<u8> {
        let mut g = b"GIF89a".to_vec();
        g.extend_from_slice(&sw.to_le_bytes());
        g.extend_from_slice(&sh.to_le_bytes());
        g.extend_from_slice(&[0x81, 0, 0]);
        g.extend_from_slice(&[10, 20, 30, 200, 0, 0, 0, 200, 0, 0, 0, 200]);
        if let Some((flags, index)) = gce {
            g.extend_from_slice(&[0x21, 0xF9, 4, flags, 0, 0, index, 0]);
        }
        g.push(0x2C);
        for v in [rect.0, rect.1, rect.2, rect.3] {
            g.extend_from_slice(&v.to_le_bytes());
        }
        g.extend_from_slice(&[0, 2, lzw.len() as u8]);
        g.extend_from_slice(lzw);
        g.push(0);
        if trailer {
            g.push(0x3B);
        }
        g
    }

    /// Codes of `width` bits packed low bits first.
    fn pack(codes: &[(u32, u32)]) -> Vec<u8> {
        let (mut acc, mut n, mut out) = (0u64, 0u32, Vec::new());
        for &(c, w) in codes {
            acc |= (c as u64) << n;
            n += w;
            while n >= 8 {
                out.push(acc as u8);
                acc >>= 8;
                n -= 8;
            }
        }
        if n > 0 {
            out.push(acc as u8);
        }
        out
    }

    #[test]
    fn rows_of_a_frame_that_reaches_out_of_the_canvas() {
        for (h, on) in (1..40u32).flat_map(|h| (0..=h).map(move |on| (h, on))) {
            for interlaced in [false, true] {
                let f = Head { at: Rect { x: 0, y: 0, w: 2, h }, interlaced, clear: None, after: After::Stays, ms: 0, lct: None, start: 0, end: 0 };
                let last = (0..h as usize).rfind(|&k| row_at(k, h as usize, interlaced) < on as usize);
                assert_eq!(unpacked(&f, 5, on).rows, last.map_or(0, |k| k + 1), "{on} of {h} rows, {interlaced}");
            }
        }
    }

    #[test]
    fn a_code_size_of_1_or_0_widens_after_its_first_code() {
        let go = AtomicI32::new(0);
        let unpacked = |size: u8, codes: &[(u32, u32)], n: usize| {
            let lzw = pack(codes);
            let data = [&[size, lzw.len() as u8][..], &lzw, &[0]].concat();
            let mut out = vec![9; ROOTS + n + SPARE];
            unpack(&data, 0, &mut out, &go).map(|got| out[ROOTS..ROOTS + got].to_vec())
        };
        // Clear, 1, 0, 4 (= 1 0), 5 (= 0 1), 1, end, as Chrome and ffmpeg read it: the first place in the table is 4.
        assert_eq!(unpacked(1, &[(2, 2), (1, 2), (0, 3), (4, 3), (5, 3), (1, 3), (3, 4)], 20).unwrap(), [1, 0, 1, 0, 0, 1, 1]);
        assert_eq!(unpacked(0, &[(1, 1), (0, 1), (3, 2), (4, 3), (2, 3)], 20).unwrap(), [0; 6]);
        // Nothing after the last value that is wanted is looked at.
        let bad = [(4, 3), (1, 3), (3, 3), (0, 3), (15, 4), (15, 4)];
        assert_eq!(unpacked(2, &bad, 2).unwrap(), [1, 3]);
        assert_eq!(unpacked(2, &bad, 3).unwrap(), [1, 3, 0]);
        assert!(unpacked(2, &bad, 4).is_err());
    }

    #[test]
    fn editor_screens_become_the_first_frame() {
        let lzw = pack(&[(4, 3), (1, 3), (5, 3)]);
        let s = scan(&file(640, 480, (0, 0, 10, 10), &lzw, None, true));
        assert_eq!((s.width, s.height, s.count), (10, 10, 1));
        let s = scan(&file(20, 10, (15, 5, 10, 10), &lzw, None, true));
        assert_eq!((s.width, s.height), (25, 15));
        let s = scan(&file(3000, 10, (0, 0, 3000, 10), &lzw, None, true));
        assert_eq!((s.width, s.height), (3000, 10));
    }

    #[test]
    fn a_cut_first_frame_is_an_error_only_when_strict() {
        let lzw = pack(&[(4, 3), (1, 3), (2, 3), (3, 3), (5, 4)]);
        let whole = file(4, 1, (0, 0, 4, 1), &lzw, None, true);
        let cut = &whole[..whole.len() - 3];
        let s = scan(cut);
        assert!(s.cut);
        assert_eq!(s.open(true).unwrap_err(), CUT);
        let loose = s.open(false).unwrap();
        assert_eq!((loose.count, loose.frames[0].transparency, loose.warning), (1, true, Some(CUT)));
        // Cut in the descriptor: no frame either way.
        let s = scan(&whole[..13 + 12 + 5]);
        assert_eq!(s.open(true).unwrap_err(), CUT);
        assert_eq!(s.open(false).unwrap_err(), NO_FRAMES);
        // No trailer: no complaint.
        let s = scan(&whole[..whole.len() - 1]);
        assert!(s.open(true).is_ok() && s.warning.is_none());
    }

    #[test]
    fn lzw_as_libnsgif() {
        let dec = |codes: &[(u32, u32)]| {
            let g = file(4, 1, (0, 0, 4, 1), &pack(codes), None, true);
            let s = scan(&g).open(true).unwrap();
            let mut out = vec![0u8; 12];
            decode(&g, &s, &mut out).map(|_| out)
        };
        let red = [200, 0, 0];
        let blue = [0, 0, 200];
        // clear, 1, 3, end: two pixels, the rest is the page.
        let got = dec(&[(4, 3), (1, 3), (3, 3), (5, 3)]).unwrap();
        assert_eq!(got, [red, blue, PAGE, PAGE].concat());
        // An end code straight after a clear is bad data.
        assert_eq!(dec(&[(4, 3), (5, 3)]).unwrap_err(), BAD_FRAME);
        // A code past the table.
        assert_eq!(dec(&[(4, 3), (1, 3), (7, 3)]).unwrap_err(), BAD_FRAME);
        // KwKwK: clear, 1, 6 (= 1 1), 7 (= 1 1 1, cut to the frame).
        let got = dec(&[(4, 3), (1, 3), (6, 3), (7, 4)]).unwrap();
        assert_eq!(got, [red; 4].concat());
    }
}

