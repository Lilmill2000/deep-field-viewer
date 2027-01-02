//! What converting a picture takes of the PC's memory and cores, worked out before
//! it is begun (PHASE6_DESIGN 6.5): the many pictures of `batch` and the server's
//! workers wait at the `gate` for that much.

use dfv_engine::export::extra::jxr;
use dfv_engine::export::geometry::is_level;
use dfv_engine::export::{self, anim, formats};
use dfv_engine::png::png_decode_work;
use dfv_engine::rich::More;
use dfv_engine::{Decodes, Kind, Store};

use crate::ask::{Colour, Convert};
use crate::gate::Share;

const MB: u64 = 1 << 20;

/// Pixels that keep one thread busy. Measured with 40 pictures of 0.4 to 11
/// megapixels to PNG on 28 threads (2026-12-21): 2 and 8 million took about a
/// tenth longer, 1 million a fifth.
const PIXELS_A_THREAD: u64 = 4_000_000;

/// The parts of a PC that big pictures take at a time. One big picture can't
/// fill many cores (a JPEG is unpacked by about four, a PNG made by all): 12 of
/// 36 and 45 megapixels to PNG on 28 threads took 1.29 s one at a time, 0.87 s
/// two, 0.74 s three, 0.67 s four and 0.68 s six, which holds 1.4 times the memory.
const BIG_AT_ONCE: usize = 4;

/// The memory each of the threads has to find free that take the pictures, besides
/// what the gate gives out: their stacks and those of the pool, the C libraries' small
/// requests, which end the program when they are refused, and what is looked at
/// before a picture gets to the gate. (32 of them in 14 to 40 MB ended it: P6-W5.)
pub const A_THREAD: u64 = 64 << 20;

/// What converting a picture takes.
#[derive(Clone, Copy, Debug)]
pub struct Needs {
    pub share: Share,
    /// The threads it is converted on, and saved.
    pub threads: usize,
    pub saved_on: usize,
}

/// The threads that a picture of `px` pixels is worth, and those it counts for.
pub fn threads(px: u64, cores: usize) -> (usize, usize) {
    let worth = px.div_ceil(PIXELS_A_THREAD).clamp(1, cores as u64) as usize;
    (worth, worth.min(cores.div_ceil(BIG_AT_ONCE)))
}

/// What is known of a picture before its memory is taken.
pub struct Facts {
    pub width: u32,
    pub height: u32,
    /// What the reader takes besides the frame, once and for each of its tasks
    /// that a thread is at.
    pub decoder: u64,
    pub scratch: u64,
    pub tasks: u32,
    /// A PNG's takes more the more threads it is given.
    pub png: bool,
    /// Whether its colours may have to be brought to sRGB.
    pub colours: bool,
    /// Whether decoding it keeps several threads busy.
    pub spreads: bool,
    /// What there is of it beyond 8-bit RGB.
    pub more: Option<More>,
    /// It is an animation.
    pub moves: bool,
}

impl Facts {
    /// Of a picture that is open. It is decoded at the load.
    pub fn of(store: &Store) -> Facts {
        let h = store.header();
        let raw = h.width as u64 * h.height as u64 * 3;
        let decoder = match h.kind {
            Kind::Heif => raw * 2 + store.holds(),
            // (libjxl's: `dfv_engine`'s `jxl`.)
            Kind::JpegXl => raw * 5 + 110 * MB,
            _ => store.holds(),
        };
        // (One stored turned is decoded into a frame of its own first, which is
        // the scratch of most.)
        let scratch = store.scratch().min(1 << 40) as u64;
        let decoder = if h.turn > 1 && scratch < raw { decoder + raw } else { decoder };
        let (png, colours) = (matches!(h.kind, Kind::Png | Kind::Apng), h.icc.is_some());
        let (tasks, spreads) = (store.tasks(), store.spreads());
        Facts { width: h.width, height: h.height, decoder, scratch, tasks, png, colours, spreads, more: h.more, moves: h.moves }
    }

    /// Of one that has to be decoded to be opened. (Its colours aren't told, and
    /// what a pixel is only by the bytes that one takes besides its RGB.)
    pub fn before(d: &Decodes) -> Facts {
        let px = d.width as u64 * d.height as u64;
        let raw = px * 3;
        let more = |alpha, bits| Some(More { alpha, bits, brightened: false, measured: Some(false) });
        let more = match d.bytes.saturating_sub(raw) / px.max(1) {
            0..=3 => None,
            4 => more(true, 8),
            5..=6 => more(false, 16),
            7..=8 => more(true, 16),
            9..=12 => more(false, 32),
            _ => more(true, 32),
        };
        let decoder = d.bytes.saturating_sub(raw);
        let (scratch, tasks) = (d.scratch.min(1 << 40), d.tasks);
        Facts { width: d.width, height: d.height, decoder, scratch, tasks, png: false, colours: true, spreads: d.spreads, more, moves: false }
    }
}

/// The threads that there is memory for, of `left` bytes.
pub fn threads_in(left: Option<u64>) -> usize {
    left.map_or(usize::MAX, |left| (left / A_THREAD) as usize)
}

/// The cores there are for each of the `left` pictures that are still to be
/// converted, or begun: `How::cpus`. 0: this is the last, and has them all.
pub fn cpus(cores: usize, left: usize) -> usize {
    if left > 1 { (cores / left).max(1) } else { 0 }
}

/// The threads a picture is opened with at least, that has `cpus` cores (as `cpus` says). One, where
/// each core has a picture of its own: a second would only take turns with the first. (The pixels are
/// the same with any number since P6-N3a.) Else two, as a single `convert` has.
pub fn at_least(cpus: usize) -> usize {
    if cpus == 1 { 1 } else { 2 }
}

/// What converting the picture of `f` as `c` says takes, on `cores` cores
/// or, when only `left` pictures are left, more of them than it is worth.
/// `many`: it is one of several. Measured from 1 to 45 megapixels on 1 to 28
/// threads (2026-12-21); rather more than less.
pub fn needs(c: &Convert, f: &Facts, cores: usize, left: usize, many: bool) -> Needs {
    let raw = f.width as u64 * f.height as u64 * 3;
    let part = match c.box_ {
        Some([_, _, w, h]) => (w as u32, h as u32),
        None => (f.width, f.height),
    };
    let size = c.fit.map_or(c.size, |fit| Some(fit.size(part)).filter(|size| *size != part));
    let (w, high) = size.unwrap_or(part);
    let out = w as u64 * high as u64 * 3;
    let (worth, count) = threads(raw.max(out) / 3, cores);
    // (Its encoder's work is on the pool, which all share.)
    let count = if f.spreads { count } else { 1 };
    let threads = worth.max(cores / left.max(1));
    // (It is opened with `at_least` so many threads. A task of a TIFF holds a whole
    // strip or tile, however much larger than the task's own rows that is.)
    let opened = threads.max(at_least(cpus(cores, left)));
    let png = if f.png { (png_decode_work(opened) as u64).min(raw * 12 / 5) } else { 0 };
    let decoder = f.decoder + png + f.scratch * (opened as u64).min(f.tasks as u64);
    // Another picture made of it, and what the encoder takes.
    let made = if size.is_some() || c.box_.is_some() { out } else { 0 }
        + if f.colours && c.colour == Colour::Srgb { out } else { 0 };
    let fmt = formats::save(c.format).expect("looked up before any is opened");
    // (JPEG XR goes faster one picture to a thread, 16 of 18 megapixels in less than
    // half the time: PHASE6_DESIGN 5.3, note of the review of P6-F12.)
    let alone = if many && fmt.key == "jxr" { jxr::one_of_many(w.into(), high.into(), c.lossless, cpus(cores, left)) } else { None };
    let (saved_on, count) = if alone.is_some() { (1, 1) } else { (threads, count) };
    let working = alone.unwrap_or_else(|| fmt.working_memory_of(w.into(), high.into(), c.lossless, threads)) as u64;
    let encoder = match fmt.key {
        "jpeg" | "png" | "tiff" => (4 * MB + out / 8).min(24 * MB) + threads as u64 * (out / 4).min(6 * MB),
        _ => working,
    };
    // (WebP with loss is encoded while the picture is decoded: `follow` in the engine.)
    let both = if fmt.key == "webp" && !c.lossless && size.is_none() { decoder } else { 0 };
    let memory = raw + decoder.max(made + encoder + both) + 2 * MB;
    // The engine's own reckoning is higher; it wants to see that much and 10/6 of it.
    let sees = (raw * 4 / 3).max(raw + f.decoder + f.scratch).max(made + working + both);
    // With what the format keeps of it beyond 8-bit RGB. (If that can't be had
    // after all, it is saved without: there must be room for either.)
    let level = c.box_.is_none() || is_level(c.angle);
    let cropped = c.box_.map_or((f.width, f.height), |[_, _, w, h]| (w.ceil() as u32, h.ceil() as u32));
    let made = (size.is_some_and(|size| size != cropped) || !level).then_some((w, high));
    let rich = export::memory(f.more, (f.width, f.height), cropped, made, fmt, c.eight_bits);
    let rich = rich.map_or(0, |m| m.peak(fmt, c.lossless, threads));
    // (Of an animation each thread has a frame, as its writer reckons.)
    let frames = if f.moves && c.page.is_none() && anim::takes(fmt.key) {
        threads as u64 * (out / 3 * 16 + fmt.working_memory_of(w.into(), high.into(), c.lossless, 1) as u64)
    } else {
        0
    };
    let (memory, sees) = (memory.max(rich + 2 * MB).max(frames), sees.max(rich));
    Needs { share: Share { memory, sees: sees / 6 * 10 + MB, cores: count }, threads, saved_on }
}
