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
//! - libvips gives 4 bands when any frame the scan counted has the
//!   transparency flag, else 3; Python lays 4 on PAGE (transparent: PAGE).
//! - The first frame is decoded onto a transparent canvas (0, 0, 0, 0):
//!   its transparent index is left so, an index past its colour table is
//!   (0, 0, 0, 0) too (a GIF without a global table has black and white
//!   for 0 and 1). The LZW is libnsgif's: a first code after a clear that
//!   is not a colour (the end code included) or a code past the table is
//!   "Invalid frame data", an error at load with either setting; an end
//!   code later, a block terminator, or data that runs out ends the frame
//!   there, the rest left transparent.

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

    /// libvips' bands: 4 when a counted frame has transparency.
    pub(crate) fn four(&self) -> bool {
        self.frames[..self.count].iter().any(|f| f.transparency)
    }
}

/// `nsgif_data_scan` on the whole file.
pub(crate) fn scan(data: &[u8]) -> Scan {
    // The scan hops from sub-block to sub-block, 256 bytes at a time. On a
    // file's fresh mapping every page it reaches is a fault, and taken so
    // they cost about twice what touching the pages in order first does
    // (photo.gif, 8.3 MB in a new process: scan 3.4 ms; touch 1.6 ms, then
    // scan 0.3 ms; P5-6). The LZW reads every page at load anyway.
    for at in (0..data.len()).step_by(4096) {
        std::hint::black_box(data[at]);
    }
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
enum Stop {
    /// An end code, a block terminator or the end of the data: the frame
    /// ends there.
    End,
    /// "Invalid frame data".
    Bad,
}

/// libnsgif's code reader: LZW codes from the sub-blocks after `start`.
struct Codes<'a> {
    data: &'a [u8],
    next_block: usize,
    block: usize,
    bit: usize,
    bits: usize,
}

impl Codes<'_> {
    /// `lzw__block_advance`: the next sub-block, or why there is none.
    fn advance(&mut self) -> Result<(), Stop> {
        let next = self.next_block;
        if next >= self.data.len() {
            return Err(Stop::End);
        }
        let size = self.data[next] as usize;
        if next + size >= self.data.len() {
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
    fn read(&mut self, width: u32) -> Result<u32, Stop> {
        let (mut code, mut got) = (0u32, 0u32);
        while got < width {
            if self.bit >= self.bits {
                self.advance()?;
                continue;
            }
            let byte = self.data[self.block + (self.bit >> 3)] as u32;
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
struct Lzw<'a> {
    codes: Codes<'a>,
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

impl<'a> Lzw<'a> {
    fn new(data: &'a [u8], start: usize) -> Lzw<'a> {
        let m = data[start] as u32;
        let clear = 1u32 << m;
        let mut first = vec![0u8; 4096];
        let mut last = vec![0u8; 4096];
        for i in 0..clear as usize {
            first[i] = i as u8;
            last[i] = i as u8;
        }
        Lzw {
            codes: Codes { data, next_block: start + 1, block: 0, bit: 0, bits: 0 },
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
    fn clear_codes(&mut self) -> Result<(), Stop> {
        self.width = self.initial + 1;
        self.width_max = (1 << self.width) - 1;
        self.entry = (1 << self.initial) + 2;
        let mut code;
        loop {
            code = self.codes.read(self.width)?;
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
    fn next(&mut self) -> Result<(), Stop> {
        let code = self.codes.read(self.width)?;
        if code == self.clear {
            return self.clear_codes();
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
}

/// libnsgif's colour table for the first frame: RGB for each index, or
/// None for an entry with nothing in it (0, 0, 0, 0).
fn colours(data: &[u8], scan: &Scan) -> [Option<[u8; 3]>; 256] {
    let mut t = [None; 256];
    let table = scan.frames[0].lct.or(scan.gct);
    match table {
        Some((at, n)) => {
            for (i, c) in t.iter_mut().enumerate().take(n.min(256)) {
                *c = Some([data[at + 3 * i], data[at + 3 * i + 1], data[at + 3 * i + 2]]);
            }
        }
        None => {
            t[0] = Some([0, 0, 0]);
            t[1] = Some([255, 255, 255]);
        }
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

/// What a pixel left as libnsgif found it (0, 0, 0, 0) becomes: PAGE
/// where libvips gives 4 bands, else black.
pub(crate) fn blank(four: bool) -> [u8; 3] {
    if four {
        crate::PAGE
    } else {
        [0, 0, 0]
    }
}

/// The first frame decoded into `out` (the canvas as RGB, `scan.width * 3`
/// bytes a row) as libvips hands it to Python and Python lays it on PAGE.
/// Err: libvips' error at load ("Invalid frame data").
pub(crate) fn decode(data: &[u8], scan: &Scan, out: &mut [u8]) -> Result<(), &'static str> {
    let four = scan.four();
    let none = blank(four);
    for px in out.chunks_exact_mut(3) {
        px.copy_from_slice(&none);
    }
    let f = &scan.frames[0];
    let (cw, ch) = (scan.width as usize, scan.height as usize);
    let (x0, y0) = (f.x as usize, f.y as usize);
    if x0 >= cw || y0 >= ch {
        return Ok(());
    }
    let (w, h) = ((f.w as usize).min(cw - x0), (f.h as usize).min(ch - y0));
    if w == 0 || h == 0 || f.start == 0 {
        return Ok(());
    }
    let lut: Vec<[u8; 3]> = colours(data, scan).iter().map(|c| c.unwrap_or(none)).collect();
    let skip = if f.transparency { f.index.map(|i| i as usize) } else { None };
    let mut lzw = Lzw::new(data, f.start);
    match lzw.clear_codes() {
        Ok(()) => {}
        Err(Stop::End) => return Ok(()),
        Err(Stop::Bad) => return Err(BAD_FRAME),
    }
    for y in rows(f.h as usize, f.interlaced) {
        let mut x = 0;
        while x < f.w as usize {
            let Some(v) = lzw.stack.pop() else {
                match lzw.next() {
                    Ok(()) => continue,
                    Err(Stop::End) => return Ok(()),
                    Err(Stop::Bad) => return Err(BAD_FRAME),
                }
            };
            if y < h && x < w && skip != Some(v as usize) {
                let at = ((y0 + y) * cw + x0 + x) * 3;
                out[at..at + 3].copy_from_slice(&lut[v as usize]);
            }
            x += 1;
        }
    }
    Ok(())
}

/// The lut the gif crate's indices go through on the fast road: the same
/// colours as `decode` gives.
pub(crate) fn lut(data: &[u8], scan: &Scan) -> [[u8; 3]; 256] {
    let four = scan.four();
    let none = blank(four);
    let f = &scan.frames[0];
    let skip = if f.transparency { f.index } else { None };
    let mut lut = [none; 256];
    for (i, c) in colours(data, scan).iter().enumerate() {
        if skip != Some(i as u8) {
            lut[i] = c.unwrap_or(none);
        }
    }
    lut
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
        assert_eq!((loose.count, loose.four(), loose.warning), (1, true, Some(CUT)));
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
            decode(&g, &s, &mut out).map(|()| out)
        };
        let red = [200, 0, 0];
        let blue = [0, 0, 200];
        // clear, 1, 3, end: two pixels, the rest black (3 bands).
        let got = dec(&[(4, 3), (1, 3), (3, 3), (5, 3)]).unwrap();
        assert_eq!(got, [red, blue, [0, 0, 0], [0, 0, 0]].concat());
        // An end code straight after a clear is bad data.
        assert_eq!(dec(&[(4, 3), (5, 3)]).unwrap_err(), BAD_FRAME);
        // A code past the table.
        assert_eq!(dec(&[(4, 3), (1, 3), (7, 3)]).unwrap_err(), BAD_FRAME);
        // KwKwK: clear, 1, 6 (= 1 1), 7 (= 1 1 1, cut to the frame).
        let got = dec(&[(4, 3), (1, 3), (6, 3), (7, 4)]).unwrap();
        assert_eq!(got, [red; 4].concat());
    }
}

