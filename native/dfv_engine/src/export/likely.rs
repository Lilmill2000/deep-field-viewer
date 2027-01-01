//! Huffman tables for a big JPEG from pieces all over the file that it is made from
//! (`jpeg::spread`; PHASE6_DESIGN 7.3, P6-R5x), and how much larger than need be the new file is
//! likely to be with them. Where that is too much there are none.
//!
//! Two things make them wrong. One is chance: which pieces there are. How many blocks are plain
//! matters most (the mark at a block's end takes one bit or two), and how many MCUs the
//! picture has for its bytes is known, so the pieces are weighed until they have as many
//! (`weigh`). What is left is seen in how badly tables of one half of them suit the other.
//!
//! The other is how bright each piece is, and of what colour, which isn't known
//! (`spread::piece`): much detail is lost at black and at white, and in fine steps the rounding
//! of the colours is seen. So all is counted in several ways (`SCENES`), and the tables are those that
//! suit the worst of these best (`one_for_all`).

use std::sync::atomic::AtomicI32;
use std::sync::Mutex;

use dfv_core::api;

use super::jpeg::Stop;
use super::through::{lock, stopped, Tables};
use crate::error::Error;
use crate::jpeg::spread::{Piece, Spread, WAYS};
use crate::room::filled;

/// The pieces, the share of the file that is in them, and the most bytes of one.
const PIECES: usize = 128;
const SHARE: usize = 33;
const MOST: usize = 3072;

/// How much larger the file may be than with tables made from all of it, by what the pieces tell.
/// (1 % is what it may be. They can be wrong, in strong colours by up to 2.3 %: `through::WRONG` has the last word.)
const LARGER: f64 = 0.007;

/// How far the MCUs in all pieces may be from what the picture has for their bytes, once they are weighed. Fewer
/// pieces may be as many times further off: that is what chance does to them. (With this limit for
/// the first quarter too, one large photo in thirty was refused by chance, and read twice for it: P6-R5o.)
const OFF: f64 = 0.02;

/// What a table is made of: how often each symbol comes.
type Counts = [u64; 256];

/// How bright all pieces are taken to be: each of the `WAYS`; and each piece as it has the
/// least in it, and the most. (White paper with black print is held at both ends.)
const SCENES: usize = WAYS + 2;

/// What is in a piece: its symbols in each of the `WAYS`, for the four tables.
struct Seen {
    nth: usize,
    counts: Vec<u32>,
    mcus: usize,
    share: f64,
}

impl Seen {
    /// Those for table `t` in scene `scene`.
    fn of(&self, scene: usize, t: usize) -> &[u32] {
        let way = |w: usize| &self.counts[w * 1024..][..1024];
        // (Brightness by itself, and the colours.)
        let bits = |&w: &usize| way(w)[t / 2 * 512..][..512].iter().enumerate().map(|(k, &n)| u64::from(n) * (3 + (k as u64 & 15))).sum::<u64>();
        let w = match scene {
            WAYS => (0..WAYS).min_by_key(bits).unwrap_or(0),
            scene if scene > WAYS => (0..WAYS).max_by_key(bits).unwrap_or(0),
            way => way,
        };
        &way(w)[t * 256..][..256]
    }
}

/// The tables, or why the pieces don't tell enough for them (for `--trace`).
pub(super) fn tables(spread: &Spread, (hs, vs): (u32, u32), quant: &[u8; 128], threads: usize, cancel: &AtomicI32) -> Result<Result<Tables, String>, Stop> {
    let (all_bytes, all_mcus) = spread.size();
    let bytes = (all_bytes / SHARE / PIECES).clamp(64, MOST);
    let per_piece = all_mcus as f64 * bytes as f64 / all_bytes.max(1) as f64;
    let (seen, stop) = (Mutex::new(Vec::with_capacity(PIECES)), Mutex::new(None));
    let look = |nth: usize, piece: Piece| {
        let (mut counts, mut planes) = (filled::<u32>(WAYS * 1024)?, api::JpegPlanes::default());
        for (way, to) in counts.chunks_exact_mut(1024).enumerate() {
            let rgb = &piece.rgb[way.min(piece.rgb.len() - 1)];
            let mut found = [0u64; 1024];
            api::jpeg_count(&mut planes, rgb, piece.width as usize * 3, piece.width, piece.height, 3, hs, vs, quant, 1, &mut found, cancel).map_err(|e| {
                lock(&stop).get_or_insert(Stop::Core(e));
                Error::cancelled()
            })?;
            to.iter_mut().zip(found).for_each(|(to, n)| *to = n as u32);
        }
        lock(&seen).push(Seen { nth, counts, mcus: piece.mcus, share: piece.share });
        Ok(())
    };
    // Every fourth first: where they tell far too little, so do all, and to have asked cost little.
    let (first, others): (Vec<usize>, Vec<usize>) = (0..PIECES).partition(|k| k % 4 == 2);
    let mut asked = 0;
    for (which, most) in [(first, 3.0 * LARGER), (others, LARGER)] {
        let read = spread.pieces(&which, (PIECES, bytes, 8 * vs as usize), threads, cancel, &look);
        if let Some(stop) = lock(&stop).take() {
            return Err(stop);
        }
        read.map_err(stopped)?;
        asked += which.len();
        let mut seen = lock(&seen);
        // (Those that can't be read are all of one kind, as like as not. The last lies near the end.)
        if seen.len() * 25 < asked * 24 {
            return Ok(Err(format!("{} of {asked} could be read", seen.len())));
        }
        // (In the same order on any number of threads.)
        seen.sort_unstable_by_key(|one| one.nth);
        let (weights, off) = weigh(&seen, per_piece);
        if off.abs() > OFF * (PIECES / asked) as f64 {
            return Ok(Err(format!("the MCUs of {asked} are {:+.1} % off", 100.0 * off)));
        }
        let (larger, all) = judge(&seen, &weights);
        if larger > most {
            return Ok(Err(format!("{:.2} % larger by {asked}", 100.0 * larger)));
        }
        if asked == PIECES {
            return Ok(Ok(all));
        }
    }
    Ok(Err("none".into()))
}

/// How much each piece counts, for them to have `mcus` in each on the whole; and by what share of that they
/// are still off, where they are too far from it.
fn weigh(seen: &[Seen], mcus: f64) -> (Vec<f64>, f64) {
    // (e^(k * its MCUs), with the `k` for which it is so: that changes each as little as it can be.)
    let more = |one: &Seen, k: f64| (k * one.mcus as f64 / mcus).exp();
    // (By their bytes: with each taken for as long as was asked for, though its last MCU ends later, the MCUs of
    // an even photo were always 2 % too many, and it was a matter of chance whether that was too much: P6-R5o.)
    let mean = |k: f64| {
        let (some, all) = seen.iter().fold((0.0, 0.0), |(some, all), one| (some + more(one, k) * one.share * one.mcus as f64, all + more(one, k)));
        some / all / mcus
    };
    let (mut low, mut high) = (-1.5, 1.5);
    for _ in 0..30 {
        let k = (low + high) / 2.0;
        if mean(k) > 1.0 { high = k } else { low = k }
    }
    (seen.iter().map(|one| more(one, low) * one.share).collect(), mean(low) - 1.0)
}

/// The tables for these pieces, and how much larger they make the file, by all that is known.
fn judge(seen: &[Seen], weights: &[f64]) -> (f64, Tables) {
    let sum = |scene: usize, t: usize, which: &dyn Fn(usize) -> bool| {
        let mut all = [0.0f64; 256];
        for (_, (one, weight)) in seen.iter().zip(weights).enumerate().filter(|(i, _)| which(*i)) {
            all.iter_mut().zip(one.of(scene, t)).for_each(|(all, &n)| *all += f64::from(n) * weight);
        }
        all.map(|n| (16.0 * n).round() as u64)
    };
    let mut made = (Box::new([0u8; 4 * 272]), Vec::with_capacity(4));
    let (mut larger, mut all) = (0.0, 0.0);
    for t in 0..4 {
        let ac = t % 2 == 1;
        let scenes: [Counts; SCENES] = std::array::from_fn(|scene| sum(scene, t, &|_| true));
        let (table, used) = best_table(&one_for_all(&scenes), ac);
        // By how bright they are.
        let needs = |counts: &Counts| size(counts, &best_table(counts, ac).0);
        larger += scenes.iter().map(|counts| size(counts, &table) - needs(counts)).fold(0.0, f64::max);
        all += needs(&scenes[WAYS - 1]);
        // By chance: half as much as tables of one half are wrong for the other.
        let halves = [0, 1].map(|half| sum(WAYS - 1, t, &|i| i % 2 == half));
        let other = |a: usize| size(&halves[a], &best_table(&halves[1 - a], ac).0) - needs(&halves[a]);
        larger += (other(0) + other(1)) / 2.0;

        made.0[t * 272..][..272].copy_from_slice(&table);
        let mut dht = Vec::with_capacity(17 + used);
        dht.push((((t % 2) << 4) | (t / 2)) as u8);
        dht.extend_from_slice(&table[..16 + used]);
        made.1.push(dht);
    }
    (larger / f64::max(all, 1.0), made)
}

/// The counts whose table brings each of `scenes` as near to its own size as it can be, going by
/// where it fits worst. (By what the best codes take that there could be, as to make real ones takes too long.)
fn one_for_all(scenes: &[Counts; SCENES]) -> Counts {
    let own: [f64; SCENES] = std::array::from_fn(|s| bits(&scenes[s], &scenes[s]).max(1.0));
    let (mut share, mut best) = ([1.0; SCENES], (f64::MAX, scenes[0]));
    for _ in 0..12 {
        // (One that any of them has is never none.)
        let all: Counts = std::array::from_fn(|k| scenes.iter().zip(share).map(|(counts, share)| (counts[k] as f64 * share).ceil() as u64).sum());
        let larger: [f64; SCENES] = std::array::from_fn(|s| bits(&scenes[s], &all) / own[s] - 1.0);
        let worst = larger.iter().fold(0.0f64, |a, &b| a.max(b));
        if worst < best.0 {
            best = (worst, all);
        }
        if worst < LARGER / 8.0 {
            break;
        }
        for (share, larger) in share.iter_mut().zip(larger) {
            *share *= (100.0 * (larger - worst)).exp().max(0.25);
        }
    }
    best.1
}

/// The bits that symbols with these counts take, and what follows each of them, with the codes
/// that suit `others` best.
fn bits(counts: &Counts, others: &Counts) -> f64 {
    let of = others.iter().sum::<u64>() as f64;
    let some = counts.iter().zip(others).enumerate().filter(|(_, (&n, _))| n > 0);
    some.map(|(symbol, (&n, &other))| n as f64 * ((of / other as f64).log2() + (symbol & 15) as f64)).sum()
}

/// What all four kinds of symbols take with these tables.
pub(super) fn size_of_all(counts: &[u64; 1024], tables: &[u8; 4 * 272]) -> f64 {
    let (counts, tables) = (counts.as_chunks::<256>().0, tables.as_chunks::<272>().0);
    counts.iter().zip(tables).map(|(counts, table)| size(counts, table)).sum()
}

/// The same with the codes of `table`, which has one for each of them.
fn size(counts: &Counts, table: &[u8; 272]) -> f64 {
    let (mut all, mut k) = (0.0, 16);
    for len in 1..=16 {
        for &symbol in &table[k..k + table[len - 1] as usize] {
            all += counts[symbol as usize] as f64 * (len + (symbol as usize & 15)) as f64;
        }
        k += table[len - 1] as usize;
    }
    all
}

/// The best table for symbols with these counts whose codes are 16 bits long at most, as DHT holds
/// it, and how many symbols it has: all that may come. (JPEG's own way to shorten codes that are longer, which
/// `api::jpeg_optimal_table` goes, may cost a percent where many symbols are rare.)
fn best_table(counts: &Counts, ac: bool) -> ([u8; 272], usize) {
    let may = |s: usize| if ac { matches!(s & 15, 1..=10) || s == 0 || s == 0xF0 } else { s < 12 };
    let mut all: Vec<(u64, usize)> = (0..256).filter(|&s| counts[s] > 0 || may(s)).map(|s| (counts[s].max(1), s)).collect();
    // (The rarest of all, which has the longest code: it stands for the one of ones alone, which JPEG doesn't allow.)
    all.push((0, 256));
    all.sort_unstable();
    // "Package-merge" (Larmore and Hirschberg): what can be had for each length of code is every
    // symbol, and what was to be had for the length above it, two and two together.
    let n = all.len();
    let mut lists: Vec<Vec<(u64, bool)>> = Vec::with_capacity(16);
    lists.push(all.iter().map(|&(count, _)| (count, true)).collect());
    for i in 0..15 {
        let mut pairs = lists[i].chunks_exact(2).map(|two| two[0].0 + two[1].0).peekable();
        let mut next = Vec::with_capacity(2 * n);
        for &(count, _) in &all {
            next.extend(std::iter::from_fn(|| pairs.next_if(|&pair| pair < count)).map(|pair| (pair, false)));
            next.push((count, true));
        }
        next.extend(pairs.map(|pair| (pair, false)));
        lists.push(next);
    }
    // The cheapest 2n - 2 are taken: each time a symbol is among them, its code is a bit longer.
    let (mut take, mut lengths) = (2 * n - 2, vec![0usize; n]);
    for list in lists.iter().rev() {
        let symbols = list[..take].iter().filter(|(_, symbol)| *symbol).count();
        lengths[..symbols].iter_mut().for_each(|length| *length += 1);
        take = 2 * (take - symbols);
    }
    let mut table = [0u8; 272];
    for (i, (&length, &(_, symbol))) in lengths.iter().zip(&all).enumerate().skip(1) {
        table[length - 1] += 1;
        table[16 + n - 1 - i] = symbol as u8;
    }
    (table, n - 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As short as they can be, none of ones alone, none too long, and one for every symbol.
    #[test]
    fn a_table_is_the_best_there_can_be() {
        let kind = |f: &dyn Fn(usize) -> u64| -> Counts { std::array::from_fn(|s| f(s)) };
        let cancel = AtomicI32::new(0);
        for (what, counts) in [
            ("even", kind(&|s| 5000 * u64::from(s & 15 < 11 && s & 15 > 0))),
            ("steep", kind(&|s| 1u64.checked_shl(40 - (s as u32).min(40)).unwrap_or(0))),
            ("one alone", kind(&|s| u64::from(s == 1) << 50)),
            ("like a photo", kind(&|s| if s & 15 > 0 && s & 15 < 11 { 1_000_000 >> (2 * (s & 15) + (s >> 4)) } else { u64::from(s == 0) * 900_000 })),
            ("none", [0; 256]),
        ] {
            for ac in [false, true] {
                let counts: Counts = std::array::from_fn(|s| if ac || s < 12 { counts[s] } else { 0 });
                let (table, used) = best_table(&counts, ac);
                assert_eq!(table[..16].iter().map(|&n| n as usize).sum::<usize>(), used, "{what}");
                let taken: u32 = (1..=16).map(|len| u32::from(table[len - 1]) << (16 - len)).sum();
                assert!(taken < 1 << 16, "{what}: a code of ones alone, or too many");
                let mut symbols = table[16..16 + used].to_vec();
                symbols.sort_unstable();
                symbols.dedup();
                assert_eq!(symbols.len(), used, "{what}");
                assert!(symbols.len() >= if ac { 162 } else { 12 }, "{what}");
                let (theirs, _) = api::jpeg_optimal_table(&counts, if ac { 2 } else { 1 }, &cancel).ok().unwrap();
                // (Those that never come have a code too, which costs the others next to nothing.)
                assert!(size(&counts, &table) <= size(&counts, &theirs) * 1.0001 + 1.0, "{what}: {} and {}", size(&counts, &table), size(&counts, &theirs));
            }
        }
    }

    /// Pieces that have too few plain blocks by chance are weighed until they have as many as there are.
    #[test]
    fn pieces_are_weighed_by_what_is_known() {
        let seen: Vec<Seen> = [40, 40, 40, 40, 40, 900].iter().enumerate().map(|(nth, &mcus)| Seen { nth, counts: Vec::new(), mcus, share: 1.0 }).collect();
        for mcus in [120.0, 183.0, 300.0] {
            let (w, off) = weigh(&seen, mcus);
            assert!(off.abs() < 0.02, "{mcus}: {off}");
            let mean = seen.iter().zip(&w).map(|(one, w)| w * one.mcus as f64).sum::<f64>() / w.iter().sum::<f64>();
            assert!((mean / mcus - 1.0).abs() < 0.02, "{mcus}: {mean}");
        }
        assert!(weigh(&seen, 30.0).1 > 0.3 && weigh(&seen, 1000.0).1 < -0.3);

        // Where all are alike nothing can be weighed. 3072 bytes have 24.4 MCUs of 126, but each piece all of the 25th.
        let even: Vec<Seen> = (0..32).map(|nth| Seen { nth, counts: Vec::new(), mcus: 25, share: 3072.0 / (25.0 * 126.0) }).collect();
        let (_, off) = weigh(&even, 3072.0 / 126.0);
        assert!(off.abs() < 1e-9, "{off}");
    }
}
