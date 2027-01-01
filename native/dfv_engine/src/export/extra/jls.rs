//! JPEG-LS without loss (PHASE6_DESIGN 6.1, F13): 8 or 16 bits, a grey picture
//! as one component, others as red, green and blue, each in a scan of its own.
//!
//! That way they are made side by side, which one scan can't be: restart markers
//! are read wrongly by FFmpeg, and so is colour mixed by pixel. It costs 0.8 % in
//! size against mixed by pixel (measured on a photo).

use std::sync::Mutex;

use super::pnm::{start, too_big, Picture, Values};
use super::{Out, Page};
use crate::error::Error;
use crate::export::{cancelled, Refusal};
use crate::jls::write::Writer;
use crate::work::run_tasks;

/// The longest side a JPEG-LS frame says without an extension few readers know.
const SIDE_MAX: usize = 65_535;
/// The samples of a scan that are written between two looks at `cancel` and two
/// steps of the bar.
const PIECE: usize = 1 << 19;
/// Left free for the rest of the program.
const SPARE: usize = 256 << 20;

pub fn write(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let p = Picture::of(page, false)?;
    if p.w > SIDE_MAX || p.h as usize > SIDE_MAX {
        return Err(too_big(&p, "JPEG-LS can't hold more than 65,535 px on a side"));
    }
    // (`shown` puts down component `part` of row `y`.)
    match p.samples {
        Values::U8(v) => file(page, out, &p, 8, grey(&p, v), &|y, part, to| pick(&p, v, y, part, to)),
        Values::U16(v) => file(page, out, &p, 16, grey(&p, v), &|y, part, to| pick(&p, v, y, part, to)),
        Values::F32(_) => Err(Refusal::Words(Error::internal("JPEG-LS takes whole numbers only"))),
    }
}

/// Whether all pixels are grey.
fn grey<T: PartialEq>(p: &Picture, samples: &[T]) -> bool {
    (0..p.h).all(|y| p.row(samples, y).as_chunks::<3>().0.iter().all(|px| px[0] == px[1] && px[1] == px[2]))
}

fn pick<T: Copy + Into<u16>>(p: &Picture, samples: &[T], y: u32, part: usize, to: &mut [u16]) {
    to.iter_mut().zip(p.row(samples, y).as_chunks::<3>().0).for_each(|(to, px)| *to = px[part].into());
}

/// A scan on its way, and what of it is not in the file yet.
struct Scan {
    writer: Writer,
    bytes: Vec<u8>,
}

type Rows<'a> = &'a (dyn Fn(u32, usize, &mut [u16]) + Sync);

fn file(page: &Page, out: &mut dyn Out, p: &Picture, depth: u8, grey: bool, shown: Rows) -> Result<(), Refusal> {
    let parts = if grey { 1 } else { 3 };
    start(out, &head(p, depth, parts))?;
    // The first scan goes to the file as it is made; what is ready of the others
    // is held. With no memory for that they are made one after the other.
    let held = (parts - 1) * p.w * p.h as usize * (depth as usize / 8);
    let together = if held < PIECE || crate::sys::room_for(held, SPARE) { parts } else { 1 };
    let piece = (PIECE / p.w).max(1);
    for first in (0..parts).step_by(together) {
        let new = |_| Ok(Mutex::new(Scan { writer: Writer::new((1 << depth) - 1, p.w)?, bytes: Vec::new() }));
        let scans: Vec<Mutex<Scan>> = (0..together).map(new).collect::<Result<_, Error>>().map_err(refusal)?;
        let lock = |i: usize| scans[i].lock().unwrap_or_else(|p| p.into_inner());
        start(out, &scan_head(first))?;
        for y in (0..p.h).step_by(piece) {
            if cancelled(page.cancel) {
                return Err(Refusal::Cancelled);
            }
            let end = p.h.min(y + piece as u32);
            let some = |i: usize| {
                let Scan { writer, bytes } = &mut *lock(i);
                for y in y..end {
                    writer.row(bytes, &|to| shown(y, first + i, to))?;
                }
                if end == p.h {
                    writer.end(bytes)?;
                }
                Ok(())
            };
            run_tasks(together, page.threads.max(1), page.cancel, some).map_err(refusal)?;
            let bytes = &mut lock(0).bytes;
            start(out, bytes)?;
            bytes.clear();
            (page.rows_done)(((first * p.h as usize + end as usize * together) / parts) as u32);
        }
        for i in 1..together {
            start(out, &scan_head(first + i))?;
            start(out, &lock(i).bytes)?;
        }
    }
    start(out, &[0xFF, 0xD9])
}

fn refusal(e: Error) -> Refusal {
    if e.kind == crate::ErrorKind::Cancelled { Refusal::Cancelled } else { Refusal::Words(e) }
}

/// The start of the image, and its frame (SOF55).
fn head(p: &Picture, depth: u8, parts: usize) -> Vec<u8> {
    let mut head = vec![0xFF, 0xD8, 0xFF, 0xF7, 0, 8 + 3 * parts as u8, depth];
    head.extend((p.h as u16).to_be_bytes());
    head.extend((p.w as u16).to_be_bytes());
    head.push(parts as u8);
    for part in 1..=parts as u8 {
        head.extend([part, 0x11, 0]);
    }
    head
}

/// The start of the scan of component `part`, without loss.
fn scan_head(part: usize) -> [u8; 10] {
    [0xFF, 0xDA, 0, 8, 1, part as u8 + 1, 0, 0, 0, 0]
}
