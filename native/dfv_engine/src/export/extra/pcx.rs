//! PCX (ZSoft's "Technical Reference Manual", version 5): three planes of 8
//! bits a row, packed in runs; a picture without colours as one plane, with
//! the 256 greys behind it.

use std::sync::atomic::{AtomicBool, Ordering};

use super::pnm::{channel, start, write_pieces, Cut, Picture};
use super::{io_refusal, quant, Out, Page};
use crate::export::formats::{check_size, save};
use crate::export::Refusal;

pub fn write(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let p = Picture::of(page, false)?;
    let pixels = p.bytes()?;
    // (The sides are held in 16 bits.)
    check_size(save("pcx").expect("a save format"), p.w as u64, p.h as u64, None).map_err(Refusal::Words)?;
    let planes = if grey(&p, pixels, page)? { 1 } else { 3 };
    // A plane's row is an even number of bytes. (Not of these two widths: there
    // Pillow, and our reader after it, take a filled up row for one that isn't.
    // Every reader has the number from the file.)
    let line = if planes == 3 && (p.w == 1 || p.w == 3) { p.w } else { p.w.next_multiple_of(2) };
    let mut head = [0; 128];
    // Its mark, version 5, in runs, 8 bits a sample.
    head[..4].copy_from_slice(&[10, 5, 1, 8]);
    let ppi = page.ppi.round() as u16;
    let mut put = |at: usize, v: u16| head[at..at + 2].copy_from_slice(&v.to_le_bytes());
    // The last column and row; the resolution; the bytes of a plane's row; colours.
    for (at, v) in [(8, (p.w - 1) as u16), (10, (p.h - 1) as u16), (12, ppi), (14, ppi), (66, line as u16), (68, 1)] {
        put(at, v);
    }
    head[65] = planes as u8;
    start(out, &head)?;

    let cut = Cut::new(p.h, line * planes);
    // (At worst every byte is one of those that need another before them.)
    write_pieces(page, out, cut.bands(), cut.rows() * line * planes * 2, &|k, buf| {
        let band = cut.band(k);
        let done = band.end;
        buf.clear();
        let mut plane = vec![0; line];
        for y in band {
            let row = p.row(pixels, y);
            for c in 0..planes {
                channel(row, 3, &mut plane, |s| [s[c]]);
                pack(&plane, buf);
            }
        }
        done
    })?;
    if planes == 1 {
        out.write_all(&[12]).map_err(io_refusal)?;
        out.write_all(Vec::from_iter((0..=255).map(|v| [v; 3])).as_flattened()).map_err(io_refusal)?;
    }
    Ok(())
}

/// Whether no pixel has a colour.
fn grey(p: &Picture, pixels: &[u8], page: &Page) -> Result<bool, Refusal> {
    let cut = Cut::new(p.h, p.w * 3);
    let grey = AtomicBool::new(true);
    quant::each(cut.bands(), page.threads, page.cancel, &|k| {
        for y in cut.band(k) {
            if !grey.load(Ordering::Relaxed) {
                break;
            }
            if p.row(pixels, y).as_chunks::<3>().0.iter().any(|s| s[0] != s[1] || s[1] != s[2]) {
                grey.store(false, Ordering::Relaxed);
            }
        }
        Ok(())
    })?;
    Ok(grey.into_inner())
}

/// A plane's row: 192 and the number (to 63) of the same bytes that follow as
/// one; one alone as it is, if it isn't such a number itself.
fn pack(src: &[u8], out: &mut Vec<u8>) {
    let mut left = src;
    while let [v, rest @ ..] = left {
        let n = 1 + rest.iter().take(62).take_while(|s| *s == v).count();
        if n > 1 || *v >= 192 {
            out.push(192 | n as u8);
        }
        out.push(*v);
        left = &left[n..];
    }
}
