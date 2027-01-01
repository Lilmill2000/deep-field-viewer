//! P6-N3a: the progressive JPEG decoder that reads all scans together,
//! `dfv_engine::jpeg::progressive`.
//!
//! - Files made here of coefficients drawn by dice, in scripts of every kind the
//!   standard allows (DC apart or together, any parts of the AC, one to three
//!   bits left for later scans, long runs of empty blocks, restart intervals,
//!   short and long codes): the pixels are those of zune's scan reader with the
//!   same stage two, or of zune alone where that doesn't take the layout.
//! - The first look comes once, before any row; rows are told in order.
//! - Copies damaged anywhere: refused, or the same pixels as before.
//! - A cancel ends it; what isn't progressive isn't taken.

use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Mutex;

use dfv_engine::jpeg::progressive::decode;
use dfv_engine::jpeg::two_stage::decode_progressive_looking;
use dfv_engine::jpeg::whole::decode_stored as zune_stored;
use dfv_engine::{Coarse, ErrorKind};

const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14, 21, 28, 35, 42, 49, 56,
    57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

struct Dice(u64);

impl Dice {
    fn next(&mut self) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 20) as usize & 0xFFFF_FFFF
    }
    /// Below `n`.
    fn of(&mut self, n: usize) -> usize {
        self.next() % n
    }
}

/// A Huffman table for all 256 symbols: `short` of them in `a` bits, the rest in `b`.
#[derive(Clone, Copy)]
struct Codes {
    short: usize,
    a: u32,
    b: u32,
}

impl Codes {
    fn code(&self, symbol: usize) -> (u32, u32) {
        // (The symbols in the order of their halves turned about: runs of 0 first.)
        let at = (symbol << 4 | symbol >> 4) & 0xFF;
        if at < self.short {
            (at as u32, self.a)
        } else {
            (((self.short as u32) << (self.b - self.a)) + (at - self.short) as u32, self.b)
        }
    }

    fn segment(&self, class_id: u8, dc: bool) -> Vec<u8> {
        let symbols: Vec<u8> = (0..=255u8).map(|at| at << 4 | at >> 4).collect();
        let (short, rest) = symbols.split_at(self.short);
        // (No DC has more than 15 bits; those symbols are left out, their codes unused.)
        let fits = |s: &&u8| !dc || **s <= 15;
        let mut out = vec![0xFF, 0xC4, 0, 0, class_id];
        let mut counts = [0u8; 16];
        if dc {
            // One code of 8 bits for each: `code` is not used for these.
            counts[7] = 16;
            out.extend(counts);
            out.extend(symbols.iter().filter(fits));
        } else {
            (counts[self.a as usize - 1], counts[self.b as usize - 1]) = (short.len() as u8, rest.len() as u8);
            out.extend(counts);
            out.extend(short);
            out.extend(rest);
        }
        let n = out.len() - 2;
        (out[2], out[3]) = ((n >> 8) as u8, n as u8);
        out
    }
}

/// Bits into bytes, stuffed.
#[derive(Default)]
struct Out {
    bytes: Vec<u8>,
    hold: u32,
    n: u32,
}

impl Out {
    fn put(&mut self, bits: u32, n: u32) {
        for i in (0..n).rev() {
            self.hold = self.hold << 1 | (bits >> i & 1);
            self.n += 1;
            if self.n == 8 {
                self.bytes.push(self.hold as u8);
                if self.hold as u8 == 0xFF {
                    self.bytes.push(0);
                }
                (self.hold, self.n) = (0, 0);
            }
        }
    }

    fn end(&mut self) {
        while self.n > 0 {
            self.put(1, 1);
        }
    }
}

fn size(v: i32) -> u32 {
    32 - v.unsigned_abs().leading_zeros()
}

/// A number's bits after its size.
fn bits(v: i32) -> u32 {
    if v < 0 { (v - 1) as u32 & ((1 << size(v)) - 1) } else { v as u32 }
}

/// What a scan's encoder goes by from block to block.
struct Scan<'a> {
    out: Out,
    codes: &'a Codes,
    first: usize,
    last: usize,
    high: u32,
    low: u32,
    preds: [i32; 3],
    empty: u32,
    /// The bits for the empty blocks' coefficients that were there before.
    held: Vec<u32>,
}

impl Scan<'_> {
    fn symbol(&mut self, s: usize) {
        let (code, n) = self.codes.code(s);
        self.out.put(code, n);
    }

    fn end_empty(&mut self) {
        if self.empty > 0 {
            let n = 31 - self.empty.leading_zeros();
            self.symbol((n as usize) << 4);
            self.out.put(self.empty & ((1 << n) - 1), n);
            self.empty = 0;
        }
        for b in std::mem::take(&mut self.held) {
            self.out.put(b, 1);
        }
    }

    fn dc(&mut self, c: usize, block: &[i16]) {
        let v = i32::from(block[0]) >> self.low;
        if self.high > 0 {
            return self.out.put(v as u32 & 1, 1);
        }
        let d = v - self.preds[c];
        self.preds[c] = v;
        // (The 16 symbols of `Codes::segment`: 0 to 15 in the order there, 8 bits each.)
        self.out.put(size(d), 8);
        self.out.put(bits(d), size(d));
    }

    fn ac(&mut self, block: &[i16]) {
        let at = |k: usize| {
            let v = i32::from(block[ZIGZAG[k]]);
            v.signum() * (v.abs() >> self.low)
        };
        let values: Vec<i32> = (self.first..=self.last).map(at).collect();
        let new = |v: i32| v != 0 && (self.high == 0 || v.abs() == 1);
        let end = values.iter().rposition(|&v| new(v)).map_or(0, |k| k + 1);
        let (mut run, mut held) = (0, Vec::new());
        for (k, &v) in values.iter().enumerate() {
            if v == 0 {
                run += 1;
                continue;
            }
            while run > 15 && k < end {
                self.end_empty();
                self.symbol(0xF0);
                held.drain(..).for_each(|b| self.out.put(b, 1));
                run -= 16;
            }
            if self.high > 0 && v.abs() > 1 {
                held.push(v.unsigned_abs() & 1);
                continue;
            }
            self.end_empty();
            self.symbol(run << 4 | size(v) as usize);
            self.out.put(bits(v), size(v));
            held.drain(..).for_each(|b| self.out.put(b, 1));
            run = 0;
        }
        if end < values.len() {
            self.empty += 1;
            self.held.extend(held);
            if self.empty == 0x7FFF {
                self.end_empty();
            }
        } else {
            assert!(held.is_empty());
        }
    }
}

struct Picture {
    w: usize,
    h: usize,
    sampling: Vec<(usize, usize)>,
    /// By component: its blocks across (padded), and their coefficients in natural order.
    blocks: Vec<(usize, Vec<i16>)>,
}

impl Picture {
    fn most(&self) -> (usize, usize) {
        (self.sampling.iter().map(|s| s.0).max().unwrap(), self.sampling.iter().map(|s| s.1).max().unwrap())
    }

    fn new(d: &mut Dice, w: usize, h: usize, sampling: &[(usize, usize)], busy: usize) -> Picture {
        let mut p = Picture { w, h, sampling: sampling.to_vec(), blocks: Vec::new() };
        let (hm, vm) = p.most();
        let (mx, my) = (w.div_ceil(8 * hm), h.div_ceil(8 * vm));
        for &(sh, sv) in sampling {
            let (across, down) = (mx * sh, my * sv);
            let mut all = vec![0i16; across * down * 64];
            let mut quiet = 0;
            for block in all.chunks_mut(64) {
                block[0] = d.of(1600) as i16 - 800;
                if quiet > 0 {
                    quiet -= 1;
                    continue;
                }
                if d.of(9) == 0 {
                    quiet = d.of(700);
                }
                for _ in 0..d.of(busy) {
                    let most = [2, 2, 5, 9, 40, 500][d.of(6)];
                    // (Mostly the low ones, at times the very last.)
                    let k = if d.of(4) == 0 { 1 + d.of(63) } else { 1 + d.of(20) };
                    block[ZIGZAG[k]] = (d.of(2 * most + 1) as i32 - most as i32) as i16;
                }
            }
            p.blocks.push((across, all));
        }
        p
    }

    /// The file, in scans by dice; `restart`: with intervals.
    fn file(&self, d: &mut Dice, codes: &Codes, restart: bool) -> Vec<u8> {
        let n = self.sampling.len();
        let mut f = vec![0xFF, 0xD8, 0xFF, 0xDB, 0, 67, 0];
        f.extend((0..64).map(|k| 1 + k as u8 / 8));
        f.extend([0xFF, 0xC2, 0, 8 + 3 * n as u8, 8, (self.h >> 8) as u8, self.h as u8, (self.w >> 8) as u8, self.w as u8, n as u8]);
        for (i, &(h, v)) in self.sampling.iter().enumerate() {
            f.extend([i as u8 + 1, (h << 4 | v) as u8, 0]);
        }
        f.extend(codes.segment(0x00, true));
        f.extend(codes.segment(0x10, false));
        // (components, first, last, high, low): the DC scans, and each component's own.
        type One = (Vec<usize>, usize, usize, u32, u32);
        let mut lines: Vec<Vec<One>> = Vec::new();
        let low = d.of(3) as u32;
        let groups: Vec<Vec<usize>> = if d.of(3) == 0 { (0..n).map(|c| vec![c]).collect() } else { vec![(0..n).collect()] };
        for g in &groups {
            f.extend(self.scan(d, codes, restart, &(g.clone(), 0, 0, 0, low)));
        }
        for g in &groups {
            lines.push((0..low).rev().map(|l| (g.clone(), 0, 0, l + 1, l)).collect());
        }
        for c in 0..n {
            let mut from = 1;
            while from < 64 {
                let to = if d.of(2) == 0 { 63 } else { from + d.of(64 - from) };
                let low = d.of(4) as u32;
                let mut line = vec![(vec![c], from, to, 0, low)];
                line.extend((0..low).rev().map(|l| (vec![c], from, to, l + 1, l)));
                lines.push(line);
                from = to + 1;
                if d.of(8) == 0 {
                    break; // the rest has no scan at all
                }
            }
        }
        // Each line in its order, the lines mixed.
        while !lines.is_empty() {
            let i = d.of(lines.len());
            if lines[i].is_empty() {
                lines.remove(i);
                continue;
            }
            let one = lines[i].remove(0);
            f.extend(self.scan(d, codes, restart, &one));
        }
        f.extend([0xFF, 0xD9]);
        f
    }

    fn scan(&self, d: &mut Dice, codes: &Codes, restart: bool, one: &(Vec<usize>, usize, usize, u32, u32)) -> Vec<u8> {
        let (comps, first, last, high, low) = one;
        let every = if restart && d.of(3) > 0 { [1, 2, 7, 100, 65535][d.of(5)] } else { 0 };
        let mut f = Vec::new();
        if restart {
            f.extend([0xFF, 0xDD, 0, 4, (every >> 8) as u8, every as u8]);
        }
        f.extend([0xFF, 0xDA, 0, 6 + 2 * comps.len() as u8, comps.len() as u8]);
        for &c in comps {
            f.extend([c as u8 + 1, 0]);
        }
        f.extend([*first as u8, *last as u8, (high << 4 | low) as u8]);
        let mut s =
            Scan { out: Out::default(), codes, first: *first, last: *last, high: *high, low: *low, preds: [0; 3], empty: 0, held: Vec::new() };
        let (hm, vm) = self.most();
        // The MCUs, each as (component, block).
        let mut mcus: Vec<Vec<(usize, usize)>> = Vec::new();
        if let [c] = comps[..] {
            let (h, v) = self.sampling[c];
            for y in 0..(self.h * v).div_ceil(8 * vm) {
                mcus.extend((0..(self.w * h).div_ceil(8 * hm)).map(|x| vec![(c, y * self.blocks[c].0 + x)]));
            }
        } else {
            for y in 0..self.h.div_ceil(8 * vm) {
                for x in 0..self.w.div_ceil(8 * hm) {
                    let of = |&c: &usize| {
                        let ((h, v), across) = (self.sampling[c], self.blocks[c].0);
                        (0..v).flat_map(move |i| (0..h).map(move |j| (c, (y * v + i) * across + x * h + j)))
                    };
                    mcus.push(comps.iter().flat_map(of).collect());
                }
            }
        }
        for (i, mcu) in mcus.iter().enumerate() {
            if every > 0 && i > 0 && i % every == 0 {
                s.end_empty();
                s.out.end();
                s.out.bytes.extend([0xFF, 0xD0 + (i / every - 1) as u8 % 8]);
                s.preds = [0; 3];
            }
            for &(c, b) in mcu {
                let block = &self.blocks[c].1[b * 64..b * 64 + 64];
                if *first == 0 { s.dc(c, block) } else { s.ac(block) }
            }
        }
        s.end_empty();
        s.out.end();
        f.extend(s.out.bytes);
        f
    }
}

const NEVER: AtomicI32 = AtomicI32::new(0);

/// The picture by the new decoder on `workers`, its look, and that all was told in order.
fn new(data: &[u8], w: usize, h: usize, workers: usize) -> Option<(Vec<u8>, Option<Coarse>)> {
    let mut out = vec![0u8; w * h * 3];
    let (looks, told) = (Mutex::new(Vec::new()), Mutex::new(vec![0]));
    let look = |c| {
        assert_eq!(told.lock().unwrap().len(), 1, "a row was told before the look");
        looks.lock().unwrap().push(c);
    };
    let rows = |upto: usize| {
        let mut told = told.lock().unwrap();
        assert!(upto > *told.last().unwrap() && upto <= h, "{upto} rows told after {told:?}");
        told.push(upto);
    };
    let taken = decode(data, w as u32, h as u32, &mut out, &NEVER, workers, &look, &rows).unwrap();
    assert!(!taken || *told.lock().unwrap().last().unwrap() == h, "not every row was told");
    let mut looks = looks.into_inner().unwrap();
    assert!(looks.len() <= 1);
    taken.then(|| (out, looks.pop()))
}

/// The picture as it was read before, and its look (none where zune draws alone).
fn old(data: &[u8], w: usize, h: usize) -> Option<(Vec<u8>, Option<Coarse>)> {
    let mut out = vec![0u8; w * h * 3];
    let look = Mutex::new(None);
    if decode_progressive_looking(data, w as u32, h as u32, &mut out, &NEVER, 1, &|c| *look.lock().unwrap() = Some(c)).ok()? {
        return Some((out, look.into_inner().unwrap()));
    }
    zune_stored(data).ok().map(|(_, _, px)| (px, None))
}

/// Pictures of every layout, made by dice.
fn pictures(rounds: usize, mut each: impl FnMut(&mut Dice, usize, usize, Vec<u8>, &str)) {
    let mut d = Dice(0x9E37_79B9_7F4A_7C15);
    let layouts: [&[(usize, usize)]; 6] =
        [&[(1, 1)], &[(1, 1); 3], &[(2, 1), (1, 1), (1, 1)], &[(2, 2), (1, 1), (1, 1)], &[(1, 2), (1, 1), (1, 1)], &[(2, 2)]];
    let codes = [Codes { short: 128, a: 8, b: 9 }, Codes { short: 60, a: 8, b: 12 }, Codes { short: 14, a: 4, b: 16 }];
    for round in 0..rounds {
        let layout = layouts[round % 6];
        let (w, h) = [(1, 1), (17, 5), (200, 131), (97, 260), (640, 90), (33, 700)][d.of(6)];
        let busy = [2, 12, 64, 250][d.of(4)];
        let (c, restart) = (codes[round / 6 % 3], d.of(2) == 0);
        let p = Picture::new(&mut d, w, h, layout, busy);
        let file = p.file(&mut d, &c, restart);
        each(&mut d, w, h, file, &format!("round {round}: {w} x {h}, {layout:?}, busy {busy}, restart {restart}"));
    }
}

fn rounds(usual: usize) -> usize {
    std::env::var("DFV_ROUNDS").ok().and_then(|n| n.parse().ok()).unwrap_or(1) * usual
}

#[test]
fn every_script_gives_the_pixels_of_one_scan_after_the_other() {
    pictures(rounds(150), |_, w, h, file, what| {
        let (px, look) = old(&file, w, h).unwrap_or_else(|| panic!("{what}: not a picture"));
        for workers in [1, 2, 8] {
            let (got, seen) = new(&file, w, h, workers).unwrap_or_else(|| panic!("{what}: not taken with {workers} workers"));
            assert!(got == px, "{what}: other pixels with {workers} workers");
            assert!(look.is_none() || seen == look, "{what}: another look with {workers} workers");
        }
    });
}

#[test]
fn a_damaged_copy_is_refused_or_read_as_before() {
    let (mut taken, mut refused) = (0, 0);
    pictures(rounds(60), |d, w, h, file, what| {
        for turn in 0..12 {
            let mut bad = file.clone();
            match turn % 4 {
                0 => bad.truncate(2 + d.of(file.len() - 2)),
                1 => {
                    let at = d.of(bad.len());
                    bad.remove(at);
                }
                2 => {
                    let at = d.of(bad.len());
                    bad[at] = d.next() as u8;
                }
                _ => {
                    let at = d.of(bad.len());
                    bad[at] ^= 1 << d.of(8);
                }
            }
            let workers = 1 + turn % 3;
            // (Its size may be another now: not this picture's.)
            let Some((got, seen)) = new(&bad, w, h, workers) else {
                refused += 1;
                continue;
            };
            taken += 1;
            let (px, look) = old(&bad, w, h).unwrap_or_else(|| panic!("{what}: a damaged copy zune refuses was taken"));
            assert!(got == px && (look.is_none() || seen == look), "{what}: copy {turn} differs with {workers} workers");
        }
    });
    println!("{taken} taken, {refused} refused");
    assert!(taken > rounds(60) && refused > rounds(60), "{taken} taken, {refused} refused");
}

#[test]
fn a_cancel_ends_it_and_others_are_left() {
    let mut files = Vec::new();
    pictures(6, |_, w, h, file, _| files.push((w, h, file)));
    let (w, h, file) = &files[3];
    let mut out = vec![0u8; w * h * 3];
    for workers in [1, 8] {
        let cancel = AtomicI32::new(1);
        let e = decode(file, *w as u32, *h as u32, &mut out, &cancel, workers, &|_| panic!("a look"), &|_| panic!("a row")).err().unwrap();
        assert_eq!(e.kind, ErrorKind::Cancelled);
        // From inside: the look cancels it.
        let cancel = AtomicI32::new(0);
        let r = decode(file, *w as u32, *h as u32, &mut out, &cancel, workers, &|_| cancel.store(1, Ordering::Relaxed), &|_| {});
        assert!(matches!(r, Ok(true)) || r.is_err_and(|e| e.kind == ErrorKind::Cancelled));
        // Another size, and what isn't a JPEG.
        assert!(!decode(file, *w as u32 + 1, *h as u32, &mut out, &NEVER, workers, &|_| {}, &|_| {}).unwrap());
        assert!(!decode(b"\xff\xd8\xff\xe0 no", 1, 1, &mut [0; 3], &NEVER, workers, &|_| {}, &|_| {}).unwrap());
    }
}
