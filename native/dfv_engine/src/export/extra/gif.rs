//! GIF89a with the colours of `quant`: one frame, or an animation's
//! (`export::anim`), which are `head` once, `frame` for each, and `END`.
//!
//! The LZW is made in pieces on all cores. A piece ends with the code that
//! empties the table, which a full table needs every few thousand pixels
//! anyway, so any reader reads the pieces as one stream. How the picture is
//! cut depends on its size only: the bytes are the same for every number of
//! threads.

use std::io;
use std::sync::atomic::AtomicI32;
use std::sync::Mutex;

use super::quant::{each, lock, Counted, Image, Palette};
use super::{io_refusal, Out, Page};
use crate::error::Error;
use crate::export::formats::{check_size, save};
use crate::export::Refusal;
use crate::meta::wrap;

pub const READY: bool = true;

/// Pixels of a piece, about: a 128th of the picture, between these. `HELD`
/// pieces are made at a time and written: an eighth of a large picture's file.
const PIECE: (usize, usize) = (1 << 17, 1 << 20);
const HELD: usize = 16;

pub fn write(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let image = Image::of(page.pixels)?;
    // (The sides are held in 16 bits.)
    check_size(save("gif").expect("a save format"), image.w as u64, image.h as u64, None).map_err(Refusal::Words)?;
    let mut counted = Counted::default();
    // (The colours and drawing are the first half of the work, LZW and writing the second.)
    let first = |share: f64| (page.rows_done)((image.h as f64 / 2.0 * share) as u32);
    counted.add(&image, page.threads, page.cancel)?;
    first(0.08);
    let palette = counted.choose(256, page.threads, page.cancel)?;
    drop(counted); // (8 MB that the drawing can use)
    first(0.16);
    let pixels = palette.draw(&image, page.threads, page.cancel, &|rows| first(0.16 + 0.84 * rows as f64 / image.h as f64))?;
    let palette = palette.drawn(); // (and those 2 MB the LZW)
    head(Some(&palette), image.w, image.h, out).map_err(io_refusal)?;
    xmp(page.meta.xmp.as_deref(), out).map_err(io_refusal)?;
    let place = Place { at: [0; 2], see: palette.clear.is_some().then_some([0; 3]), own: false, whole: false };
    frame(&place, &palette, &pixels, image.w, page.threads, page.cancel, page.rows_done, out)?;
    out.write_all(END).map_err(io_refusal)
}

/// What stands behind the last frame.
pub(in crate::export) const END: &[u8] = &[0x3B];

/// The bits a colour's number takes: the palette is filled up to 2, 4 .. 256.
fn depth(palette: &Palette) -> u32 {
    let numbers = palette.colours.len() + palette.clear.is_some() as usize;
    numbers.next_power_of_two().trailing_zeros().max(1)
}

/// The file's start: the size, and the palette for every frame that has none of
/// its own.
pub(in crate::export) fn head(palette: Option<&Palette>, w: usize, h: usize, out: &mut dyn Out) -> io::Result<()> {
    let [w, h] = [w, h].map(|n| (n as u16).to_le_bytes());
    // A palette, 8 bits a colour, its size; no background colour, square pixels.
    let (what, clear) = palette.map_or((0x70, 0), |p| (0xF0 | (depth(p) - 1) as u8, p.clear.unwrap_or(0)));
    let mut b = b"GIF89a".to_vec();
    b.extend([w[0], w[1], h[0], h[1], what, clear, 0]);
    if let Some(p) = palette {
        table(p, &mut b);
    }
    out.write_all(&b)
}

/// Put the colours behind `b`, as many as the bits of their numbers tell.
fn table(palette: &Palette, b: &mut Vec<u8>) {
    let end = b.len() + (3 << depth(palette));
    b.extend(palette.colours.iter().flatten());
    b.resize(end, 0);
}

pub(in crate::export) fn xmp(xmp: Option<&[u8]>, out: &mut dyn Out) -> io::Result<()> {
    let (before, behind) = &wrap::GIF_XMP;
    xmp.map_or(Ok(()), |xmp| [&before[..], xmp, behind].iter().try_for_each(|part| out.write_all(part)))
}

/// Where a frame goes, and how.
pub(in crate::export) struct Place {
    /// Its first pixel on the page.
    pub at: [u16; 2],
    /// Its graphic control extension: what becomes of it afterwards (4: it stays, 8:
    /// its place is emptied), and how long it is shown, in 1/100 s, the lower byte
    /// first. None: it has none.
    pub see: Option<[u8; 3]>,
    /// The palette is this frame's own.
    pub own: bool,
    /// The LZW is made in one piece.
    pub whole: bool,
}

/// One picture, `w` pixels wide.
#[allow(clippy::too_many_arguments)]
pub(in crate::export) fn frame(
    place: &Place,
    palette: &Palette,
    pixels: &[u8],
    w: usize,
    threads: usize,
    cancel: &AtomicI32,
    rows_done: &(dyn Fn(u32) + Sync),
    out: &mut dyn Out,
) -> Result<(), Refusal> {
    let bits = depth(palette).max(2);
    let h = pixels.len() / w;
    let mut b = Vec::new();
    if let Some([after, low, high]) = place.see {
        // (The lowest bit: this number is see-through.)
        b.extend([0x21, 0xF9, 4, after | palette.clear.is_some() as u8, low, high, palette.clear.unwrap_or(0), 0]);
    }
    b.push(0x2C);
    b.extend([place.at[0], place.at[1], w as u16, h as u16].iter().flat_map(|n| n.to_le_bytes()));
    if place.own {
        b.push(0x80 | (depth(palette) - 1) as u8);
        table(palette, &mut b);
    } else {
        b.push(0);
    }
    b.push(bits as u8);
    out.write_all(&b).map_err(io_refusal)?;

    // The bytes of a piece: whole rows.
    let piece = if place.whole { pixels.len() } else { (pixels.len() / 128).clamp(PIECE.0, PIECE.1).div_ceil(w) * w };
    let n = pixels.len().div_ceil(piece);
    let mut blocks = Blocks { out, bytes: Vec::new(), held: 0, bits: 0 };
    let made: Vec<Mutex<Codes>> = (0..HELD.min(n)).map(|_| Mutex::default()).collect();
    let ready = Mutex::new(0);
    for from in (0..n).step_by(HELD) {
        let some = HELD.min(n - from);
        each(some, threads, cancel, &|i| {
            let k = from + i;
            let part = &pixels[k * piece..pixels.len().min((k + 1) * piece)];
            *lock(&made[i]) = codes(part, bits, k == 0, k + 1 == n)?;
            // (One at a time, so that the rows done only rise.)
            let mut ready = lock(&ready);
            *ready += 1;
            rows_done(((h + h * *ready / n) / 2) as u32);
            Ok(())
        })?;
        for codes in &made[..some] {
            blocks.put(&std::mem::take(&mut *lock(codes))).map_err(io_refusal)?;
        }
    }
    blocks.end().map_err(io_refusal)
}

/// Codes one after the other, the first in the lowest bits.
#[derive(Default)]
struct Codes {
    words: Vec<u64>,
    /// The next word, and the bits used of it.
    held: u64,
    bits: u32,
}

impl Codes {
    #[inline]
    fn put(&mut self, code: u32, width: u32) {
        self.held |= (code as u64) << self.bits;
        self.bits += width;
        if self.bits >= 64 {
            self.words.push(self.held);
            self.bits -= 64;
            self.held = code as u64 >> (width - self.bits);
        }
    }
}

/// The LZW codes of one piece. `bits` a pixel; `first` in the picture: begin
/// with an empty table; `last`: end the picture, not only the table.
fn codes(pixels: &[u8], bits: u32, first: bool, last: bool) -> Result<Codes, Error> {
    /// The numbers of the table's entries have at most 12 bits.
    const FULL: u32 = 1 << 12;
    const SLOTS: usize = 1 << 13;
    const FREE: u32 = u32::MAX;
    let (empty, end) = (1 << bits, (1 << bits) + 1);
    // (Room for the most there can be, 12 bits a pixel: it then never grows.)
    let mut words = Vec::new();
    crate::room::more(&mut words, pixels.len() * 12 / 64 + 4)?;
    let mut out = Codes { words, held: 0, bits: 0 };
    if first {
        out.put(empty, bits + 1);
    }
    // Each entry: the entry it continues (12 bits), the colour that follows (8), its number (12).
    let mut slots = vec![FREE; SLOTS];
    let (mut width, mut next) = (bits + 1, end + 1);
    let mut so_far = pixels[0] as u32;
    'pixels: for &p in &pixels[1..] {
        let key = so_far << 8 | p as u32;
        let mut at = (key.wrapping_mul(0x9E37_79B1) >> 19) as usize;
        loop {
            let slot = slots[at];
            if slot == FREE {
                break;
            }
            if slot >> 12 == key {
                so_far = slot & 0xFFF;
                continue 'pixels;
            }
            at = (at + 1) & (SLOTS - 1);
        }
        out.put(so_far, width);
        if next < FULL {
            // (The reader is one entry behind: it makes this one from the next code.)
            if next == 1 << width {
                width += 1;
            }
            slots[at] = key << 12 | next;
            next += 1;
        } else {
            out.put(empty, width);
            slots.fill(FREE);
            (width, next) = (bits + 1, end + 1);
        }
        so_far = p as u32;
    }
    out.put(so_far, width);
    if next == 1 << width && next < FULL {
        width += 1;
    }
    out.put(if last { end } else { empty }, width);
    out.words.shrink_to_fit();
    Ok(out)
}

/// The codes in the blocks of up to 255 bytes that GIF keeps them in.
struct Blocks<'a> {
    out: &'a mut dyn Out,
    /// Bytes not written yet: fewer than a block between two pieces.
    bytes: Vec<u8>,
    /// The bits of the next byte, fewer than 8.
    held: u64,
    bits: u32,
}

impl Blocks<'_> {
    fn put(&mut self, codes: &Codes) -> io::Result<()> {
        let shift = self.bits;
        self.bytes.try_reserve(codes.words.len() * 8 + 16)?;
        let mut held = self.held;
        for &word in &codes.words {
            self.bytes.extend((held | word << shift).to_le_bytes());
            held = if shift == 0 { 0 } else { word >> (64 - shift) };
        }
        let rest = held as u128 | (codes.held as u128) << shift;
        let whole = (shift + codes.bits) as usize / 8;
        self.bytes.extend(&rest.to_le_bytes()[..whole]);
        self.held = (rest >> (whole * 8)) as u64;
        self.bits = (shift + codes.bits) % 8;
        self.write(self.bytes.len() / 255 * 255)
    }

    /// Write the first `n` bytes.
    fn write(&mut self, n: usize) -> io::Result<()> {
        let mut blocks = Vec::new();
        blocks.try_reserve_exact(n + n / 255 + 1)?;
        for block in self.bytes[..n].chunks(255) {
            blocks.push(block.len() as u8);
            blocks.extend(block);
        }
        self.bytes.drain(..n);
        self.out.write_all(&blocks)
    }

    fn end(mut self) -> io::Result<()> {
        if self.bits > 0 {
            self.bytes.push(self.held as u8);
        }
        self.write(self.bytes.len())?;
        self.out.write_all(&[0])
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};
    use std::time::{Duration, Instant};

    use super::super::quant::tests::{holes, photo, plain};
    use super::super::{save, Pixels};
    use super::*;
    use crate::budget::Budget;
    use crate::export::geometry::View;
    use crate::store::Store;

    fn made(page: &Page) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        write(page, &mut out).unwrap();
        out.into_inner()
    }

    /// A reader that forgives nothing: the numbers, the palette and "nothing
    /// drawn" of a file laid out exactly as `write` means to.
    fn read(file: &[u8]) -> (Vec<u8>, Vec<u8>, Option<u8>) {
        let le = |at: usize| u16::from_le_bytes([file[at], file[at + 1]]) as usize;
        assert!(file.starts_with(b"GIF89a") && file[10] & 0xF8 == 0xF0 && file[12] == 0);
        let mut at = 13 + (6 << (file[10] & 7));
        let palette = file[13..at].to_vec();
        let mut clear = None;
        if file[at] == 0x21 {
            assert_eq!((&file[at..at + 6], file[at + 7]), (&[0x21, 0xF9, 4, 1, 0, 0][..], 0));
            clear = Some(file[at + 6]);
            at += 8;
        }
        assert_eq!(file[at..at + 5], [0x2C, 0, 0, 0, 0]);
        assert_eq!((le(at + 5), le(at + 7), file[at + 9]), (le(6), le(8), 0));
        let bits = file[at + 10] as u32;
        at += 11;
        let mut data: Vec<u8> = Vec::new();
        while file[at] != 0 {
            assert!(file[at] == 255 || file[at + 1 + file[at] as usize] == 0, "a short block in the middle");
            data.extend(&file[at + 1..=at + file[at] as usize]);
            at += 1 + file[at] as usize;
        }
        assert_eq!(file[at..], [0, 0x3B]);

        // Each entry: where the string it continues ends, and its length, in what is read already.
        let (empty, end) = (1usize << bits, (1usize << bits) + 1);
        let (mut out, mut table): (Vec<u8>, Vec<(usize, usize)>) = (Vec::new(), Vec::new());
        let (mut width, mut held, mut have, mut data) = (bits + 1, 0u64, 0, data.into_iter());
        let mut before: Option<(usize, usize)> = None;
        let mut first = true;
        loop {
            while have < width {
                held |= (data.next().unwrap() as u64) << have;
                have += 8;
            }
            let code = held as usize & ((1 << width) - 1);
            held >>= width;
            have -= width;
            assert!(!first || code == empty);
            first = false;
            if code == empty {
                (width, before) = (bits + 1, None);
                table.clear();
                continue;
            }
            if code == end {
                break;
            }
            let start = out.len();
            if let Some((from, len)) = before {
                if end + 1 + table.len() < 4096 {
                    table.push((from, len + 1));
                }
                if end + 1 + table.len() == 1 << width && width < 12 {
                    width += 1;
                }
            }
            if code < empty {
                out.push(code as u8);
            } else {
                // (The entry just made may end with the pixel this very code begins with.)
                let (from, len) = table[code - end - 1];
                for i in from..from + len {
                    out.push(out[i]);
                }
            }
            before = Some((start, out.len() - start));
        }
        assert!(held == 0 && data.next().is_none());
        assert_eq!(out.len(), le(6) * le(8));
        (out, palette, clear)
    }

    fn temp(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("dfv-w2-{}-{name}", std::process::id()))
    }

    /// The picture as this program shows the file.
    fn shown(file: &[u8], name: &str) -> Vec<u8> {
        let path = temp(name);
        std::fs::write(&path, file).unwrap();
        let store = Store::open(&path, Budget::now()).unwrap();
        let rows = store.load_frame().unwrap().0.rows().to_vec();
        drop(store);
        std::fs::remove_file(&path).unwrap();
        rows
    }

    /// The picture as Windows' own codec reads the file.
    #[cfg(windows)]
    fn windows(file: &[u8]) -> Vec<u8> {
        let (d, _) = crate::small::wic::read_wic_words(file, ".gif", Budget::now()).ok().unwrap();
        let crate::small::Samples::U8(v) = d.samples else { panic!("8 bits") };
        v.chunks_exact(d.channels).flat_map(|p| [p[0], p[1], p[2]]).collect()
    }

    #[test]
    fn every_reader_gives_the_drawn_picture_back() {
        for (w, h) in [(1, 1), (1, 700), (700, 1), (65_535, 1), (1, 65_535), (65_535, 9), (1000, 700)] {
            let data = photo(w, h);
            let image = Image::of(plain(&data, w)).unwrap();
            let drawn = super::super::quant::to_palette(&image, 256, 4, &AtomicI32::new(0)).unwrap();
            let rgb: Vec<u8> = drawn.pixels.iter().flat_map(|&i| drawn.palette[i as usize]).collect();
            let one = made(&Page::new(plain(&data, w)));
            for threads in [2, 7, 32] {
                assert!(one == made(&Page { threads, ..Page::new(plain(&data, w)) }), "{w} x {h}, {threads} threads");
            }
            let (pixels, _, clear) = read(&one);
            assert!(pixels == drawn.pixels && clear.is_none(), "{w} x {h}");
            assert!(shown(&one, &format!("{w}.gif")) == rgb, "{w} x {h}");
            #[cfg(windows)]
            assert!(windows(&one) == rgb, "{w} x {h}, Windows");
        }
    }

    /// Pictures that fill the table, just don't, or leave it nearly empty, at
    /// every depth; long enough for several pieces.
    #[test]
    fn lzw_of_every_depth_and_length() {
        let mut bits = 9u32;
        for colours in [1usize, 2, 3, 4, 5, 16, 17, 128, 129, 256] {
            for (n, kind) in [(1, 0), (2, 0), (3837, 0), (3838, 0), (3839, 0), (3840, 0), (4000, 0), (700_000, 0), (700_000, 1), (900_000, 2)] {
                let data: Vec<u8> = (0..n)
                    .flat_map(|i| {
                        bits ^= bits << 13;
                        bits ^= bits >> 17;
                        bits ^= bits << 5;
                        let v = match kind {
                            0 => bits as usize >> 8,
                            1 => i / 1000,
                            _ => 0,
                        } % colours;
                        [v as u8, 255 - v as u8, 9]
                    })
                    .collect();
                let file = made(&Page { threads: 5, ..Page::new(plain(&data, if n > 9999 { 1000 } else { n })) });
                let (pixels, palette, _) = read(&file);
                let same = pixels.iter().zip(data.chunks_exact(3)).all(|(&i, p)| palette[i as usize * 3..][..3] == *p);
                assert!(same && pixels.len() == n, "{colours} colours, {n} pixels, kind {kind}");
            }
        }
    }

    #[test]
    fn what_is_not_drawn_is_see_through() {
        let p = holes(640, 480, false);
        let crate::rich::Samples::U8(samples) = &p.samples else { unreachable!() };
        let file = made(&Page { threads: 3, ..Page::new(Pixels::Rich(&p)) });
        let (pixels, palette, clear) = read(&file);
        let clear = clear.unwrap();
        assert!(palette.len() == 768);
        assert!(pixels.iter().zip(samples.chunks_exact(4)).all(|(&i, p)| (i == clear) == (p[3] < 128)));
        // This program shows the page's colour there, and the palette's elsewhere.
        let seen = shown(&file, "holes.gif");
        let paper = pixels.iter().position(|&i| i == clear).unwrap() * 3;
        for (&i, p) in pixels.iter().zip(seen.chunks_exact(3)) {
            assert_eq!(p, if i == clear { &seen[paper..paper + 3] } else { &palette[i as usize * 3..][..3] });
        }
        if let Ok(dir) = std::env::var("DFV_OUT") {
            std::fs::write(std::path::Path::new(&dir).join("holes.gif"), &file).unwrap(); // for other readers
        }
    }

    #[test]
    fn a_side_too_long_is_refused_before_any_work() {
        let data = vec![0; 65_536 * 3];
        for (w, h) in [(65_536, 1), (1, 65_536)] {
            let view = View { data: &data, stride: w as usize * 3, w, h };
            let mut out = Cursor::new(Vec::new());
            let refused = write(&Page::new(Pixels::Plain(view)), &mut out);
            let Err(Refusal::Words(e)) = refused else { panic!("{refused:?}") };
            assert!(e.reason.starts_with("GIF can't hold more than 65,535 px on a side (this is"), "{}", e.reason);
            assert!(out.into_inner().is_empty());
        }
    }

    #[test]
    fn cancel_is_quick_and_leaves_no_file() {
        let data = photo(5000, 3000);
        let part = temp("cancel.part");
        let page = Page { threads: 4, ..Page::new(plain(&data, 5000)) };
        let whole = || {
            // Told how many rows are done: always more, all of them at the end.
            let rows = AtomicU32::new(0);
            let more = |n: u32| assert!(rows.fetch_max(n, Ordering::Relaxed) <= n && n <= 3000);
            let started = Instant::now();
            save(&part, "gif", &Page { rows_done: &more, ..page }).unwrap();
            let whole = started.elapsed();
            assert_eq!(rows.load(Ordering::Relaxed), 3000);
            whole
        };
        let stopped = |after: Duration| {
            let cancel = AtomicI32::new(0);
            let took = std::thread::scope(|s| {
                let job = s.spawn(|| (save(&part, "gif", &Page { cancel: &cancel, ..page }), Instant::now()));
                std::thread::sleep(after);
                let asked = Instant::now();
                cancel.store(1, Ordering::Relaxed);
                let (done, at) = job.join().unwrap();
                if done.is_ok() {
                    return None; // (Finished before it was asked.)
                }
                assert!(matches!(done, Err(Refusal::Cancelled)));
                assert!(!part.exists());
                Some(at.saturating_duration_since(asked))
            });
            println!("cancelled after {after:?}: {took:?}");
            took
        };
        // (The later ones may be over first.)
        let mark = Duration::from_millis(50);
        crate::tries::tried("cancelled ten times on the way", 4, || {
            let whole = whole();
            let mut all: Vec<Duration> = (0..10).filter_map(|tenth| stopped(whole * tenth / 11)).collect();
            all.sort();
            match all.len() {
                0..=5 => Err(crate::tries::raced(format!("only {} came before the end", all.len()))),
                n if all[n / 2] < mark => Ok(()),
                _ => Err(format!("half of them within {mark:?}: {all:?}").into()),
            }
        });
        let _ = std::fs::remove_file(&part);
    }

    /// By hand: `DFV_PICTURES` (files, ";" between them) written as GIF and ICO
    /// into the folder `DFV_OUT` with `DFV_THREADS`, `DFV_TIMES` times each; the
    /// shortest time and, for the first picture, the memory on top of it.
    #[test]
    #[ignore = "by hand: measures"]
    fn by_hand() {
        let env = |name: &str| std::env::var(name).unwrap_or_default();
        let threads = env("DFV_THREADS").parse().unwrap_or(16);
        for file in env("DFV_PICTURES").split(';') {
            let path = std::path::Path::new(file);
            let store = Store::open(path, Budget::now()).unwrap();
            let mut frame = store.load_frame().unwrap().0;
            let (w, h) = (frame.width() as usize, frame.height() as usize);
            let data = frame.rows();
            for key in ["gif", "ico"] {
                let out = std::path::Path::new(&env("DFV_OUT")).join(path.file_stem().unwrap()).with_extension(key);
                let mut times: Vec<f64> = (0..env("DFV_TIMES").parse().unwrap_or(1))
                    .map(|_| {
                        let start = Instant::now();
                        save(&out, key, &Page { threads, ..Page::new(plain(data, w)) }).unwrap();
                        start.elapsed().as_secs_f64() * 1e3
                    })
                    .collect();
                times.sort_by(f64::total_cmp);
                let bytes = std::fs::metadata(&out).unwrap().len();
                println!("{key} {} {w} x {h}, {threads} threads: {:.1} ms at best, {:.1} median, {bytes} bytes", path.display(), times[0], times[times.len() / 2]);
            }
        }
    }
}
