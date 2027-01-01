//! Black and white: WBMP (the Wireless Application Protocol's bitmap, "WAP
//! Wireless Application Environment Specification", type 0) and XBM (X11's,
//! C source that XReadBitmapFile reads).
//!
//! The picture's brightness (`pnm::luma`) is drawn in black and white by GIF's
//! rules (`quant`): Floyd and Steinberg's error diffusion with the same part of
//! the error passed on, by all cores in the same staircase, the same bytes for
//! every number of threads. A picture that is black and white keeps every pixel.

use std::sync::atomic::{AtomicI16, AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;

use super::pnm::{luma, start, Picture};
use super::quant::{each, lock, Ended, Progress, STRENGTH};
use super::{io_refusal, Out, Page};
use crate::error::Error;
use crate::export::{cancelled, Refusal};
use crate::room::{collected, filled};

/// Rows that one task draws, and columns it draws of them at a time.
const ROWS: usize = 16;
const TILE: usize = 64;
/// Tiles drawn between two looks at how far the task above is. (One takes a few
/// millionths of a second only.)
const LOOK: usize = 4;
/// Rows drawn, and then written, at a time: at most.
const BAND: usize = 1024;

pub fn wbmp(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let p = Picture::of(page, false)?;
    // Type 0, no more to say; then the sides, seven bits a byte, a one in
    // front of all but the last.
    let mut head = vec![0, 0];
    for side in [p.w as u32, p.h] {
        let bytes = (1..5).rev().skip_while(|i| side >> (7 * i) == 0);
        head.extend(bytes.map(|i| (side >> (7 * i)) as u8 | 0x80));
        head.push(side as u8 & 0x7f);
    }
    start(out, &head)?;
    draw(page, &p, &mut |rows| {
        // The first pixel in the highest bit; white is 1.
        rows.iter_mut().for_each(|b| *b = b.reverse_bits());
        out.write_all(rows).map_err(io_refusal)
    })
}

pub fn xbm(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let p = Picture::of(page, false)?;
    let (w, h) = (p.w, p.h);
    let head = format!("#define image_width {w}\n#define image_height {h}\nstatic unsigned char image_bits[] = {{\n");
    start(out, head.as_bytes())?;
    let row = w.div_ceil(8);
    // (The bits behind a row's last pixel are 0.)
    let last = 0xff >> (row * 8 - w);
    let (mut text, mut on_line, mut left) = (Vec::new(), 0, h);
    draw(page, &p, &mut |rows| {
        for row in rows.chunks_exact_mut(row) {
            text.clear();
            // The first pixel in the lowest bit; black is 1.
            row.iter_mut().for_each(|b| *b = !*b);
            *row.last_mut().expect("a row") &= last;
            for b in row {
                const HEX: &[u8; 16] = b"0123456789abcdef";
                text.extend_from_slice(&[b'0', b'x', HEX[*b as usize >> 4], HEX[*b as usize & 15], b',']);
                on_line = (on_line + 1) % 15;
                if on_line == 0 {
                    text.push(b'\n');
                }
            }
            left -= 1;
            if left == 0 {
                // (No comma behind the last one.)
                while matches!(text.last(), Some(b',' | b'\n')) {
                    text.pop();
                }
                text.extend_from_slice(b"\n};\n");
            }
            out.write_all(&text).map_err(io_refusal)?;
        }
        Ok(())
    })
}

/// Draw the picture, and `take` its rows, some at a time: a bit a pixel, 1 for
/// white, the first pixel in the lowest bit.
fn draw(page: &Page, p: &Picture, take: &mut dyn FnMut(&mut [u8]) -> Result<(), Refusal>) -> Result<(), Refusal> {
    let pixels = p.bytes()?;
    let (w, h, row) = (p.w, p.h as usize, p.w.div_ceil(8));
    let tiles = (w + ROWS - 1).div_ceil(TILE);
    // The errors of the last row drawn, at each column: they go on into the next band.
    let above: Vec<AtomicI16> = (0..=w).map(|_| AtomicI16::new(0)).collect();
    let drawn = Mutex::new(0);
    for from in (0..h).step_by(BAND) {
        let rows = BAND.min(h - from);
        // (As words, so that a tile's bits are put in at once. Every tile of a
        // row begins where the one before it ended.)
        let words = w.div_ceil(64) + 1;
        let bits = collected(rows * words, (0..rows * words).map(|_| AtomicU64::new(0))).map_err(Refusal::Words)?;
        let far: Vec<Progress> = (0..rows.div_ceil(ROWS)).map(|_| Progress::default()).collect();
        each(far.len(), page.threads, page.cancel, &|t| {
            let ended = Ended(&far[t]);
            let mut beside = [(0, 0); ROWS];
            for tile in 0..tiles {
                if tile % LOOK == 0 {
                    if cancelled(page.cancel) {
                        return Err(Error::cancelled());
                    }
                    // A row is a pixel behind the one above it, and so a task a tile behind.
                    if let Some(ahead) = t.checked_sub(1).map(|t| &far[t]) {
                        ahead.wait((tile + LOOK + 1).min(tiles), page.cancel)?;
                    }
                }
                for (r, beside) in beside.iter_mut().enumerate().take(rows - t * ROWS) {
                    let (a, b) = ((tile * TILE).saturating_sub(r), ((tile + 1) * TILE - r).min(w));
                    if a < b {
                        let y = t * ROWS + r;
                        let src = &p.row(pixels, (from + y) as u32)[a * 3..b * 3];
                        let white = diffuse(src, &above[a..=b], beside);
                        let at = y * words + a / 64;
                        bits[at].fetch_or(white << (a % 64), Relaxed);
                        // (The rest, where it goes over into the next word.)
                        bits[at + 1].fetch_or(white >> 1 >> (63 - a % 64), Relaxed);
                    }
                }
                far[t].set(tile + 1);
            }
            drop(ended);
            // (One at a time tells, so that the rows done only rise.)
            let mut drawn = lock(&drawn);
            *drawn += ROWS.min(rows - t * ROWS) as u32;
            (page.rows_done)(*drawn);
            Ok(())
        })?;
        let mut packed = filled(rows * row).map_err(Refusal::Words)?;
        for (row, bits) in packed.chunks_exact_mut(row).zip(bits.chunks_exact(words)) {
            for (to, from) in row.chunks_mut(8).zip(bits) {
                to.copy_from_slice(&from.load(Relaxed).to_le_bytes()[..to.len()]);
            }
        }
        take(&mut packed)?;
    }
    Ok(())
}

/// Draw at most 64 pixels of a row: a bit for each, 1 for white. `above`: the
/// errors of the row above it, from the first pixel to the one behind the last,
/// where this row's are put. `beside`: the errors to the left of the first
/// pixel, and above that. (In sixteenths of a step, as `quant::Palette::draw`
/// counts them: there a pixel has one for each colour.)
fn diffuse(src: &[u8], above: &[AtomicI16], beside: &mut (i32, i32)) -> u64 {
    let (mut left, mut before) = *beside;
    let mut over = above[0].load(Relaxed) as i32;
    let mut bits = 0;
    for (i, (s, above)) in src.as_chunks::<3>().0.iter().zip(above.windows(2)).enumerate() {
        let after = above[1].load(Relaxed) as i32;
        let grey = luma(s.map(u32::from)) as i32;
        let more = 7 * left + before + 5 * over + 3 * after;
        let want = (grey * 16 + ((more + 8) >> 4)).clamp(0, 255 * 16);
        let white = (want + 8) >> 4 >= 128;
        let error = ((want - if white { 255 * 16 } else { 0 }) * STRENGTH + 128) >> 8;
        bits |= (white as u64) << i;
        above[0].store(error as i16, Relaxed);
        (before, over, left) = (over, after, error);
    }
    *beside = (left, before);
    bits
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::super::quant::tests::photo;
    use super::super::Pixels;
    use super::*;
    use crate::export::geometry::View;

    fn made(write: super::super::Writer, page: &Page) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        write(page, &mut out).unwrap();
        out.into_inner()
    }

    fn view(data: &[u8], w: usize) -> Pixels<'_> {
        Pixels::Plain(View { data, stride: w * 3, w: w as u32, h: (data.len() / 3 / w) as u32 })
    }

    /// The drawing, pixel after pixel, with nothing done at the same time.
    fn plainly(grey: &[u8], w: usize) -> Vec<bool> {
        let mut errors = vec![0i32; grey.len() + w + 2];
        let mut out = vec![];
        for (i, g) in grey.iter().enumerate() {
            let (x, y) = (i % w, i / w);
            let of = |dx: i32, dy: usize| {
                let x = x as i32 + dx;
                if y < dy || x < 0 || x >= w as i32 { 0 } else { errors[(y - dy) * w + x as usize] }
            };
            let more = 7 * of(-1, 0) + of(-1, 1) + 5 * of(0, 1) + 3 * of(1, 1);
            let want = (*g as i32 * 16 + ((more + 8) >> 4)).clamp(0, 4080);
            let white = (want + 8) / 16 > 127;
            errors[i] = ((want - white as i32 * 4080) * 230 + 128) >> 8;
            out.push(white);
        }
        out
    }

    #[test]
    fn drawn_as_pixel_after_pixel() {
        for (w, h) in [(1, 1), (1, 40), (40, 1), (8, 3), (63, 17), (64, 33), (65, 40), (641, 300), (130, 2100)] {
            let data = photo(w, h);
            let grey: Vec<u8> = data.chunks_exact(3).map(|p| luma([p[0], p[1], p[2]].map(u32::from)) as u8).collect();
            let want = plainly(&grey, w);
            let row = w.div_ceil(8);
            for threads in [1, 2, 7] {
                let file = made(wbmp, &Page { threads, ..Page::new(view(&data, w)) });
                let rows = &file[file.len() - row * h..];
                for (i, white) in want.iter().enumerate() {
                    let (x, y) = (i % w, i / w);
                    assert_eq!(rows[y * row + x / 8] >> (7 - x % 8) & 1 == 1, *white, "{w} x {h}, pixel {i}, {threads} threads");
                }
                let text = String::from_utf8(made(xbm, &Page { threads, ..Page::new(view(&data, w)) })).unwrap();
                let bits: Vec<u8> = text.split("0x").skip(1).map(|t| u8::from_str_radix(&t[..2], 16).unwrap()).collect();
                assert_eq!(bits.len(), rows.len());
                // The other way round in both ways, and nothing behind a row's end.
                for (i, (x, w8)) in bits.iter().zip(rows).enumerate() {
                    let last = i % row + 1 == row && w % 8 != 0;
                    let mask = if last { 0xffu8 >> (8 - w % 8) } else { 0xff };
                    assert_eq!(*x, !w8.reverse_bits() & mask);
                }
            }
        }
    }

    /// A picture in black and white is drawn as it is.
    #[test]
    fn black_and_white_stay() {
        let (w, h) = (301, 200);
        let white = |i: usize| (i * i / 7 + i / 31) % 3 == 0;
        let data: Vec<u8> = (0..w * h).flat_map(|i| [if white(i) { 255 } else { 0 }; 3]).collect();
        let file = made(wbmp, &Page { threads: 4, ..Page::new(view(&data, w)) });
        let row = w.div_ceil(8);
        let rows = &file[file.len() - row * h..];
        for i in 0..w * h {
            assert_eq!(rows[i / w * row + i % w / 8] >> (7 - i % w % 8) & 1 == 1, white(i), "pixel {i}");
        }
    }

    #[test]
    fn heads() {
        let data = vec![255; 200 * 3];
        // (By hand: 200 is 0x81 0x48.)
        let file = made(wbmp, &Page::new(view(&data, 200)));
        assert_eq!(file[..5], [0, 0, 0x81, 0x48, 1]);
        assert!(file[5..] == [255; 25]);
        let text = String::from_utf8(made(xbm, &Page::new(view(&data[..9 * 3], 9)))).unwrap();
        assert_eq!(text, "#define image_width 9\n#define image_height 1\nstatic unsigned char image_bits[] = {\n0x00,0x00\n};\n");
        let text = String::from_utf8(made(xbm, &Page::new(view(&[0; 9 * 3], 9)))).unwrap();
        assert!(text.ends_with("{\n0xff,0x01\n};\n"), "{text}");
    }
}
