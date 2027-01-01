//! QOI, RGB or RGBA (qoiformat.org's specification, version 1.0): the file
//! its reference encoder writes, byte for byte, but made on all cores.
//!
//! What a pixel is written as depends on the one before it and on a table of
//! 64 pixels seen before. So the picture is cut into bands of rows, and:
//! - the table a band begins with is what the bands before it leave behind.
//!   Each place in it holds the last pixel put there, so a band is read
//!   backwards for it, and only until every place is found: a few hundred
//!   pixels of a photo;
//! - a run of equal pixels belongs to the band it begins in, and is followed
//!   into the next ones. Those begin with the first pixel that differs.

use std::ops::Range;
use std::sync::atomic::AtomicI32;

use super::pnm::{in_order, start, too_big, write_pieces, Cut, Picture};
use super::{Out, Page};
use crate::export::{cancelled, Refusal};

pub const READY: bool = true;

/// The reference reader's `QOI_PIXELS_MAX`: it refuses a picture from
/// `QOI_PIXELS_MAX / width` rows on.
const PIXELS_MAX: u64 = 400_000_000;
/// The longest run one byte holds.
const RUN_MAX: u32 = 62;
/// The pixel "before" the first: black, opaque.
const FIRST: u32 = 0xFF00_0000;

/// The 64 pixels seen before, by `place`. (All bytes 0 at the start.)
type Table = [u32; 64];

pub fn write(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let p = Picture::of(page, true)?;
    let bytes = p.bytes()?;
    if p.h as u64 >= PIXELS_MAX / p.w as u64 {
        return Err(too_big(&p, "QOI can't hold 400 million pixels or more"));
    }
    let mut head = b"qoif".to_vec();
    head.extend((p.w as u32).to_be_bytes());
    head.extend(p.h.to_be_bytes());
    head.extend([p.channels as u8, 0]); // 0: sRGB, the opacity linear
    start(out, &head)?;
    let rows = Rows { p, bytes };
    let cut = Cut::new(p.h, p.w * p.channels);
    // The table each band begins with.
    let mut tables: Vec<Table> = vec![[0; 64]];
    in_order(
        page,
        cut.bands() - 1,
        2 * page.threads.max(1),
        &|k, buf| {
            buf.clear();
            // (Black without opacity is all 0 too: a byte says "found".)
            for found in rows.leaves(cut.band(k)) {
                buf.push(found.is_some() as u8);
                buf.extend(found.unwrap_or(0).to_le_bytes());
            }
            Ok(0)
        },
        &mut |buf, _| {
            let mut table = tables[tables.len() - 1];
            for (kept, &[found, a, b, c, d]) in table.iter_mut().zip(buf.as_chunks::<5>().0) {
                if found == 1 {
                    *kept = u32::from_le_bytes([a, b, c, d]);
                }
            }
            tables.push(table);
            Ok(())
        },
    )?;
    // (As `encode` wants it.)
    let most = cut.rows() * p.w * (p.channels + 1) + 8;
    write_pieces(page, out, cut.bands(), most, &|k, buf| {
        let (band, table) = (cut.band(k), tables[k]);
        let done = band.end;
        if p.channels == 4 {
            rows.encode::<4>(band, table, buf, page.cancel);
        } else {
            rows.encode::<3>(band, table, buf, page.cancel);
        }
        done
    })?;
    start(out, &[0, 0, 0, 0, 0, 0, 0, 1])
}

/// Where a pixel is kept in the table: (3 r + 5 g + 7 b + 11 a) mod 64.
fn place(v: u32) -> usize {
    let (rb, ga) = (v & 0x00FF_00FF, v >> 8 & 0x00FF_00FF);
    (rb.wrapping_mul(0x0003_0007).wrapping_add(ga.wrapping_mul(0x0005_000B)) >> 16 & 63) as usize
}

/// A pixel of three or four bytes as one number, red lowest.
fn word(p: &[u8]) -> u32 {
    u32::from_le_bytes([p[0], p[1], p[2], if p.len() == 4 { p[3] } else { 255 }])
}

/// The picture's rows.
struct Rows<'a> {
    p: Picture<'a>,
    bytes: &'a [u8],
}

impl Rows<'_> {
    fn row(&self, y: u32) -> &[u8] {
        self.p.row(self.bytes, y)
    }

    /// The pixel before row `y`.
    fn before(&self, y: u32) -> u32 {
        if y == 0 {
            FIRST
        } else {
            word(&self.row(y - 1)[(self.p.w - 1) * self.p.channels..])
        }
    }

    /// What the rows leave in the table: for each place the last pixel put
    /// there, which is one that differs from the pixel before it.
    fn leaves(&self, rows: Range<u32>) -> [Option<u32>; 64] {
        let mut found = [None; 64];
        let mut missing = found.len();
        for y in rows.rev() {
            let mut pixels = self.row(y).rchunks_exact(self.p.channels).map(word);
            let mut left = pixels.next();
            while let Some(v) = left {
                left = pixels.next();
                let before = left.unwrap_or_else(|| self.before(y));
                let kept = &mut found[place(v)];
                if v != before && kept.is_none() {
                    *kept = Some(v);
                    missing -= 1;
                    if missing == 0 {
                        return found;
                    }
                }
            }
        }
        found
    }

    /// The rows' pixels, from the first that begins no run of an earlier
    /// band to the end of their last run, in place of what `buf` holds.
    fn encode<const N: usize>(&self, rows: Range<u32>, mut table: Table, buf: &mut Vec<u8>, cancel: &AtomicI32) {
        // At most N + 1 bytes a pixel, and eight are stored at a time.
        buf.resize(rows.len() * self.p.w * (N + 1) + 8, 0);
        let out = &mut buf[..];
        let mut at = 0;
        let mut prev = self.before(rows.start);
        let mut run = 0;
        let mut begun = rows.start == 0;
        for y in rows.clone() {
            for v in self.row(y).as_chunks::<N>().0.iter().map(|p| word(p)) {
                if v == prev {
                    run += begun as u32;
                    if run == RUN_MAX {
                        out[at] = run_of(run);
                        at += 1;
                        run = 0;
                    }
                    continue;
                }
                begun = true;
                if run > 0 {
                    out[at] = run_of(run);
                    at += 1;
                    run = 0;
                }
                let place = place(v);
                let known = table[place] == v;
                table[place] = v;
                let ([r, g, b, a], [pr, pg, pb, pa]) = (v.to_le_bytes(), prev.to_le_bytes());
                let same = N == 3 || a == pa;
                // The change of each colour, and of red and blue beside green's,
                // counted from the least that the shorter forms hold.
                let (r, g, b) = (r.wrapping_sub(pr), g.wrapping_sub(pg), b.wrapping_sub(pb));
                let [r2, g2, b2] = [r, g, b].map(|d| d.wrapping_add(2) as u64);
                let [r8, b8] = [r, b].map(|d| d.wrapping_sub(g).wrapping_add(8) as u64);
                let g32 = g.wrapping_add(32) as u64;
                // All four forms are worked out and the shortest that will do is
                // taken without a jump: which one it is can't be foreseen.
                let small = same & ((r2 | g2 | b2) < 4);
                let luma = same & ((r8 | b8) < 16) & (g32 < 64);
                let forms = [
                    place as u64,
                    0x40 | r2 << 4 | g2 << 2 | b2,
                    0x80 | g32 | (r8 << 4 | b8) << 8,
                    0xFF - same as u64 | (v as u64) << 8,
                ];
                let form = (known as u32 | (small as u32) << 1 | (luma as u32) << 2 | 8).trailing_zeros() as usize & 3;
                out[at..at + 8].copy_from_slice(&forms[form].to_le_bytes());
                at += [1, 1, 2, 5 - same as usize][form];
                prev = v;
            }
        }
        buf.truncate(at);
        if !begun {
            return; // An earlier band's run goes through all of it.
        }
        // (A picture of one colour is one run, which takes long. What a cancel
        // leaves unfinished here is never the last band, so never a file.)
        'run: for y in (rows.end..self.p.h).take_while(|_| !cancelled(cancel)) {
            for v in self.row(y).as_chunks::<N>().0.iter().map(|p| word(p)) {
                if v != prev {
                    break 'run;
                }
                run += 1;
                if run == RUN_MAX {
                    buf.push(run_of(run));
                    run = 0;
                }
            }
        }
        if run > 0 {
            buf.push(run_of(run));
        }
    }
}

fn run_of(length: u32) -> u8 {
    0xC0 | (length - 1) as u8
}
