//! SGI ("The SGI Image File Format", version 1.00): 8 bits a sample, each
//! channel of a row packed in runs, the bottom row first. A picture that packing
//! makes hardly smaller, as most photos, is written as it is, one channel after
//! the other: three times as quick on a small PC.

use std::io::SeekFrom;

use super::pnm::{channel, start, too_big, write_rows, Picture};
use super::runs::Runs;
use super::{io_refusal, Out, Page};
use crate::export::formats::{check_size, save};
use crate::export::Refusal;
use crate::room::more;

const RUNS: Runs = Runs { least: 3, most: 127, most_other: 127, run: |n| n as u8, other: |n| 128 | n as u8 };
const HEADER: usize = 512;
/// The rows that are looked at to see whether packing pays.
const LOOKED_AT: usize = 32;

pub fn write(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let p = Picture::of(page, true)?;
    let pixels = p.bytes()?;
    // (The sides are held in 16 bits.)
    check_size(save("sgi").expect("a save format"), p.w as u64, p.h as u64, None).map_err(Refusal::Words)?;
    let (channels, lines) = (p.channels, p.h * p.channels as u32);
    let mut head = vec![0; HEADER];
    // Its mark, in runs, a byte a sample, three dimensions: columns, rows, channels.
    head[..4].copy_from_slice(&[1, 0xda, 1, 1]);
    for (at, v) in [(4, 3), (6, p.w), (8, p.h as usize), (10, channels)] {
        head[at..at + 2].copy_from_slice(&(v as u16).to_be_bytes());
    }
    // The largest value there may be.
    head[19] = 255;
    let make = |i: u32, line: &mut [u8]| {
        let row = p.row(pixels, p.h - 1 - i / channels as u32);
        channel(row, channels, line, |s| [s[i as usize % channels]]);
    };
    // (More than 4 GB can only go in packed.)
    let whole = p.w as u64 * lines as u64;
    if whole + (HEADER as u64) < 1 << 32 && !pays(p.w, lines, &make)? {
        head[2] = 0;
        start(out, &head)?;
        let told = |done| (page.rows_done)(done / channels as u32);
        return write_rows(&Page { rows_done: &told, ..*page }, out, lines, p.w, false, &|i, line| {
            // (All rows of a channel, then those of the next.)
            make(i % p.h * channels as u32 + i / p.h, line)
        });
    }
    // Then where each row of each channel begins, and how long each is.
    let tables = lines as usize * 8;
    more(&mut head, tables).map_err(Refusal::Words)?;
    head.resize(HEADER + tables, 0);
    start(out, &head)?;
    let told = |done| (page.rows_done)(done / channels as u32);
    let lengths = RUNS.lines(page, out, lines, p.w, &make, &[0], &told)?;

    let (begins, long) = head[HEADER..].split_at_mut(tables / 2);
    let mut at = (HEADER + tables) as u64;
    for (i, len) in lengths.into_iter().enumerate() {
        // (All rows of the first channel stand first in the tables.)
        let place = (i % channels * p.h as usize + i / channels) * 4;
        let Ok(begin) = u32::try_from(at) else { return Err(too_big(&p, "SGI can't hold more than 4 GB")) };
        begins[place..place + 4].copy_from_slice(&begin.to_be_bytes());
        long[place..place + 4].copy_from_slice(&len.to_be_bytes());
        at += len as u64;
    }
    out.seek(SeekFrom::Start(HEADER as u64)).map_err(io_refusal)?;
    out.write_all(&head[HEADER..]).map_err(io_refusal)
}

/// Whether packing takes an eighth off, by some rows from all over the picture.
/// (Not on how many threads there are: the file is the same for any number.)
fn pays(w: usize, lines: u32, make: &dyn Fn(u32, &mut [u8])) -> Result<bool, Refusal> {
    let (mut line, mut packed, mut raw) = (vec![0; w], Vec::new(), 0);
    // (An odd step goes through all channels, of three and of four.)
    let step = (lines as usize / LOOKED_AT).max(1) | 1;
    let step = if step % 3 == 0 { step + 2 } else { step };
    more(&mut packed, lines.div_ceil(step as u32) as usize * (RUNS.at_most(w) + 9)).map_err(Refusal::Words)?;
    for i in (0..lines).step_by(step) {
        make(i, &mut line);
        RUNS.pack(&line, &mut packed);
        // (Its end, and its place in both tables.)
        packed.extend_from_slice(&[0; 9]);
        raw += w;
    }
    Ok(packed.len() * 8 <= raw * 7)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::super::quant::tests::{holes, photo, plain};
    use super::super::Pixels;
    use super::*;
    use crate::rich::Samples;

    /// A small reader, by the specification: the pixels, the top row first.
    fn read(file: &[u8]) -> (usize, usize, usize, Vec<u8>) {
        let be16 = |at: usize| u16::from_be_bytes([file[at], file[at + 1]]) as usize;
        let be32 = |at: usize| u32::from_be_bytes(file[at..at + 4].try_into().unwrap()) as usize;
        assert_eq!((be16(0), file[3], be16(4), be32(12), be32(16)), (474, 1, 3, 0, 255));
        let (w, h, channels) = (be16(6), be16(8), be16(10));
        let mut out = vec![0; w * h * channels];
        if file[2] == 0 {
            assert_eq!(file.len(), 512 + out.len());
            for (i, &v) in file[512..].iter().enumerate() {
                out[((h - 1 - i / w % h) * w + i % w) * channels + i / w / h] = v;
            }
            return (w, h, channels, out);
        }
        assert_eq!(file[2], 1);
        let mut end = 512 + h * channels * 8;
        for y in 0..h {
            for c in 0..channels {
                let place = 512 + (c * h + y) * 4;
                let (from, len) = (be32(place), be32(place + h * channels * 4));
                let mut row = &file[from..from + len];
                end = end.max(from + len);
                let mut pixels = Vec::new();
                loop {
                    let n = (row[0] & 127) as usize;
                    if n == 0 {
                        assert_eq!(row.len(), 1);
                        break;
                    }
                    if row[0] & 128 != 0 {
                        pixels.extend_from_slice(&row[1..=n]);
                        row = &row[1 + n..];
                    } else {
                        pixels.extend(std::iter::repeat_n(row[1], n));
                        row = &row[2..];
                    }
                }
                assert_eq!(pixels.len(), w);
                for (x, v) in pixels.into_iter().enumerate() {
                    out[((h - 1 - y) * w + x) * channels + c] = v;
                }
            }
        }
        assert_eq!(end, file.len());
        (w, h, channels, out)
    }

    fn made(page: &Page) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        write(page, &mut out).unwrap();
        out.into_inner()
    }

    #[test]
    fn there_and_back() {
        for (w, h) in [(1, 1), (1, 9), (300, 1), (126, 5), (127, 5), (128, 5), (333, 211)] {
            // (The last: something of each, so that both runs and others are packed.)
            let half = Vec::from_iter(photo(w, h).chunks(w * 3).flat_map(|r| {
                let mut r = r.to_vec();
                r[..w / 2 * 3].fill(9);
                r
            }));
            for data in [photo(w, h), vec![255; w * h * 3], vec![0; w * h * 3], half] {
                let file = made(&Page { threads: 3, ..Page::new(plain(&data, w)) });
                assert!(file == made(&Page::new(plain(&data, w))));
                assert!(read(&file) == (w, h, 3, data), "{w} x {h}");
            }
        }
        let p = holes(90, 40, true);
        let Samples::U8(samples) = &p.samples else { unreachable!() };
        assert!(read(&made(&Page::new(Pixels::Rich(&p)))) == (90, 40, 4, samples.clone()));
    }

    /// Packed where that makes the file smaller, else as it is.
    #[test]
    fn packed_where_it_pays() {
        let (w, h) = (301, 200);
        let mut dice = 1u32;
        let noise = Vec::from_iter((0..w * h * 3).map(|_| {
            dice = dice.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (dice >> 16) as u8
        }));
        let mut half = noise.clone();
        half[..w * h * 3 / 2].fill(9);
        for (data, packed) in [(vec![9; w * h * 3], 1), (noise, 0), (half, 1)] {
            let file = made(&Page::new(plain(&data, w)));
            assert_eq!(file[2], packed);
            assert!(file.len() <= 512 + data.len() && read(&file) == (w, h, 3, data));
        }
    }

    /// The bar rises row by row to the last, in a file that isn't packed too.
    #[test]
    fn rows_are_told() {
        let told = std::sync::Mutex::new(vec![]);
        let data = photo(400, 500);
        made(&Page { rows_done: &|n| told.lock().unwrap().push(n), ..Page::new(plain(&data, 400)) });
        let told = told.into_inner().unwrap();
        assert!(told.is_sorted() && told.last() == Some(&500) && told.len() > 3, "{told:?}");
    }
}
