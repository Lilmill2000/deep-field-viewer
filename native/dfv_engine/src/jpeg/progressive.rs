//! Progressive JPEG (P6-N3a, PHASE6_DESIGN 3): every scan read side by side.
//!
//! A progressive file has the picture's coefficients in some ten scans: first
//! each block's DC, then its AC coefficients in parts, then one more bit of
//! them all, and another. libjpeg and zune read one scan after the other over
//! the whole picture, so that each goes through all coefficients (72 MB of 24
//! megapixels) again. Here the ends of all scans are found first, and then
//! they are read together, a band of the picture at a time: the first scan's
//! part of a band, the second's, and so on, and then its pixels. So the
//! coefficients of a few bands are all that is held ([`RING`]), and with more
//! than one worker each scan is read by another, some bands behind the one
//! that its coefficients come from.
//!
//! - The DC of all blocks is held for itself (a 64th of the coefficients), as
//!   the first look at the picture ([`dc_look`]) needs all of them, and before
//!   any band.
//! - Each block's coefficients that aren't 0 are marked in 64 bits: a scan that
//!   refines them goes from one to the next without looking at the others.
//! - Only a whole, clean file whose scans follow each other as the standard
//!   says is taken (G.1.1.1.1: a coefficient's first scan, then one bit less
//!   each time), with nothing between them but tables and restart intervals.
//!   What is damaged or strange anywhere is left to zune as before
//!   (`two_stage::decode_progressive`), which draws of it what it did.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, RwLock};

use zune_core::bytestream::ZCursor;
use zune_jpeg::dfv::CoeffLayout;
use zune_jpeg::JpegDecoder;

use crate::error::Error;
use crate::jpeg::huffman::{Bits, Table, NATURAL, OTHER};
use crate::jpeg::segments::segments;
use crate::jpeg::two_stage::{dc_look, stage_two, Geometry, Scratch, BAND_H};
use crate::room::filled;
use crate::store::Coarse;
use crate::work::panic_error;

/// Scans of a file that is taken (zune reads 100; libjpeg's usual script has 10).
const MOST_SCANS: usize = 64;

/// The lowest bit a coefficient's first scan may leave for later ones (the
/// usual scripts leave 2 at most; the standard allows 13).
const MOST_LOW: u32 = 5;

/// Bands whose coefficients are held: with more threads one for every scan that is
/// under way; with one those that a band's pixels need, so that they stay in the
/// processor's cache.
const RING: usize = 12;
const RING_ALONE: usize = 3;

/// Threads at one file, the caller's among them. The last scan of brightness alone is a
/// third of all the work, so more than three or four have nothing to do (24
/// megapixels here: 117 ms on 1, 67 on 2, 57 on 4, 56 on 6 and on 8).
const MOST_THREADS: usize = 4;

/// One scan: what its header says, and where its data lies.
struct Scan {
    /// The components' places in the frame, each with its DC table.
    comps: Vec<(usize, Option<Arc<Table>>)>,
    ac: Option<Arc<Table>>,
    /// The first and last coefficient (zigzag), and the bits before and after.
    first: u32,
    last: u32,
    high: u32,
    low: u32,
    /// MCUs to a restart interval (0: none).
    restart: usize,
    start: usize,
    end: usize,
}

impl Scan {
    fn dc(&self) -> bool {
        self.first == 0
    }
}

/// All scans of `data`, a progressive file laid out as `l` says, or None if it
/// isn't one to be read here (this module's introduction).
fn read_scans(data: &[u8], l: &CoeffLayout) -> Option<Vec<Scan>> {
    let mut tables = Tables { dc: Default::default(), ac: Default::default(), restart: 0 };
    let mut ids = Vec::new();
    let header = segments(data).ok()?;
    for s in &header {
        let p = &data[s.start..s.end];
        match s.marker {
            0xC2 => {
                let n = *p.get(5)? as usize;
                ids = p.get(6..6 + 3 * n)?.chunks(3).map(|c| c[0]).collect();
            }
            0xC4 | 0xDD => tables.take(s.marker, p)?,
            _ => {}
        }
    }
    let first = header.last().filter(|s| s.marker == 0xDA)?;
    // The bit that each coefficient of each component stands at (99: not read yet).
    let mut stands = [[99u8; 64]; 3];
    let mut scans = Vec::new();
    let (mut p, mut start) = (&data[first.start..first.end], first.end);
    loop {
        if scans.len() == MOST_SCANS {
            return None;
        }
        let mut scan = tables.scan(p, &ids, start)?;
        for &(c, _) in &scan.comps {
            if scan.high == 0 && scan.first > 0 && stands[c][0] == 99 {
                return None;
            }
            for at in &mut stands[c][scan.first as usize..=scan.last as usize] {
                if *at != if scan.high == 0 { 99 } else { scan.high as u8 } {
                    return None;
                }
                *at = scan.low as u8;
            }
        }
        let mut at = scan_end(data, start)?;
        scan.end = at;
        scans.push(scan);
        // The tables before the next scan.
        loop {
            let marker = *data.get(at + 1)?;
            if marker == 0xD9 {
                let whole = l.components.len() == ids.len() && stands[..ids.len()].iter().all(|s| s[0] != 99);
                return whole.then_some(scans);
            }
            let length = u16::from_be_bytes([*data.get(at + 2)?, *data.get(at + 3)?]) as usize;
            p = data.get(at + 4..(at + 2 + length).max(at + 4))?;
            at += 2 + length.max(2);
            if marker == 0xDA {
                start = at;
                break;
            }
            tables.take(marker, p)?;
            if data.get(at) != Some(&0xFF) {
                return None;
            }
        }
    }
}

/// The tables as they stand at one place in the file.
struct Tables {
    dc: [Option<Arc<Table>>; 4],
    ac: [Option<Arc<Table>>; 4],
    restart: usize,
}

impl Tables {
    /// A segment of tables, or None if it is of another kind, or wrong.
    fn take(&mut self, marker: u8, mut p: &[u8]) -> Option<()> {
        if marker == 0xDD {
            self.restart = u16::from_be_bytes(p.try_into().ok()?) as usize;
            return Some(());
        }
        if marker != 0xC4 {
            return None;
        }
        while !p.is_empty() {
            let (ac, id) = (p[0] >> 4 == 1, (p[0] & 15) as usize);
            let counts = p.get(1..17)?;
            let n: usize = counts.iter().map(|&c| c as usize).sum();
            let vals = p.get(17..17 + n)?;
            // (No code of ones alone, and no DC of more bits than there are: as zune.)
            let mut codes = 0;
            for &c in counts {
                codes = codes * 2 + c as usize;
            }
            if p[0] >> 4 > 1 || id > 3 || codes >= 1 << 16 || (!ac && vals.iter().any(|&v| v > 15)) {
                return None;
            }
            let table = Some(Arc::new(Table::new(counts, vals, ac)?));
            if ac {
                self.ac[id] = table;
            } else {
                self.dc[id] = table;
            }
            p = &p[17 + n..];
        }
        Some(())
    }

    /// The scan whose header is `p`.
    fn scan(&self, p: &[u8], ids: &[u8], start: usize) -> Option<Scan> {
        let n = *p.first()? as usize;
        if p.len() != 4 + 2 * n || n == 0 || n > ids.len() || ids.len() > 3 {
            return None;
        }
        let [first, last, bits] = *<&[u8; 3]>::try_from(&p[1 + 2 * n..]).ok()?;
        let (first, last, high, low) = (first as u32, last as u32, (bits >> 4) as u32, (bits & 15) as u32);
        let of_one_kind = if first == 0 { last == 0 } else { n == 1 && first <= last && last <= 63 };
        if !of_one_kind || low > MOST_LOW || (high != 0 && low + 1 != high) {
            return None;
        }
        let (mut comps, mut ac) = (Vec::with_capacity(n), None);
        for c in p[1..1 + 2 * n].chunks(2) {
            let index = ids.iter().position(|&id| id == c[0])?;
            let (d, a) = ((c[1] >> 4) as usize, (c[1] & 15) as usize);
            if comps.iter().any(|&(i, _)| i == index) {
                return None;
            }
            // (zune wants a DC scan's tables there also when it only refines.)
            let mut dc = None;
            if first == 0 {
                dc = Some(self.dc.get(d)?.clone()?);
            } else {
                ac = Some(self.ac.get(a)?.clone()?);
            }
            comps.push((index, dc));
        }
        Some(Scan { comps, ac, first, last, high, low, restart: self.restart, start, end: 0 })
    }
}

/// Where the data of a scan from `at` on ends: the `FF` of a marker that isn't
/// a restart.
fn scan_end(data: &[u8], mut at: usize) -> Option<usize> {
    loop {
        // (Eight bytes at a time: this goes through the whole file.)
        while let Some(eight) = data.get(at..at + 8) {
            let x = !u64::from_le_bytes(eight.try_into().unwrap());
            let ff = x.wrapping_sub(0x0101_0101_0101_0101) & !x & 0x8080_8080_8080_8080;
            if ff != 0 {
                at += ff.trailing_zeros() as usize / 8;
                break;
            }
            at += 8;
        }
        while *data.get(at)? != 0xFF {
            at += 1;
        }
        match *data.get(at + 1)? {
            0 | 0xD0..=0xD7 => at += 2,
            0xFF => at += 1,
            _ => return Some(at),
        }
    }
}

/// How far a scan is read.
struct Reader<'a> {
    bits: Bits<'a>,
    preds: [i32; 3],
    /// Blocks to come without anything new in them.
    empty: u32,
    /// MCUs left of the restart interval.
    todo: usize,
}

/// Why a scan is left to zune.
struct Refused;

/// The blocks of a component in one band.
struct Blocks {
    coefficients: Vec<i16>,
    /// Of each block those that aren't 0 (bit 0: the first in zigzag order; its DC left out).
    some: Vec<u64>,
}

impl Blocks {
    /// To begin with a band: nothing but the DC.
    fn begin(&mut self, dc: &[i16], low: &[i16]) {
        self.some.fill(0);
        for ((block, &dc), &low) in self.coefficients.chunks_exact_mut(64).zip(dc).zip(low) {
            block.fill(0);
            // (The bits a scan adds are 0 before it, also in a number below 0.)
            block[0] = dc | low;
        }
    }
}

/// The DC of a band's blocks, component after component: of the scans that come
/// first, and the bits of those that refine them.
struct Dcs {
    first: Vec<i16>,
    low: Vec<i16>,
}

/// The parts of the file, and what each of them needs from the others.
struct Plan<'a> {
    data: &'a [u8],
    l: &'a CoeffLayout,
    g: &'a Geometry,
    scans: &'a [Scan],
    /// Where each component's DC begins in a band's, and how many a band has.
    dc_at: [usize; 3],
    dc_len: usize,
}

impl<'a> Plan<'a> {
    fn new(data: &'a [u8], l: &'a CoeffLayout, g: &'a Geometry, scans: &'a [Scan]) -> Plan<'a> {
        let (mut dc_at, mut dc_len) = ([0; 3], 0);
        for (at, c) in dc_at.iter_mut().zip(&g.comps) {
            *at = dc_len;
            dc_len += c.blocks * c.v * g.mpb;
        }
        Plan { data, l, g, scans, dc_at, dc_len }
    }

    fn readers(&self) -> Vec<Mutex<Reader<'a>>> {
        let reader = |s: &Scan| Reader { bits: Bits::new(self.data, s.start), preds: [0; 3], empty: 0, todo: s.restart };
        self.scans.iter().map(|s| Mutex::new(reader(s))).collect()
    }

    fn dcs(&self) -> Result<Vec<Mutex<Dcs>>, Error> {
        let mut all = Vec::with_capacity(self.g.bands);
        while all.len() < self.g.bands {
            all.push(Mutex::new(Dcs { first: filled(self.dc_len)?, low: filled(self.dc_len)? }));
        }
        Ok(all)
    }

    /// Room for a band, by component.
    fn slot(&self) -> Result<Vec<RwLock<Blocks>>, Error> {
        let mut slot = Vec::with_capacity(3);
        for c in &self.g.comps {
            let n = c.blocks * c.v * self.g.mpb;
            slot.push(RwLock::new(Blocks { coefficients: filled(n * 64)?, some: filled(n)? }));
        }
        Ok(slot)
    }

    /// The rows of MCUs of a band.
    fn rows(&self, band: usize) -> std::ops::Range<usize> {
        band * self.g.mpb..((band + 1) * self.g.mpb).min(self.g.mcu_y)
    }

    /// Of a scan with one component: the rows of blocks that it has in a band,
    /// and the blocks to a row. (Only the real ones: A.2.2.)
    fn own_rows(&self, c: usize, band: usize) -> (std::ops::Range<usize>, usize) {
        let k = &self.g.comps[c];
        let rows = self.rows(band);
        let end = k.dh.div_ceil(8);
        ((rows.start * k.v).min(end)..(rows.end * k.v).min(end), k.dw.div_ceil(8))
    }

    /// Scan `s`'s part of `band`, a DC scan.
    fn read_dc(&self, s: &Scan, r: &mut Reader<'a>, band: usize, dcs: &mut Dcs) -> Result<(), Refused> {
        let refines = s.high > 0;
        let to = if refines { &mut dcs.low } else { &mut dcs.first };
        // One block's place, and its component's among the scan's.
        let mut one = |r: &mut Reader<'a>, at: usize, c: usize, table: &Table| {
            r.bits.fill();
            if refines {
                to[at] |= (r.bits.get(1) << s.low) as i16;
                return Ok(());
            }
            r.preds[c] = r.preds[c].wrapping_add(r.bits.difference(table).ok_or(Refused)?);
            // (No picture's DC goes beyond 16 bits, its step taken in; what zune makes of
            // one that does, in a damaged file, is its own.)
            let v = i16::try_from(i64::from(r.preds[c]) << s.low).map_err(|_| Refused)?;
            i16::try_from(i32::from(v) * self.l.components[c].qt[0]).map_err(|_| Refused)?;
            to[at] = v;
            Ok(())
        };
        let last = band + 1 == self.g.bands;
        if let [(c, table)] = &s.comps[..] {
            let (c, table) = (*c, table.as_ref().ok_or(Refused)?);
            let (rows, across) = self.own_rows(c, band);
            let from = band * self.g.mpb * self.g.comps[c].v;
            for row in rows.clone() {
                for x in 0..across {
                    one(r, self.dc_at[c] + (row - from) * self.g.comps[c].blocks + x, c, table)?;
                    self.after(s, r, 1, last && row + 1 == rows.end && x + 1 == across)?;
                }
                if r.bits.overread() {
                    return Err(Refused);
                }
            }
            return Ok(());
        }
        let rows = self.rows(band);
        let mut comps = Vec::with_capacity(3);
        for (c, table) in &s.comps {
            let k = &self.l.components[*c];
            comps.push((*c, table.as_ref().ok_or(Refused)?, k.h, k.v, self.dc_at[*c], self.g.comps[*c].blocks));
        }
        for row in rows.clone() {
            for x in 0..self.l.mcu_x {
                for &(c, table, h, v, at, blocks) in &comps {
                    for y in 0..v {
                        for i in 0..h {
                            one(r, at + ((row - rows.start) * v + y) * blocks + x * h + i, c, table)?;
                        }
                    }
                }
                self.after(s, r, 1, last && row + 1 == rows.end && x + 1 == self.l.mcu_x)?;
            }
            if r.bits.overread() {
                return Err(Refused);
            }
        }
        Ok(())
    }

    /// Scan `s`'s part of `band`, an AC scan.
    fn read_ac(&self, s: &Scan, r: &mut Reader<'a>, band: usize, to: &mut Blocks) -> Result<(), Refused> {
        let (c, table) = (s.comps[0].0, s.ac.as_ref().ok_or(Refused)?);
        let (rows, across) = self.own_rows(c, band);
        let (from, blocks) = (band * self.g.mpb * self.g.comps[c].v, self.g.comps[c].blocks);
        let last = band + 1 == self.g.bands;
        for row in rows.clone() {
            let at = (row - from) * blocks;
            let some = &mut to.some[at..at + across];
            let line = &mut to.coefficients[at * 64..(at + across) * 64];
            let mut x = 0;
            while x < across {
                // (Up to the next restart marker, or to the end of the row.)
                let n = if s.restart > 0 { r.todo.min(across - x) } else { across - x };
                let (some, line) = (&mut some[x..x + n], &mut line[x * 64..(x + n) * 64]);
                if s.high == 0 { first(s, table, r, line, some) } else { refine(s, table, r, line, some) }.ok_or(Refused)?;
                x += n;
                self.after(s, r, n, last && row + 1 == rows.end && x == across)?;
            }
            if r.bits.overread() {
                return Err(Refused);
            }
        }
        Ok(())
    }

    /// After `n` MCUs of a scan, which don't go beyond a restart: the restart
    /// marker if there must be one, or the scan's end if that is it.
    #[inline(always)]
    fn after(&self, s: &Scan, r: &mut Reader<'a>, n: usize, end: bool) -> Result<(), Refused> {
        if end {
            // (Nothing is left over: neither bits nor blocks.)
            return if r.empty == 0 && r.bits.last_end() == (true, s.end) { Ok(()) } else { Err(Refused) };
        }
        if s.restart > 0 {
            r.todo -= n;
            if r.todo == 0 {
                let (at, _) = r.bits.restart_marker().filter(|_| r.empty == 0).ok_or(Refused)?;
                *r = Reader { bits: Bits::new(self.data, at), preds: [0; 3], empty: 0, todo: s.restart };
            }
        }
        Ok(())
    }

    /// The first look at the picture, once all first DC scans are read.
    fn look(&self, dcs: &[Mutex<Dcs>]) -> Option<Coarse> {
        let held: Vec<MutexGuard<Dcs>> = dcs.iter().map(lock).collect();
        let to_band = |c: usize| self.g.comps[c].blocks * self.g.comps[c].v * self.g.mpb;
        dc_look(self.l, &|c, i| held[i / to_band(c)].first[self.dc_at[c] + i % to_band(c)])
    }
}

/// The blocks of one row in a scan that is the first of its coefficients
/// (G.1.2.2), up to the end of the row.
fn first(s: &Scan, t: &Table, r: &mut Reader, line: &mut [i16], some: &mut [u64]) -> Option<()> {
    let (before, last) = (s.first as usize - 1, s.last as usize);
    let mut x = 0;
    while x < some.len() {
        if r.empty > 0 {
            let n = (r.empty as usize).min(some.len() - x);
            (x, r.empty) = (x + n, r.empty - n as u32);
            continue;
        }
        let block: &mut [i16; 64] = (&mut line[x * 64..x * 64 + 64]).try_into().unwrap();
        let mut found = 0u64;
        let mut k = before;
        while k < last {
            r.bits.fill();
            let mut e = t.fast[r.bits.peek()];
            if e & OTHER == 0 {
                k += (e >> 24) as usize;
                block[NATURAL[k & 127] as usize & 63] = r.bits.value(e) << s.low;
                found |= 1 << (k & 63);
                if k >= last {
                    break;
                }
                e = t.fast[r.bits.peek()];
                if e & OTHER == 0 {
                    k += (e >> 24) as usize;
                    block[NATURAL[k & 127] as usize & 63] = r.bits.value(e) << s.low;
                    found |= 1 << (k & 63);
                    continue;
                }
            }
            r.bits.fill();
            let code = other(&mut r.bits, t, e)?;
            match (code >> 4, code & 15) {
                (15, 0) => k += 16,
                (run, 0) => {
                    // This block's end, and that of as many more.
                    r.empty = (1 << run) - 1 + if run > 0 { r.bits.get(run as u32) as u32 } else { 0 };
                    k = last;
                }
                (run, size) if size <= 10 => {
                    k += run as usize + 1;
                    let bits = r.bits.get(size as u32);
                    let value = if bits >> (size - 1) == 0 { bits - (1 << size) + 1 } else { bits };
                    block[NATURAL[k & 127] as usize & 63] = (value as i16) << s.low;
                    found |= 1 << (k & 63);
                }
                _ => return None,
            }
        }
        if k != last {
            return None;
        }
        some[x] |= found;
        x += 1;
    }
    Some(())
}

/// The symbol of a code whose entry `e` is one of [`OTHER`].
#[inline(always)]
fn other(bits: &mut Bits, t: &Table, e: u32) -> Option<u8> {
    if e & 0xFF != 0 {
        bits.skip(e & 0xFF);
        Some((e >> 16) as u8)
    } else {
        bits.long(t)
    }
}

/// Of each byte its bits that are 1, lowest first, a byte each.
const PLACES: [u64; 256] = {
    let (mut all, mut byte) = ([0; 256], 0);
    while byte < 256 {
        let (mut bit, mut n) = (0, 0);
        while bit < 8 {
            if byte >> bit & 1 == 1 {
                all[byte] |= bit << (8 * n);
                n += 1;
            }
            bit += 1;
        }
        byte += 1;
    }
    all
};

/// The places of the bits of `which` that are 1, lowest first, and how many.
#[inline(always)]
fn places(which: u64) -> ([u8; 72], usize) {
    let (mut all, mut n) = ([0; 72], 0);
    for i in 0..8 {
        let byte = (which >> (8 * i)) as u8;
        let eight = PLACES[byte as usize] + i as u64 * 0x0808_0808_0808_0808;
        // (`n` is 8 * i at most.)
        all[n & 63..][..8].copy_from_slice(&eight.to_le_bytes());
        n += byte.count_ones() as usize;
    }
    (all, n)
}

/// The blocks of one row in a scan that adds a bit to coefficients (G.1.2.3):
/// to those that aren't 0 a bit each, and which of the others are 1 or -1 now.
fn refine(s: &Scan, t: &Table, r: &mut Reader, line: &mut [i16], some: &mut [u64]) -> Option<()> {
    let one = 1i16 << s.low;
    let all = (!0u64 >> (63 - s.last)) & (!0 << s.first);
    for (block, some) in line.chunks_exact_mut(64).zip(some) {
        let block: &mut [i16; 64] = block.try_into().unwrap();
        // The ones that aren't 0, whose bits lie between the codes of the block, each
        // in its place: they are collected, and added when all are there.
        let old = *some & all;
        let (mut added, mut have) = (0u64, 0);
        if r.empty == 0 {
            // The others in their order, and how many are passed. (Of those before the
            // place `z` of the `n`th, `z - first - n` aren't 0.)
            let (zeros, count) = places(!old & all);
            let mut n = 0;
            loop {
                r.bits.fill();
                let e = t.fast[r.bits.peek()];
                let value;
                if e & OTHER == 0 {
                    if (e >> 16) as u8 != 1 {
                        return None;
                    }
                    n += (e >> 24) as usize;
                    value = r.bits.value(e) << s.low;
                } else {
                    let code = other(&mut r.bits, t, e)?;
                    match (code >> 4, code & 15) {
                        (15, 0) => (n, value) = (n + 16, 0),
                        (run, 0) => {
                            // This block's end, and that of as many more.
                            r.empty = (1 << run) + if run > 0 { r.bits.get(run as u32) as u32 } else { 0 };
                            break;
                        }
                        (run, 1) => (n, value) = (n + run as usize + 1, if r.bits.get(1) == 1 { one } else { -one }),
                        _ => return None,
                    }
                }
                if n > count {
                    return None;
                }
                let here = zeros[n - 1] as u32;
                let before = here - s.first - (n as u32 - 1);
                added = added << (before - have) | r.bits.few(before - have);
                have = before;
                if value != 0 {
                    block[NATURAL[here as usize] as usize & 63] = value;
                    *some |= 1 << here;
                }
                if here == s.last {
                    break;
                }
            }
        }
        // The bits of those after the last code.
        let total = old.count_ones();
        if r.empty > 0 {
            r.bits.fill();
            added = added << (total - have) | r.bits.few(total - have);
            r.empty -= 1;
            have = total;
        }
        if have != total {
            return None;
        }
        let mut added = added << ((64 - total) & 63);
        let mut old = old;
        while old != 0 {
            let v = &mut block[NATURAL[old.trailing_zeros() as usize] as usize & 63];
            old &= old - 1;
            // (Away from 0.)
            let below = *v >> 15;
            *v += ((((added as i64) >> 63) as i16 & one) ^ below) - below;
            added <<= 1;
        }
    }
    Some(())
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// Decode `data`, a whole progressive JPEG of `width` x `height` (as stored),
/// into `out` (`width * height * 3` bytes), on `workers` threads. `look` gets
/// the first look at it before any row is told, `rows_done` how many rows from
/// the top are final, as more of them are.
///
/// `Ok(false)`: not a file for this decoder, or damaged; `out` may hold part of
/// it and is another decoder's to write. `Err`: cancelled, no memory, or a
/// panic. `Ok(true)` also says that the file is whole, to its end marker.
#[allow(clippy::too_many_arguments)]
pub fn decode(
    data: &[u8],
    width: u32,
    height: u32,
    out: &mut [u8],
    cancel: &AtomicI32,
    workers: usize,
    look: &(dyn Fn(Coarse) + Sync),
    rows_done: &(dyn Fn(usize) + Sync),
) -> Result<bool, Error> {
    let mut dec = JpegDecoder::new_with_options(ZCursor::new(data), crate::jpeg::whole::options());
    let Ok(Some(l)) = dec.dfv_progressive_layout() else {
        return Ok(false);
    };
    drop(dec);
    if (l.width, l.height) != (width as usize, height as usize) || out.len() != l.width * l.height * 3 {
        return Ok(false);
    }
    let Some(g) = Geometry::new(&l, BAND_H) else {
        return Ok(false);
    };
    let Some(scans) = read_scans(data, &l) else {
        return Ok(false);
    };
    side_by_side(&Plan::new(data, &l, &g, &scans), out, cancel, workers, look, rows_done)
}

/// What is done band after band, each line of work by one thread at a time (the
/// pixels, whose bands don't need each other, by more).
#[derive(Clone, Copy)]
enum Line {
    /// A scan.
    Scan(usize),
    /// A component's coefficients set to its DC alone, for the AC scans to add to.
    Begin(usize),
    /// Stage two.
    Pixels,
}

struct Work {
    line: Line,
    /// The lines that must have done a band before this one can.
    after: Vec<usize>,
    /// The next band.
    next: usize,
    /// It is being done.
    busy: bool,
}

struct State {
    lines: Vec<Work>,
    /// Bands of the pixels that are done: those before `top` all, and which after.
    top: usize,
    done: Vec<bool>,
    /// Threads at work, or on their way to it.
    active: usize,
    /// First DC scans left to read, and whether the look at them was given.
    dc_left: usize,
    looked: bool,
    /// To be ended, and why.
    ended: Option<Result<bool, Error>>,
}

/// All that the threads of [`side_by_side`] share.
struct Shared<'a> {
    p: &'a Plan<'a>,
    readers: Vec<Mutex<Reader<'a>>>,
    dcs: Vec<Mutex<Dcs>>,
    /// By slot and component.
    ring: Vec<Vec<RwLock<Blocks>>>,
    rows: Vec<Mutex<Option<&'a mut [u8]>>>,
    scratches: Mutex<Vec<Scratch>>,
    state: Mutex<State>,
    changed: Condvar,
    /// Threads at work at most.
    most: usize,
    cancel: &'a AtomicI32,
    look: &'a (dyn Fn(Coarse) + Sync),
    rows_done: &'a (dyn Fn(usize) + Sync),
}

impl Shared<'_> {
    /// How many bands `line` may do now, from `next` on (0: none).
    fn free(&self, s: &State, i: usize) -> usize {
        let w = &s.lines[i];
        let bands = self.p.g.bands;
        if w.next == bands || w.busy {
            return 0;
        }
        let there = w.after.iter().map(|&a| s.lines[a].next).min().unwrap_or(bands);
        match w.line {
            Line::Scan(_) => usize::from(there > w.next),
            // (The slot must be free: no band of pixels left that reads what is in it.)
            Line::Begin(_) => {
                let held = if self.p.g.vertical { s.top.saturating_sub(1) } else { s.top };
                usize::from(there > w.next && w.next < held + self.ring.len())
            }
            Line::Pixels => {
                let there = if self.p.g.vertical && there < bands { there.saturating_sub(1) } else { there };
                there.saturating_sub(w.next)
            }
        }
    }

    /// The next thing to do, taken; and how many more there are.
    fn pick(&self, s: &mut State) -> (Option<(usize, usize)>, usize) {
        if s.ended.is_some() {
            return (None, 0);
        }
        // The first look before all, then what is nearest to the top.
        let (mut best, mut all) = (None, 0);
        for i in 0..s.lines.len() {
            let n = self.free(s, i);
            if n > 0 {
                all += n;
                let w = &s.lines[i];
                let early = matches!(w.line, Line::Scan(k) if self.p.scans[k].dc() && self.p.scans[k].high == 0);
                let rank = (!early, w.next, i);
                if best.is_none_or(|b| rank < b) {
                    best = Some(rank);
                }
            }
        }
        let Some((_, band, i)) = best else { return (None, 0) };
        let w = &mut s.lines[i];
        if matches!(w.line, Line::Pixels) {
            w.next += 1;
        } else {
            w.busy = true;
        }
        (Some((i, band)), all - 1)
    }

    /// One band of one line. False: the file is to be left to zune.
    fn work(&self, line: Line, band: usize) -> Result<bool, Error> {
        let p = self.p;
        let slot = |b: usize| &self.ring[b % self.ring.len()];
        match line {
            Line::Scan(i) => {
                let s = &p.scans[i];
                let mut r = lock(&self.readers[i]);
                let read = if s.dc() {
                    p.read_dc(s, &mut r, band, &mut lock(&self.dcs[band]))
                } else {
                    let mut to = slot(band)[s.comps[0].0].write().unwrap_or_else(|p| p.into_inner());
                    p.read_ac(s, &mut r, band, &mut to)
                };
                Ok(read.is_ok())
            }
            Line::Begin(c) => {
                let mut to = slot(band)[c].write().unwrap_or_else(|p| p.into_inner());
                let dc = lock(&self.dcs[band]);
                to.begin(&dc.first[p.dc_at[c]..], &dc.low[p.dc_at[c]..]);
                Ok(true)
            }
            Line::Pixels => {
                let Some(out) = lock(&self.rows[band]).take() else {
                    return Err(Error::internal("a band of the picture was handed out twice"));
                };
                let from = band - usize::from(p.g.vertical && band > 0);
                let to = (band + 1 + usize::from(p.g.vertical)).min(p.g.bands);
                let n = p.g.comps.len();
                let mut held = Vec::with_capacity(3 * n);
                for b in from..to {
                    for blocks in slot(b) {
                        held.push(blocks.read().unwrap_or_else(|p| p.into_inner()));
                    }
                }
                let row = |c: usize, r: usize| {
                    let k = &p.g.comps[c];
                    let (to_band, len) = (k.v * p.g.mpb, k.blocks * 64);
                    &held[(r / to_band - from) * n + c].coefficients[r % to_band * len..][..len]
                };
                let mut s = lock(&self.scratches).pop().unwrap_or_default();
                let y = band * p.g.band_h;
                let done = stage_two(p.g, y, (y + p.g.band_h).min(p.g.height), out, &mut s, &row);
                lock(&self.scratches).push(s);
                done.map(|_| true)
            }
        }
    }

    /// Work until there is none for this thread. `scope`: where others are asked for
    /// (None: there are none). `caller`: it is the one that waits for the end.
    fn run<'s>(&'s self, scope: Option<&rayon_core::Scope<'s>>, caller: bool) {
        let mut s = lock(&self.state);
        loop {
            if self.cancel.load(Ordering::Relaxed) != 0 && s.ended.is_none() {
                s.ended = Some(Err(Error::cancelled()));
            }
            let (Some((i, band)), more) = self.pick(&mut s) else {
                if !caller || s.ended.is_some() {
                    s.active -= 1;
                    self.changed.notify_all();
                    return;
                }
                s.active -= 1;
                if s.active == 0 {
                    // (No line can go on and none is being done: there is no such plan.)
                    s.ended = Some(Err(Error::internal("the scans of a JPEG wait for each other")));
                    return;
                }
                s = self.changed.wait(s).unwrap_or_else(|p| p.into_inner());
                s.active += 1;
                continue;
            };
            let line = s.lines[i].line;
            let start = more.min(self.most.saturating_sub(s.active));
            s.active += start;
            drop(s);
            for _ in 0..start {
                if let Some(scope) = scope {
                    scope.spawn(move |scope| self.run(Some(scope), false));
                }
            }
            let done = catch_unwind(AssertUnwindSafe(|| self.work(line, band))).unwrap_or_else(|p| Err(panic_error(p)));
            s = lock(&self.state);
            match done {
                Ok(true) => s = self.after(s, i, line, band),
                other => {
                    s.ended.get_or_insert(other);
                }
            }
            self.changed.notify_all();
        }
    }

    /// Band `band` of `line` is done.
    fn after<'s>(&'s self, mut s: MutexGuard<'s, State>, i: usize, line: Line, band: usize) -> MutexGuard<'s, State> {
        let p = self.p;
        let mut news = false;
        match line {
            Line::Pixels => {
                s.done[band] = true;
                while s.top < p.g.bands && s.done[s.top] {
                    s.top += 1;
                    news = true;
                }
            }
            _ => {
                s.lines[i].next = band + 1;
                s.lines[i].busy = false;
                let first = matches!(line, Line::Scan(k) if p.scans[k].dc() && p.scans[k].high == 0);
                if first && band + 1 == p.g.bands {
                    s.dc_left -= 1;
                    if s.dc_left == 0 {
                        // (The others work on, but no row is told before it.)
                        drop(s);
                        if let Some(l) = p.look(&self.dcs) {
                            (self.look)(l);
                        }
                        s = lock(&self.state);
                        s.looked = true;
                        news = s.top > 0;
                    }
                }
            }
        }
        if news && s.looked && s.ended.is_none() {
            // (Under the lock, so the calls come in order.)
            (self.rows_done)((s.top * p.g.band_h).min(p.g.height));
            if s.top == p.g.bands {
                s.ended = Some(Ok(true));
            }
        }
        s
    }
}

/// [`decode`] with each scan on a thread of its own, as far as there are any; on
/// this thread alone if there is no other.
fn side_by_side(
    p: &Plan,
    out: &mut [u8],
    cancel: &AtomicI32,
    workers: usize,
    look: &(dyn Fn(Coarse) + Sync),
    rows_done: &(dyn Fn(usize) + Sync),
) -> Result<bool, Error> {
    let bands = p.g.bands;
    let most = workers.clamp(1, MOST_THREADS);
    let slots = if most == 1 { RING_ALONE } else { RING }.min(bands);
    let mut ring = Vec::with_capacity(slots);
    while ring.len() < slots {
        match p.slot() {
            Ok(slot) => ring.push(slot),
            // (With three it goes on, only slower.)
            Err(_) if ring.len() >= 3 => break,
            Err(e) => return Err(e),
        }
    }
    // The lines of work in the order of the file; each AC scan after the one
    // before it of its component, the pixels after them all.
    let work = |line, after| Work { line, after, next: 0, busy: false };
    let mut lines: Vec<Work> = Vec::new();
    for (i, _) in p.scans.iter().enumerate().filter(|(_, s)| s.dc()) {
        lines.push(work(Line::Scan(i), Vec::new()));
    }
    let mut last = Vec::new();
    for c in 0..p.g.comps.len() {
        last.push(lines.len());
        let of_dc = |w: &Work| matches!(w.line, Line::Scan(k) if p.scans[k].dc() && p.scans[k].comps.iter().any(|&(i, _)| i == c));
        let after = (0..lines.len()).filter(|&k| of_dc(&lines[k])).collect();
        lines.push(work(Line::Begin(c), after));
    }
    for (i, s) in p.scans.iter().enumerate().filter(|(_, s)| !s.dc()) {
        let before = std::mem::replace(&mut last[s.comps[0].0], lines.len());
        lines.push(work(Line::Scan(i), vec![before]));
    }
    lines.push(work(Line::Pixels, last));
    let dc_left = p.scans.iter().filter(|s| s.dc() && s.high == 0).count();
    let shared = Shared {
        p,
        readers: p.readers(),
        dcs: p.dcs()?,
        ring,
        rows: out.chunks_mut(p.g.band_h * p.g.width * 3).map(|r| Mutex::new(Some(r))).collect(),
        scratches: Mutex::new(Vec::new()),
        state: Mutex::new(State { lines, top: 0, done: vec![false; bands], active: 1, dc_left, looked: false, ended: None }),
        changed: Condvar::new(),
        most,
        cancel,
        look,
        rows_done,
    };
    if most == 1 {
        shared.run(None, true);
    } else {
        dfv_core::api::pool_for(most).in_place_scope(|scope| shared.run(Some(scope), true));
    }
    let state = shared.state.into_inner().unwrap_or_else(|p| p.into_inner());
    state.ended.unwrap_or_else(|| Err(Error::internal("the scans of a JPEG stopped before their end")))
}
