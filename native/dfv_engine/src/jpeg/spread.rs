//! Pieces of a baseline JPEG from all over it, without reading what lies between
//! (PHASE6_DESIGN 7.3, P6-R5x): what a big picture's Huffman tables are made from when
//! it is saved as a JPEG again while it is read (`export/through.rs`).
//!
//! Where a block begins isn't written down in a JPEG. But whoever begins to read codes at
//! any bit soon reads the right ones: wherever two readers once meet, at the same bit and
//! the same block of an MCU, they stay together. So one reader begins for every block that
//! the next can be, and when all have become one, that one is right. (With the same tables
//! for brightness and colour they never do. Such a file has no pieces.) Nor do they where the
//! picture is plain and the same few bits come over and over: there the right one is that
//! which reads block after block with nothing in it.
//!
//! A piece is all that begins in so many bytes, and the pieces lie evenly over the file's
//! bytes. So every MCU is as likely in one as any other, whatever it takes: what is counted in
//! them all is what the picture has, on a small scale. (Pieces of so many MCUs, weighed by
//! their bytes, counted what is plain beside something busy too often: the P6-R5x review.)
//!
//! How bright a piece is isn't known, nor its colour, as a JPEG holds only the steps from
//! block to block. That changes nothing of its detail but for what is held at black and
//! white, and for the rounding of its colours: see `piece`. Where the file has restart
//! markers all of it is known, if one isn't far before the piece.

use std::sync::atomic::AtomicI32;

use zune_core::bytestream::ZCursor;
use zune_jpeg::dfv::CoeffLayout;
use zune_jpeg::JpegDecoder;

use super::huffman::{parse_scan, Bits, Scan, Table};
use super::two_stage::{stage_two, Geometry, Scratch};
use crate::error::Error;
use crate::room::filled;
use crate::work::run_tasks;

/// The most MCUs side by side in a piece: more than are in it but where it is quite plain.
const WIDEST: usize = 1024;

/// Bytes before a piece from which on it is read, so that what is read is right by then; and
/// for one that proves to be read wrongly (one in 6,000 of a photo's), from further off.
const LEAD: usize = 512;
const FAR: usize = 4096;

/// Bytes before a piece in which a restart marker is looked for.
const BACK: usize = 64 << 10;

/// Pieces lie evenly, but not quite, or they would all be alike in a picture that comes again and
/// again: each has a stretch of the file, and is this much of it further on in it than the one before (the
/// golden ratio, whose multiples are spread well).
const FURTHER: f64 = 0.618_033_988_749_895;

/// Who has read the scan's last MCU is no more than so many bits before its end.
const AT_END: usize = 128;

/// Blocks that are read for the readers to meet, for each at the most. (Photos take some tens.)
const PATIENCE: usize = 2000;

/// How far from grey the colours of a piece are taken to be on the whole: 8 of 128, as a
/// DC of steps of one.
const TINT: i64 = 64;

/// So many blocks with nothing in them don't come of codes read wrongly.
const PLAIN: usize = 60;

/// Blocks that must be ones before it is believed that they are read rightly.
const CLEAN: usize = 40;

/// How bright a piece is taken to be: as dark as it can be, as bright, and between.
pub(crate) const WAYS: usize = 3;

/// What is taken from the colours beside, for the first two of these.
const TINTS: [[i64; 2]; WAYS - 1] = [[90, -37], [-41, 66]];

/// A piece of the picture: its size, and three bytes a pixel, in each of the `WAYS` or, where
/// it is known how bright it is, that one alone.
pub(crate) struct Piece {
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<Vec<u8>>,
    /// The MCUs of the file in its first row.
    pub mcus: usize,
    /// The bytes that were asked for by those it has: a little under 1, as its last MCU ends behind
    /// them; more, by as much as it would have been longer, but for `WIDEST`.
    pub share: f64,
}

/// A JPEG that pieces can be had of.
pub(crate) struct Spread<'a> {
    /// Up to the end of its scan.
    data: &'a [u8],
    scan: Scan,
    layout: CoeffLayout,
}

impl<'a> Spread<'a> {
    /// `data`, a picture of `width` x `height`. None: it isn't of a kind for this.
    pub(crate) fn new(data: &'a [u8], (width, height): (u32, u32)) -> Option<Spread<'a>> {
        let mut dec = JpegDecoder::new_with_options(ZCursor::new(data), super::whole::options());
        let (Ok(Some(layout)), Some(scan)) = (dec.dfv_coefficient_layout(), parse_scan(data)) else { return None };
        if (layout.width, layout.height) != (width as usize, height as usize) || !matches!(layout.components.len(), 1 | 3) {
            return None;
        }
        Some(Spread { data: &data[..scan_end(data, scan.start)], scan, layout })
    }

    /// The bytes and the MCUs of the scan.
    pub(crate) fn size(&self) -> (usize, usize) {
        (self.data.len() - self.scan.start, self.layout.mcu_x * self.layout.mcu_y)
    }

    /// Give `take` the pieces `which` of `count` that lie evenly over the scan, each of what begins in
    /// `bytes` bytes and `high` rows of pixels, on `threads` threads.
    pub(crate) fn pieces(
        &self,
        which: &[usize],
        (count, bytes, high): (usize, usize, usize),
        threads: usize,
        cancel: &AtomicI32,
        take: &(dyn Fn(usize, Piece) -> Result<(), Error> + Sync),
    ) -> Result<(), Error> {
        let each = self.size().0 as f64 / count as f64;
        run_tasks(which.len(), threads, cancel, |i| {
            let k = which[i] as f64;
            let at = self.scan.start + ((k + (0.5 + k * FURTHER).fract()) * each) as usize;
            match piece(self.data, &self.scan, &self.layout, at, (bytes, high))? {
                Some(piece) => take(which[i], piece),
                None => Ok(()),
            }
        })
    }
}

/// Where the scan's data from `from` on ends: at the first marker that isn't a restart
/// marker. (There may be much behind it: a film, or another picture.)
fn scan_end(data: &[u8], from: usize) -> usize {
    // (Most files end with it. Then their pages needn't be read for that. One with more pictures says
    // so in its header.)
    if data.len() > from + 2 && data.ends_with(&[0xFF, 0xD9]) && !data[..from].windows(4).any(|four| four == b"MPF\0") {
        return data.len() - 2;
    }
    let mut at = from;
    while at < data.len() {
        // (Most have none.)
        let some = &data[at..data.len().min(at + 64)];
        if some.iter().fold(false, |any, &b| any | (b == 0xFF)) {
            for (i, _) in some.iter().enumerate().filter(|(_, &b)| b == 0xFF) {
                if !matches!(data.get(at + i + 1), Some(0 | 0xD0..=0xD7 | 0xFF)) {
                    return at + i;
                }
            }
        }
        at += some.len();
    }
    data.len()
}

/// The blocks of an MCU, in the order they are written in.
type Order<'a> = Vec<(usize, &'a Table, &'a Table)>;

/// One who reads on from some bit of the scan.
#[derive(Clone)]
struct Reader<'a> {
    data: &'a [u8],
    bits: Bits<'a>,
    /// The next block of the MCU.
    phase: usize,
    /// The bits read, without the zeros after every FF, and what `bits` was at then.
    read: i64,
    from: (usize, u32),
    /// Blocks on end with nothing in them.
    plain: usize,
    /// Those on end that were ones.
    clean: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8], at: usize, phase: usize) -> Reader<'a> {
        let bits = Bits::new(data, at);
        Reader { data, from: bits.at(), bits, phase, read: 0, plain: 0, clean: 0 }
    }

    /// From bit `bit`, one of the first few, behind `at` on.
    fn from_bit(data: &'a [u8], at: usize, bit: u32, phase: usize) -> Reader<'a> {
        let mut reader = Reader::new(data, at, phase);
        reader.bits.fill();
        reader.bits.skip(bit);
        reader.read = i64::from(bit);
        reader.from = reader.bits.at();
        reader
    }

    /// Read a block. False: it isn't one.
    fn block(&mut self, order: &Order, pred: &mut i32, out: &mut [i16; 64]) -> bool {
        let (_, dc, ac) = order[self.phase];
        self.phase = (self.phase + 1) % order.len();
        self.bits.block(dc, ac, pred, out).is_some()
    }

    /// `block`, whatever it is; `read` is right afterwards. False at the end of the data.
    fn go_on(&mut self, order: &Order) -> bool {
        let mut out = [0; 64];
        let is_one = self.block(order, &mut 0, &mut out);
        self.plain = if is_one && out == [0; 64] { self.plain + 1 } else { 0 };
        self.clean = if is_one { self.clean + 1 } else { 0 };
        if !is_one {
            self.bits.fill();
            self.bits.skip(1);
        }
        let ((then, had), (now, has)) = (self.from, self.bits.at());
        // (Of FF and the 0 after it, always taken together, one counts.)
        let zeros = self.data[then..now].iter().filter(|&&b| b == 0xFF).count();
        self.read += 8 * (now - then - zeros) as i64 + had as i64 - has as i64;
        self.from = (now, has);
        !self.bits.overread()
    }

    /// The same bit and block: from here on they read the same.
    fn met(&self, other: &Reader) -> bool {
        (self.read, self.phase) == (other.read, other.phase)
    }
}

/// Who reads the scan rightly from somewhere behind `at` on, before the first block of an MCU.
fn begin<'a>(data: &'a [u8], order: &Order, at: usize) -> Option<Reader<'a>> {
    // (Of a grey picture any block is like the next, so there they begin at other bits.)
    let mut all: Vec<Reader> = (0..order.len().max(4)).map(|i| Reader::from_bit(data, at, i as u32, i % order.len())).collect();
    for _ in 0..PATIENCE * all.len() {
        if let [one] = &mut all[..] {
            // (They may have met on a wrong way, which soon ends where no block can be.)
            if one.phase == 0 && one.clean >= CLEAN {
                return all.pop();
            }
            if !one.go_on(order) {
                return None;
            }
            continue;
        }
        // The one that is behind, until it comes to where another is.
        let i = (0..all.len()).min_by_key(|&i| all[i].read)?;
        if !all[i].go_on(order) {
            return None;
        }
        if all[i].plain >= PLAIN {
            all = vec![all.swap_remove(i)];
        } else if (0..all.len()).any(|j| j != i && all[i].met(&all[j])) {
            all.swap_remove(i);
        }
    }
    None
}

/// The darkest and the brightest pixel of a piece whose brightness isn't known, at the most
/// (times the DC's step, as what follows): one that is as bright as its DCs say.
fn range(plane: &[i16], steps: &[i32; 64]) -> (f32, f32) {
    let (mut low, mut high) = (f32::MAX, f32::MIN);
    for block in plane.chunks_exact(64) {
        let mut it = block.iter().zip(steps).map(|(&v, &step)| v as f32 * step as f32);
        let dc = it.next().unwrap_or(0.0);
        // (How far nearly all of its pixels are from its mean.)
        let off = 2.0 * it.map(|ac| ac * ac).sum::<f32>().sqrt();
        (low, high) = (low.min(dc - off), high.max(dc + off));
    }
    (low, high)
}

/// How far pixels may be beyond black and white: they were within before they were a JPEG,
/// so it is no more than the steps account for.
fn beyond(steps: &[i32; 64]) -> f32 {
    1.5 * (steps[1..].iter().map(|&step| (step * step) as f32).sum::<f32>() / 12.0).sqrt()
}

/// What is taken from the DC of each block for colour `c`. (Of real colours the way to RGB and back leaves a little
/// noise, of grey none.)
fn tint(plane: &[i16], step: i64, c: usize) -> i64 {
    if plane.iter().all(|&v| v == 0) {
        return 0;
    }
    let blocks = plane.len() as i64 / 64;
    plane.chunks_exact(64).map(|b| b[0] as i64).sum::<i64>() * step / blocks + [-TINT, TINT][c % 2]
}

/// Who reads the MCUs of a scan one after another.
#[derive(Clone)]
struct Mcus<'a> {
    reader: Reader<'a>,
    preds: [i32; 4],
    /// How many are left before the next restart marker, and how many there are between two (0: no markers).
    todo: usize,
    restart: usize,
}

impl<'a> Mcus<'a> {
    fn new(reader: Reader<'a>, restart: usize) -> Mcus<'a> {
        Mcus { reader, preds: [0; 4], todo: restart, restart }
    }

    /// The bit of the scan (counted from the file's start) where the next one begins, about.
    fn bit(&self) -> usize {
        let (byte, bits) = self.reader.bits.at();
        (byte * 8).saturating_sub(bits as usize)
    }

    /// Read the next one: `to` gives the place of each of its blocks. False: it isn't one.
    fn next<'b>(&mut self, order: &Order, to: &mut dyn FnMut(usize) -> &'b mut [i16; 64]) -> bool {
        if self.restart > 0 && self.todo == 0 {
            let Some((after, _)) = self.reader.bits.restart_marker() else { return false };
            *self = Mcus::new(Reader::new(self.reader.data, after, 0), self.restart);
        }
        self.todo = self.todo.wrapping_sub(1);
        (0..order.len()).all(|i| self.reader.block(order, &mut self.preds[order[i].0], to(i))) && !self.reader.bits.overread()
    }

    /// `next`, for nothing.
    fn pass(&mut self, order: &Order) -> bool {
        let mut none = [[0; 64]; 12];
        let mut left = none.iter_mut();
        self.next(order, &mut |_| left.next().expect("an MCU has 10 at most"))
    }
}

/// The piece of the MCUs that begin in the `bytes` bytes from `at` on, and of those below them for
/// what is `high`; None if it can't be read.
fn piece(data: &[u8], scan: &Scan, layout: &CoeffLayout, at: usize, size: (usize, usize)) -> Result<Option<Piece>, Error> {
    match piece_from(data, scan, layout, at, size, LEAD)? {
        Tried::Wrong => piece_from(data, scan, layout, at, size, FAR).map(Tried::piece),
        tried => Ok(tried.piece()),
    }
}

/// What has come of reading a piece.
enum Tried {
    Read(Piece),
    /// The readers met, but on a wrong way, which ended where no block can be.
    Wrong,
    Not,
}

impl Tried {
    fn piece(self) -> Option<Piece> {
        match self {
            Tried::Read(piece) => Some(piece),
            _ => None,
        }
    }
}

/// `piece`, for which it is read from `lead` bytes before it on.
fn piece_from(data: &[u8], scan: &Scan, layout: &CoeffLayout, at: usize, (bytes, high): (usize, usize), lead: usize) -> Result<Tried, Error> {
    let mut order = Order::new();
    for &(c, dc, ac) in &scan.comps {
        let (Some(dc), Some(ac), Some(k)) = (&scan.dc[dc], &scan.ac[ac], layout.components.get(c)) else { return Ok(Tried::Not) };
        order.extend(std::iter::repeat_n((c, dc, ac), k.h * k.v));
    }
    let marker = |two: &[u8]| two[0] == 0xFF && matches!(two[1], 0xD0..=0xD7);
    let (from, near) = (at.saturating_sub(lead).max(scan.start), at.saturating_sub(BACK).max(scan.start));
    let before = match scan.restart {
        0 => None,
        // (The next one, where the last is far.)
        _ => data[near..at].windows(2).rposition(marker).map(|k| near + k + 2).or_else(|| data[at..].windows(2).position(marker).map(|k| at + k + 2)),
    };
    let start = if near == scan.start && before.is_none_or(|b| b > at) { Some(scan.start) } else { before };
    let known = start.is_some();
    let reader = match start {
        Some(start) => Reader::new(data, start, 0),
        None if scan.restart > 0 => return Ok(Tried::Not),
        // (Not between an FF and its 0.)
        None => match begin(data, &order, from + usize::from(data[from - 1] == 0xFF)) {
            Some(reader) => reader,
            None => return Ok(Tried::Not),
        },
    };
    let wrong = || Ok(if known { Tried::Not } else { Tried::Wrong });
    let mut mcus = Mcus::new(reader, scan.restart);
    while mcus.bit() < 8 * at {
        if !mcus.pass(&order) {
            return wrong();
        }
    }

    // How many begin in there. Those below them are read, too, for what is high enough.
    let (mcu_w, mcu_h) = (8 * layout.h_max, 8 * layout.v_max);
    let rows = (high / mcu_h).clamp(1, layout.mcu_y);
    let most = if rows > 1 { WIDEST.min(layout.mcu_x) } else { WIDEST };
    let (first, mut wide, mut look) = (mcus.bit(), 0, mcus.clone());
    while wide < most && look.bit() < first + 8 * bytes && look.pass(&order) {
        wide += 1;
    }
    // (Taken as it was, the little of it that there is counted for a whole one, up to 30 times too much.)
    if wide == 0 || (wide < most && look.bit() < (first + 8 * bytes).min((8 * data.len()).saturating_sub(AT_END))) {
        return wrong();
    }
    let share = (8 * bytes) as f64 / (look.bit() - first).max(1) as f64;
    let part = CoeffLayout { width: wide * mcu_w, height: rows * mcu_h, mcu_x: wide, mcu_y: rows, ..layout.clone() };
    let Some(g) = Geometry::new(&part, rows * mcu_h) else { return Ok(Tried::Not) };
    let mut planes: Vec<Vec<i16>> = Vec::with_capacity(part.components.len());
    for c in 0..part.components.len() {
        planes.push(filled(part.row_len(c) * rows)?);
    }
    for mcu in 0..(rows - 1) * layout.mcu_x + wide {
        let (row, x) = (mcu / layout.mcu_x.max(wide), mcu % layout.mcu_x.max(wide));
        if x >= wide {
            if !mcus.pass(&order) {
                return wrong();
            }
            continue;
        }
        let mut blocks = [[0; 64]; 12];
        let mut left = blocks.iter_mut();
        if !mcus.next(&order, &mut |_| left.next().expect("an MCU has 10 at most")) {
            return wrong();
        }
        let mut nth = [0; 4];
        for (&(c, ..), block) in order.iter().zip(&blocks) {
            let k = &part.components[c];
            let (r, along) = (nth[c] / k.h, nth[c] % k.h);
            nth[c] += 1;
            let first = ((row * k.v + r) * k.h * wide + x * k.h + along) * 64;
            planes[c][first..first + 64].copy_from_slice(block);
        }
    }
    let n: Vec<usize> = part.components.iter().map(|c| c.h * wide * 64).collect();
    let pixels = |planes: &[Vec<i16>]| -> Result<Vec<u8>, Error> {
        let mut rgb = filled(part.width * part.height * 3)?;
        stage_two(&g, 0, part.height, &mut rgb, &mut Scratch::default(), &|c, r| &planes[c][r * n[c]..(r + 1) * n[c]])?;
        Ok(rgb)
    };
    let mut rgb = Vec::with_capacity(WAYS);
    if known {
        rgb.push(pixels(&planes)?);
    } else {
        let step = |c: usize| i64::from(part.components[c].qt[0]).max(1);
        let less = |plane: &mut [i16], less: i64| plane.chunks_exact_mut(64).for_each(|b| b[0] = (b[0] as i64 - less).clamp(-32768, 32767) as i16);
        // Between first. That shows what its darkest and its brightest are, but where they
        // are black and white there. At those much detail is lost, so it matters.
        let steps = &part.components[0].qt;
        for (c, plane) in planes.iter_mut().enumerate().skip(1) {
            let tint = tint(plane, step(c), c) / step(c);
            less(plane, tint);
        }
        let (mut low, mut high) = range(&planes[0], steps);
        let mid = (low + high) / 2.0;
        less(&mut planes[0], mid as i64 / step(0));
        let between = pixels(&planes)?;
        let (darkest, brightest) = between.iter().fold((255, 0), |(a, b), &v| (v.min(a), v.max(b)));
        let of = |v: u8| mid + 8.0 * (f32::from(v) - 128.0);
        if darkest > 0 {
            low = of(darkest);
        }
        if brightest < 255 {
            high = of(brightest);
        }
        let mut is = mid as i64 / step(0);
        // (The colours differ too, as it is chance how they are rounded: see `TINTS`.)
        let grey = [1, 2].map(|c| planes.get(c).is_none_or(|plane| plane.iter().all(|&v| v == 0)));
        for (way, tints) in [low + 1024.0 + beyond(steps), high - 1016.0 - beyond(steps)].into_iter().zip(TINTS) {
            let way = way as i64 / step(0);
            less(&mut planes[0], way - is);
            is = way;
            for (c, plane) in planes.iter_mut().enumerate().skip(1).filter(|(c, _)| !grey[c - 1]) {
                less(plane, tints[c - 1] / step(c));
            }
            rgb.push(pixels(&planes)?);
        }
        rgb.push(between);
    }
    Ok(Tried::Read(Piece { width: part.width as u32, height: part.height as u32, rgb, mcus: wide, share }))
}

#[cfg(test)]
mod tests {
    use std::ffi::{c_int, c_void};

    use turbojpeg_sys as tj;

    use super::*;

    const W: usize = 2400;
    const H: usize = 2400;

    fn noise() -> Vec<u8> {
        extern "C" {
            fn tj3Compress8(handle: *mut c_void, from: *const u8, w: c_int, pitch: c_int, h: c_int, format: c_int, to: *mut *mut u8, size: *mut usize) -> c_int;
        }
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let px: Vec<u8> = std::iter::repeat_with(|| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) as u8
        })
        .take(W * H * 3)
        .collect();
        // SAFETY: a compressor of its own, the picture's rows, and the buffer TurboJPEG makes, copied and freed.
        unsafe {
            let handle = tj::tj3Init(tj::TJINIT_TJINIT_COMPRESS as c_int);
            for (name, value) in [(tj::TJPARAM_TJPARAM_QUALITY, 92), (tj::TJPARAM_TJPARAM_SUBSAMP, tj::TJSAMP_TJSAMP_420 as c_int)] {
                assert_eq!(tj::tj3Set(handle, name as c_int, value), 0);
            }
            let (mut out, mut size) = (std::ptr::null_mut(), 0usize);
            assert_eq!(tj3Compress8(handle, px.as_ptr(), W as c_int, 0, H as c_int, tj::TJPF_TJPF_RGB as c_int, &mut out, &mut size), 0);
            let file = std::slice::from_raw_parts(out, size).to_vec();
            tj::tj3Free(out.cast());
            tj::tj3Destroy(handle);
            file
        }
    }

    /// The readers may meet on a wrong way. It ends soon, and such a piece was taken for one with
    /// hardly an MCU in all its bytes, and counted for a dozen (P6-R5o).
    #[test]
    fn no_piece_is_read_wrongly() {
        let file = noise();
        let spread = Spread::new(&file, (W as u32, H as u32)).unwrap();
        let (bytes, mcus) = spread.size();
        let (size, end) = ((3072, 16), spread.data.len() - 8000);
        let (mut wrong, mut none, mut of) = (0, 0, 0);
        for at in (spread.scan.start + 5000..end).step_by(701) {
            of += 1;
            wrong += usize::from(matches!(piece_from(spread.data, &spread.scan, &spread.layout, at, size, LEAD).unwrap(), Tried::Wrong));
            let Some(piece) = piece(spread.data, &spread.scan, &spread.layout, at, size).unwrap() else {
                none += 1;
                continue;
            };
            // (No MCU of noise is as long as a fifth of the piece.)
            assert!((0.8..=1.0).contains(&piece.share), "{at}: {} MCUs count for {}", piece.mcus, piece.share);
            let there = piece.mcus as f64 * piece.share * bytes as f64 / 3072.0 / mcus as f64;
            assert!((0.6..1.6).contains(&there), "{at}: {there}");
        }
        println!("{wrong} of {of} were read wrongly at first, {none} not at all");
        assert!(wrong > 0, "this shows nothing");
        assert!(500 * none < of);
    }
}
