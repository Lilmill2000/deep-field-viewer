//! From the inflated stream to rows of 8-bit RGB in the caller's buffer (or,
//! for the rich road, of what rich.rs makes): unfilter, convert the colour
//! type, de-interlace, report progress.
use super::container::{pass_size, Header, A7_DX, A7_DY, A7_XS, A7_YS};
#[cfg(target_arch = "x86_64")]
use super::convert;
use super::inflate::Error;
use super::pipe::{ChunkSource, Parts, Watch};
use super::rich::{PngMore, Rich};
use super::unfilter::Unfilter;
use crate::cpu::Level;
use crate::zeroed;
use std::cell::Cell;

pub struct Target<'a> {
    pub dst: *mut u8,
    pub stride: isize,
    /// Bytes from a pixel to the next in its row: a pixel's own size, or
    /// others when the picture is turned as it is decoded (rich.rs).
    pub step: isize,
    /// Rows in a band (usize::MAX: one call at the end).
    pub band: usize,
    pub watch: &'a Watch,
}

/// `c` at opacity `a` over the page colour `p`: (c * a + p * (255 - a)) / 255, rounded.
#[inline(always)]
pub fn over(c: u8, a: u8, p: u8) -> u8 {
    let v = c as u32 * a as u32 + p as u32 * (255 - a as u32) + 127;
    ((v + 1 + (v >> 8)) >> 8) as u8
}

enum Kind {
    Rgb8,
    Rgb8Key([u8; 3]),
    Rgb16(Option<[u8; 6]>),
    Rgba8,
    Rgba16,
    Gray8,
    /// Grey or palette samples of 1 to 8 bits looked up in a table.
    Lut(u8, Box<[[u8; 3]; 256]>),
    Gray16(Option<[u8; 2]>),
    Ga8,
    Ga16,
    /// Not RGB on a page, but all that is there.
    Rich(Rich),
}

/// How this file's samples become RGB. What is transparent shows the page.
pub struct Conv {
    kind: Kind,
    /// Bytes of a pixel it makes: 3 but for `Rich`.
    px: usize,
    page: [u8; 3],
    /// The vector routines may be used (the CPU level allows SSSE3).
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    fast: bool,
    /// So far all opacity was whole.
    whole: Cell<bool>,
}

impl Conv {
    pub fn new(h: &Header, page: [u8; 3], level: Level) -> Result<Conv, Error> {
        let bd = h.bit_depth;
        let kind = match h.color_type {
            0 => {
                let key = if h.has_trns && h.trns.len() == 2 { Some([h.trns[0], h.trns[1]]) } else { None };
                if bd == 16 {
                    Kind::Gray16(key)
                } else if bd == 8 && key.is_none() {
                    Kind::Gray8
                } else {
                    let max = (1u32 << bd) - 1;
                    let mut lut = Box::new([[0u8; 3]; 256]);
                    for v in 0..=max {
                        let g = (v * 255 / max) as u8;
                        lut[v as usize] = [g, g, g];
                    }
                    if let Some(k) = key {
                        let k = (((k[0] as u32) << 8) | k[1] as u32) & max;
                        lut[k as usize] = page;
                    }
                    Kind::Lut(bd, lut)
                }
            }
            2 => {
                let key = if h.has_trns && h.trns.len() == 6 {
                    Some([h.trns[0], h.trns[1], h.trns[2], h.trns[3], h.trns[4], h.trns[5]])
                } else {
                    None
                };
                match (bd, key) {
                    (8, None) => Kind::Rgb8,
                    (8, Some(k)) => Kind::Rgb8Key([k[1], k[3], k[5]]),
                    (_, k) => Kind::Rgb16(k),
                }
            }
            3 => {
                if h.palette.is_empty() {
                    return Err(Error::BadHeader);
                }
                let mut lut = Box::new([[0u8; 3]; 256]);
                for (i, p) in h.palette.chunks_exact(3).enumerate() {
                    let a = if h.has_trns { h.trns.get(i).copied().unwrap_or(255) } else { 255 };
                    lut[i] = [over(p[0], a, page[0]), over(p[1], a, page[1]), over(p[2], a, page[2])];
                }
                Kind::Lut(bd, lut)
            }
            4 => {
                if bd == 8 {
                    Kind::Ga8
                } else {
                    Kind::Ga16
                }
            }
            6 => {
                if bd == 8 {
                    Kind::Rgba8
                } else {
                    Kind::Rgba16
                }
            }
            _ => return Err(Error::BadHeader),
        };
        Ok(Conv { kind, px: 3, page, fast: level >= Level::Sse41, whole: Cell::new(true) })
    }

    /// Everything the file holds, as `more` says.
    pub fn rich(h: &Header, more: PngMore) -> Result<Conv, Error> {
        Ok(Conv { kind: Kind::Rich(Rich::new(h, more)?), px: more.size(), page: [0; 3], fast: false, whole: Cell::new(true) })
    }

    /// Whether each pixel has an opacity of its own, and that of all that were
    /// converted was whole (in 8 bits). A single see-through colour isn't looked for.
    pub fn opaque(&self) -> bool {
        matches!(self.kind, Kind::Rgba8 | Kind::Rgba16 | Kind::Ga8 | Kind::Ga16) && self.whole.get()
    }

    /// Are the unfiltered samples the target's bytes already, and in its order?
    pub fn direct(&self, t: &Target) -> bool {
        matches!(self.kind, Kind::Rgb8 | Kind::Rich(Rich::Same)) && t.step == self.px as isize
    }

    /// The pixels the vector routines do at the start of a row.
    #[cfg(target_arch = "x86_64")]
    fn row_fast(&self, src: &[u8], w: usize, dst: &mut [u8]) -> usize {
        if !self.fast {
            return 0;
        }
        let (s, d) = (src.as_ptr(), dst.as_mut_ptr());
        let page = self.page;
        // Grey with alpha stays grey only over a grey page.
        let grey_page = page[0] == page[1] && page[1] == page[2];
        let look = |(done, whole): (usize, bool)| {
            self.whole.set(self.whole.get() && whole);
            done
        };
        // SAFETY: `fast` is only set at a CPU level that has SSSE3; each arm
        // checks that `src` holds the bytes its routine reads for `w` pixels,
        // and `dst` holds `w * 3` (cut to that by the caller).
        unsafe {
            match &self.kind {
                Kind::Rgba8 if src.len() >= w * 4 => look(convert::rgba8(s, w, d, page)),
                Kind::Rgba16 if src.len() >= w * 8 => look(convert::rgba16(s, w, d, page)),
                Kind::Rgb16(None) if src.len() >= w * 6 => convert::rgb16(s, w, d),
                Kind::Gray8 if src.len() >= w => convert::gray8(s, w, d),
                Kind::Gray16(None) if src.len() >= w * 2 => convert::gray16(s, w, d),
                Kind::Ga8 if grey_page && src.len() >= w * 2 => look(convert::ga8(s, w, d, page[0])),
                Kind::Ga16 if grey_page && src.len() >= w * 4 => look(convert::ga16(s, w, d, page[0])),
                _ => 0,
            }
        }
    }

    #[cfg(not(target_arch = "x86_64"))]
    fn row_fast(&self, _src: &[u8], _w: usize, _dst: &mut [u8]) -> usize {
        0
    }

    /// Convert `w` pixels of unfiltered samples to RGB.
    pub fn row(&self, src: &[u8], w: usize, dst: &mut [u8]) {
        let dst = &mut dst[..w * self.px];
        if let Kind::Rich(r) = &self.kind {
            return r.row(src, w, dst);
        }
        // The vector routines do most of the row; `x` pixels are done.
        let x = self.row_fast(src, w, dst);
        let dst = &mut dst[x * 3..];
        let src = match &self.kind {
            Kind::Rgba8 | Kind::Ga16 => &src[x * 4..],
            Kind::Rgba16 => &src[x * 8..],
            Kind::Rgb16(_) => &src[x * 6..],
            Kind::Gray8 => &src[x..],
            Kind::Gray16(_) | Kind::Ga8 => &src[x * 2..],
            _ => src,
        };
        let w = w - x;
        let page = self.page;
        let mut all = 255u8;
        match &self.kind {
            Kind::Rgb8 => dst.copy_from_slice(&src[..w * 3]),
            Kind::Rgb8Key(k) => {
                for (d, s) in dst.chunks_exact_mut(3).zip(src.chunks_exact(3)) {
                    if s == k {
                        d.copy_from_slice(&page);
                    } else {
                        d.copy_from_slice(s);
                    }
                }
            }
            Kind::Rgb16(None) => {
                for (d, s) in dst.chunks_exact_mut(3).zip(src.chunks_exact(6)) {
                    d[0] = s[0];
                    d[1] = s[2];
                    d[2] = s[4];
                }
            }
            Kind::Rgb16(Some(k)) => {
                for (d, s) in dst.chunks_exact_mut(3).zip(src.chunks_exact(6)) {
                    if s == k {
                        d.copy_from_slice(&page);
                    } else {
                        d[0] = s[0];
                        d[1] = s[2];
                        d[2] = s[4];
                    }
                }
            }
            Kind::Rgba8 => {
                for (d, s) in dst.chunks_exact_mut(3).zip(src.chunks_exact(4)) {
                    let a = s[3];
                    all &= a;
                    d[0] = over(s[0], a, page[0]);
                    d[1] = over(s[1], a, page[1]);
                    d[2] = over(s[2], a, page[2]);
                }
            }
            Kind::Rgba16 => {
                for (d, s) in dst.chunks_exact_mut(3).zip(src.chunks_exact(8)) {
                    let a = s[6];
                    all &= a;
                    d[0] = over(s[0], a, page[0]);
                    d[1] = over(s[2], a, page[1]);
                    d[2] = over(s[4], a, page[2]);
                }
            }
            Kind::Gray8 => {
                for (d, s) in dst.chunks_exact_mut(3).zip(src) {
                    d[0] = *s;
                    d[1] = *s;
                    d[2] = *s;
                }
            }
            Kind::Lut(8, lut) => {
                for (d, s) in dst.chunks_exact_mut(3).zip(src) {
                    d.copy_from_slice(&lut[*s as usize]);
                }
            }
            Kind::Lut(bits, lut) => {
                let bits = *bits as usize;
                let mask = (1u8 << bits) - 1;
                for (x, d) in dst.chunks_exact_mut(3).enumerate() {
                    let bit = x * bits;
                    let v = (src[bit >> 3] >> (8 - bits - (bit & 7))) & mask;
                    d.copy_from_slice(&lut[v as usize]);
                }
            }
            Kind::Gray16(key) => {
                for (d, s) in dst.chunks_exact_mut(3).zip(src.chunks_exact(2)) {
                    match key {
                        Some(k) if s == k => d.copy_from_slice(&page),
                        _ => {
                            d[0] = s[0];
                            d[1] = s[0];
                            d[2] = s[0];
                        }
                    }
                }
            }
            Kind::Ga8 => {
                for (d, s) in dst.chunks_exact_mut(3).zip(src.chunks_exact(2)) {
                    all &= s[1];
                    d[0] = over(s[0], s[1], page[0]);
                    d[1] = over(s[0], s[1], page[1]);
                    d[2] = over(s[0], s[1], page[2]);
                }
            }
            Kind::Ga16 => {
                for (d, s) in dst.chunks_exact_mut(3).zip(src.chunks_exact(4)) {
                    all &= s[2];
                    d[0] = over(s[0], s[2], page[0]);
                    d[1] = over(s[0], s[2], page[1]);
                    d[2] = over(s[0], s[2], page[2]);
                }
            }
            Kind::Rich(_) => {}
        }
        if all != 255 {
            self.whole.set(false);
        }
    }
}

/// The inflated stream as consecutive runs of bytes.
struct Stream<'a> {
    src: &'a mut dyn ChunkSource,
    parts: Parts,
    pi: usize,
    strad: Vec<u8>,
}

// SAFETY, for the three methods: `parts` are the two runs the source handed
// out last; each is valid for its length until the source is asked again,
// and a run only ever shrinks from the front here, so `p .. p + len` stays
// inside it.
impl Stream<'_> {
    /// The `n` bytes after the ones last taken, if they are at hand in one
    /// piece. Taking them (with `take`) then leaves earlier pointers good.
    #[inline(always)]
    fn peek(&mut self, n: usize) -> Option<*const u8> {
        if self.parts[self.pi].1 == 0 && self.pi == 0 {
            self.pi = 1;
        }
        let (p, len) = self.parts[self.pi];
        (len >= n).then_some(p)
    }

    /// The next `n` bytes, contiguous. The pointer is good until the next
    /// call, unless `peek` said these bytes were at hand.
    #[inline(always)]
    fn take(&mut self, n: usize) -> Result<*const u8, Error> {
        let (p, len) = self.parts[self.pi];
        if len >= n {
            self.parts[self.pi] = (unsafe { p.add(n) }, len - n);
            return Ok(p);
        }
        self.take_slow(n)
    }

    /// `n` comes from the file's header and may be far more than the file
    /// holds: the buffer for a row that lies across two runs grows as the
    /// row's bytes arrive, never ahead of them, and a row that cannot be
    /// held is an error.
    #[cold]
    fn take_slow(&mut self, n: usize) -> Result<*const u8, Error> {
        self.strad.clear();
        loop {
            let (p, len) = self.parts[self.pi];
            let have = self.strad.len();
            if have == 0 && len >= n {
                self.parts[self.pi] = (unsafe { p.add(n) }, len - n);
                return Ok(p);
            }
            let c = len.min(n - have);
            if c > 0 {
                self.strad.try_reserve(c).map_err(|_| Error::NoMemory)?;
                // SAFETY: the run holds `len >= c` readable bytes at `p`.
                self.strad.extend_from_slice(unsafe { std::slice::from_raw_parts(p, c) });
                self.parts[self.pi] = (unsafe { p.add(c) }, len - c);
            }
            if self.strad.len() == n {
                return Ok(self.strad.as_ptr());
            }
            if self.pi == 0 {
                self.pi = 1;
            } else {
                match self.src.next()? {
                    Some(parts) => {
                        self.parts = parts;
                        self.pi = 0;
                    }
                    None => return Err(Error::Truncated),
                }
            }
        }
    }
}

struct Bands<'a> {
    t: &'a Target<'a>,
    y0: usize,
}

impl Bands<'_> {
    /// Rows up to `y1` are final; tell the caller a whole band at a time
    /// (and at the end whatever is left).
    #[inline(always)]
    fn upto(&mut self, y1: usize, last: bool) -> Result<(), Error> {
        while y1 - self.y0 >= self.t.band || (last && y1 > self.y0) {
            let end = if y1 - self.y0 >= self.t.band { self.y0 + self.t.band } else { y1 };
            if self.t.watch.rows(end as i32) || self.t.watch.stopped() {
                return Err(Error::Cancelled);
            }
            self.y0 = end;
        }
        Ok(())
    }
}

/// The rows `decode_rows` works in. They are as long as the header says a
/// row is, which a file can put at gigabytes in 25 bytes: memory that is not
/// there is an error here, where an ordinary allocation would end the
/// process. They are made before a decode's tasks are started on the pool,
/// so that the answer does not depend on what those tasks have taken.
pub struct Scratch {
    /// Unfiltered rows, by turns the row above for the next. Plain pictures
    /// of RGB rows unfilter straight into the caller's picture and only use
    /// the second: the row of zeros above the first row.
    rows: [Vec<u8>; 2],
    /// One converted row, for the passes of an interlaced picture; `TURNED`
    /// of them for a picture that is turned.
    tmp: Vec<u8>,
}

/// Rows put in place together when a row of the file is a column of the
/// picture (or runs backwards): each column's pixels lie together then.
const TURNED: usize = 16;

impl Scratch {
    pub fn new(h: &Header, conv: &Conv, t: &Target) -> Result<Scratch, Error> {
        let row_of_zeros = |n: usize| zeroed(n).map_err(|_| Error::NoMemory);
        let rb = h.row_bytes(h.width as usize);
        let tmp = if h.interlace != 0 { 1 } else if t.step == conv.px as isize { 0 } else { TURNED };
        Ok(Scratch {
            rows: [row_of_zeros(if h.interlace == 0 && conv.direct(t) { 0 } else { rb })?, row_of_zeros(rb)?],
            tmp: row_of_zeros((h.width as usize * conv.px).checked_mul(tmp).ok_or(Error::NoMemory)?)?,
        })
    }
}

/// Put packed rows of `w` pixels in place: pixel `x` of row `j` at
/// `at + j * stride + x * step`.
///
/// # Safety
/// Those places must be writable for a pixel of `px` bytes each.
unsafe fn place(px: usize, rows: &[u8], w: usize, at: *mut u8, step: isize, stride: isize) {
    unsafe fn sized<const PX: usize>(rows: &[u8], w: usize, at: *mut u8, step: isize, stride: isize) {
        let n = rows.len() / (w * PX);
        for x in 0..w {
            for j in 0..n {
                // SAFETY: inside `rows`; the place is the caller's word.
                std::ptr::copy_nonoverlapping(rows.as_ptr().add((j * w + x) * PX), at.offset(j as isize * stride + x as isize * step), PX);
            }
        }
    }
    match px {
        3 => sized::<3>(rows, w, at, step, stride),
        4 => sized::<4>(rows, w, at, step, stride),
        6 => sized::<6>(rows, w, at, step, stride),
        _ => sized::<8>(rows, w, at, step, stride),
    }
}

/// Decode every row into `t.dst`. `rows_done` counts the leading rows that
/// are complete, whatever happens.
///
/// # Safety
/// `t.dst` must be writable for `h.height` rows of `h.width` pixels of
/// `conv`'s size, `t.stride` bytes apart and their pixels `t.step`, and the
/// CPU must support `unf`'s and `conv`'s level.
/// `scratch` must have been made for this header, `conv` and `t`.
pub unsafe fn decode_rows(h: &Header, conv: &Conv, unf: Unfilter, src: &mut dyn ChunkSource, t: &Target,
                          scratch: Scratch, rows_done: &mut u32) -> Result<(), Error> {
    let w = h.width as usize;
    let hgt = h.height as usize;
    let bpp = h.bpp();
    let rb = h.row_bytes(w);
    let px = conv.px;
    let Scratch { rows: mut scratch, mut tmp } = scratch;
    let mut stream = Stream { src, parts: [(std::ptr::null(), 0), (std::ptr::null(), 0)], pi: 1, strad: Vec::new() };
    let mut bands = Bands { t, y0: 0 };
    // Row `y` of the caller's picture (`y < hgt`, see this function's contract).
    let dst_row = |y: usize| -> *mut u8 { unsafe { t.dst.offset(y as isize * t.stride) } };
    // A stop asked for from another thread is seen within this many rows even
    // when no band is due (the bands of an interlaced picture come last): 64,
    // or a MiB of them.
    let look = ((1 << 20) / (rb + 1)).clamp(1, 64);
    if h.interlace == 0 {
        let direct = conv.direct(t);
        // Row `y`, unfiltered, becomes the picture's: at once, or with the
        // rows around it.
        let mut put = |row: &[u8], y: usize| {
            if t.step == px as isize {
                // SAFETY: `w` pixels of the picture's row `y`.
                conv.row(row, w, unsafe { std::slice::from_raw_parts_mut(dst_row(y), w * px) });
                return;
            }
            let i = y % TURNED;
            conv.row(row, w, &mut tmp[i * w * px..]);
            if i + 1 == TURNED || y + 1 == hgt {
                // SAFETY: rows `y - i` to `y` of the picture.
                unsafe { place(px, &tmp[..(i + 1) * w * px], w, dst_row(y - i), t.step, t.stride) };
            }
        };
        // Rows that need converting are unfiltered into two rows of scratch
        // by turns (each is the row above for the next); RGB rows go straight
        // into the picture, where `rb == w * px`. Above the first row there is
        // a row of zeros: the second row of scratch as it starts out, or, for
        // RGB rows, a row made for it (as long as a row of the picture).
        let mut prev_ptr: *const u8 = scratch[1].as_ptr();
        let pairs = unf.pairs(bpp, rb);
        let (mut y, mut looks) = (0, 0);
        while y < hgt {
            // (Rows done in twos step over a row that is a multiple of `look`.)
            if y >= looks {
                looks = y + look;
                if t.watch.stopped() {
                    return Err(Error::Cancelled);
                }
            }
            // SAFETY: `take` gives `rb + 1` readable bytes: the filter type and the row.
            let row = stream.take(rb + 1)?;
            let (ft, raw) = unsafe { (*row, std::slice::from_raw_parts(row.add(1), rb)) };
            let out_ptr = if direct { dst_row(y) } else { scratch[y & 1].as_mut_ptr() };
            if ft == 4 && pairs && y + 1 < hgt {
                // Two Paeth rows running, both at hand: do them together.
                // SAFETY: `peek` only answers with a pointer to `rb + 1` readable bytes.
                if let Some(row1) = stream.peek(rb + 1).filter(|r| unsafe { **r } == 4) {
                    stream.take(rb + 1)?;
                    let out1 = if direct { dst_row(y + 1) } else { scratch[(y + 1) & 1].as_mut_ptr() };
                    // SAFETY: all five rows are `rb` bytes: the row above (scratch,
                    // zeros at first, or the picture's row y - 1), two rows of the stream
                    // still at hand (`peek` said so), and two rows of scratch or
                    // of the picture. `out1` is the row above only in the scratch
                    // case, which paeth_rows2 allows.
                    unsafe { unf.paeth_rows2(bpp, prev_ptr, row.add(1), out_ptr, row1.add(1), out1, rb) };
                    if !direct {
                        // the second row took the place of the row above the first
                        put(&scratch[y & 1], y);
                        put(&scratch[(y + 1) & 1], y + 1);
                    }
                    prev_ptr = out1;
                    y += 2;
                    *rows_done = y as u32;
                    bands.upto(y, y == hgt)?;
                    continue;
                }
            }
            // SAFETY: `prev_ptr` is `rb` readable bytes (see above) and `out_ptr`
            // `rb` writable ones that are neither `prev` nor `raw`.
            let (prev, out) = unsafe { (std::slice::from_raw_parts(prev_ptr, rb), std::slice::from_raw_parts_mut(out_ptr, rb)) };
            if !unf.row(ft, bpp, prev, raw, out) {
                return Err(Error::Corrupt);
            }
            if !direct {
                put(out, y);
            }
            prev_ptr = out_ptr;
            y += 1;
            *rows_done = y as u32;
            bands.upto(y, y == hgt)?;
        }
        return Ok(());
    }
    // Adam7: seven passes, each a small image of its own, scattered into place.
    for p in 0..7 {
        let (pw, ph) = pass_size(p, w, hgt);
        if pw == 0 || ph == 0 {
            continue;
        }
        let prb = h.row_bytes(pw);
        // Above a pass's first row there are zeros.
        scratch[1][..prb].fill(0);
        for j in 0..ph {
            if j % look == 0 && t.watch.stopped() {
                return Err(Error::Cancelled);
            }
            // SAFETY: `take` gives `prb + 1` readable bytes.
            let row = stream.take(prb + 1)?;
            let (ft, raw) = unsafe { (*row, std::slice::from_raw_parts(row.add(1), prb)) };
            let cur_i = j & 1;
            {
                let (s0, s1) = scratch.split_at_mut(1);
                let (out, other) = if cur_i == 0 { (&mut s0[0], &s1[0]) } else { (&mut s1[0], &s0[0]) };
                if !unf.row(ft, bpp, &other[..prb], raw, &mut out[..prb]) {
                    return Err(Error::Corrupt);
                }
                conv.row(&out[..prb], pw, &mut tmp);
            }
            let y = A7_YS[p] + j * A7_DY[p];
            let drow = dst_row(y);
            let (xs, dx) = (A7_XS[p], A7_DX[p]);
            // SAFETY: pass pixel i lies at column `xs + i * dx`, which is below
            // `w` for every i below `pw` (that is how `pw` is worked out), in
            // row `y < hgt`.
            if dx == 1 && t.step == px as isize {
                unsafe { std::ptr::copy_nonoverlapping(tmp.as_ptr(), drow, pw * px) };
            } else {
                unsafe { place(px, &tmp[..pw * px], pw, drow.offset(xs as isize * t.step), dx as isize * t.step, 0) };
            }
            if p == 6 {
                // the last pass fills the odd rows, in order: rows up to here are final
                *rows_done = (y + 1) as u32;
                bands.upto(y + 1, false)?;
            }
        }
    }
    *rows_done = hgt as u32;
    bands.upto(hgt, true)?;
    Ok(())
}
