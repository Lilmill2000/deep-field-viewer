//! Fax strips (PHASE6_DESIGN F3): libtiff's own, in every coding, against the
//! pictures they were made of (make_fax.py); and cut and changed ones.
//!
//! Run `.venv\Scripts\python.exe native\dfv_engine\tests\fixtures\make.py`
//! first; the tests fail if the folder is missing.

mod common;

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use common::{Json, Parser};
use dfv_engine::fax::{decode, Coding, Fax, Rows};

struct Strip {
    name: String,
    fax: Fax,
    data: Vec<u8>,
    /// The picture's rows, packed.
    rows: Vec<u8>,
}

fn strips() -> Vec<Strip> {
    let folder = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("target").join("fixtures");
    let file = |name| fs::read(folder.join(name)).unwrap_or_else(|e| panic!("{name}: {e} (run tests/fixtures/make.py first)"));
    let (index, data, rows) = (file("fax.json"), file("fax_strips.bin"), file("fax_rows.bin"));
    let num = |v: &Json| v.num().unwrap() as usize;
    let list = |v: &Json| match v {
        Json::List(l) => l.clone(),
        _ => panic!("no list"),
    };
    let mut strips = Vec::new();
    for picture in list(&Parser::parse(std::str::from_utf8(&index).unwrap())) {
        let (width, high, at) = (num(picture.at("width")), num(picture.at("rows")), num(picture.at("at")));
        for strip in list(picture.at("strips")) {
            let [compression, options, lsb, from, len] = list(&strip)[..].iter().map(num).collect::<Vec<_>>()[..] else { panic!("five numbers") };
            let fax = Fax::from_tiff(compression as u64, options as u64, width as u32, high as u32, lsb == 1).unwrap();
            strips.push(Strip {
                name: format!("{} {:?}", picture.at("name").str().unwrap(), fax),
                fax,
                data: data[from..from + len].to_vec(),
                rows: rows[at..at + high * fax.stride()].to_vec(),
            });
        }
    }
    strips
}

#[test]
fn libtiffs_strips_exactly() {
    let strips = strips();
    assert!(strips.len() > 3000, "{} strips", strips.len());
    for (i, s) in strips.iter().enumerate() {
        // (What was in `out` before makes no difference.)
        let mut out = vec![0xA5; s.rows.len()];
        assert_eq!(decode(&s.data, s.fax, &mut out).unwrap(), s.fax.rows, "{}", s.name);
        assert!(out == s.rows, "{}", s.name);
        // A stretch at a time, on into rows that aren't there.
        let stretch = [1, 7, 16][i % 3];
        let mut rows = Rows::new(&s.data, Fax { rows: s.fax.rows + 2, ..s.fax }).unwrap();
        let mut part = vec![0xA5; stretch * s.fax.stride()];
        for want in s.rows.chunks(part.len()) {
            assert_eq!(rows.read(&mut part).unwrap() as usize, want.len() / s.fax.stride(), "{}", s.name);
            assert!(part[..want.len()] == *want && part[want.len()..].iter().all(|&b| b == 0), "{}", s.name);
        }
        assert_eq!((rows.read(&mut part).unwrap(), rows.damaged()), (0, 0), "{}", s.name);
    }
}

/// The numbers of xorshift, the same at every run.
struct Dice(u64);

impl Dice {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

#[test]
fn cut_and_changed_strips() {
    let strips = strips();
    let mut dice = Dice(0x2026_1222);
    let codings = [(2, 0), (32771, 0), (3, 0), (3, 1), (3, 3), (4, 0), (4, 2)];
    let (mut slowest, mut whole, mut refused) = (Duration::ZERO, 0, 0);
    for i in 0..10_000 {
        let s = &strips[dice.below(strips.len())];
        let mut data = s.data.clone();
        let mut fax = s.fax;
        match i % 5 {
            0 => data.truncate(dice.below(data.len())),
            1 => {
                for _ in 0..1 + dice.below(20) {
                    let at = dice.below(data.len());
                    data[at] ^= 1 << dice.below(8);
                }
            }
            2 => {
                let (at, n) = (dice.below(data.len()), dice.below(40));
                data.drain(at..data.len().min(at + n));
            }
            // As another coding, of another width.
            3 => {
                let (compression, options) = codings[dice.below(codings.len())];
                let width = [1, 60_000, 1 + dice.below(30_000)][dice.below(3)] as u32;
                fax = Fax::from_tiff(compression, options, width, s.fax.rows, s.fax.lsb_first).unwrap();
            }
            // Nothing but noise, of few ones, of as many as zeros, of many.
            _ => {
                let kind = dice.below(4);
                for b in &mut data {
                    let (a, c) = (dice.below(256) as u8, dice.below(256) as u8);
                    *b = [a, a & c, a & c & dice.below(256) as u8, a | c][kind];
                }
            }
        }
        // (More rows than the strip has, so that its end is come to.)
        fax.rows += 300;
        let mut out = vec![0xA5; fax.rows as usize * fax.stride()];
        let mut time = || {
            let start = Instant::now();
            let got = decode(&data, fax, &mut out);
            (start.elapsed(), got)
        };
        let (mut took, got) = time();
        if took > Duration::from_millis(50) {
            // (Was it the strip, or a busy PC? A slow strip is slow each time.)
            took = (0..3).map(|_| time().0).min().unwrap().min(took);
        }
        slowest = slowest.max(took);
        let Ok(n) = got else {
            refused += 1;
            assert!(fax.uncompressed, "{}", s.name);
            continue;
        };
        whole += (n >= s.fax.rows) as usize;
        assert!(n <= fax.rows);
        let past = 0xFFu8 >> ((fax.width - 1) % 8 + 1).min(7);
        let past = if fax.width % 8 == 0 { 0 } else { past };
        for (y, line) in out.chunks(fax.stride()).enumerate() {
            assert_eq!(line[line.len() - 1] & past, 0, "past the width: {}", s.name);
            assert!(y <= n as usize || line.iter().all(|&b| b == 0), "past the last row: {}", s.name);
        }
        // The same in stretches.
        let mut rows = Rows::new(&data, fax).unwrap();
        let mut again = vec![0x5A; out.len()];
        let came: u32 = again.chunks_mut(fax.stride() * (1 + i % 50)).map(|part| rows.read(part).unwrap()).sum();
        assert!(came == n && again == out, "{}", s.name);
        assert!(rows.damaged() == 0 || matches!(fax.coding, Coding::G3 { .. }));
    }
    println!("slowest {slowest:?}; {whole} gave all their rows, {refused} refused");
    assert!(slowest < Duration::from_millis(200), "{slowest:?}");
    assert!(whole > 100 && refused > 0);
}

/// The time of a page of A4 at 600 dpi on this thread, the best of many: the
/// folder of `make_fax.py DIR` in DFV_FAX_PAGES.
#[test]
#[ignore = "a measurement, on pages that make_fax.py writes"]
fn page_times() {
    let folder = PathBuf::from(std::env::var("DFV_FAX_PAGES").expect("DFV_FAX_PAGES"));
    for name in ["text", "halftone", "noise", "blank"] {
        let want = fs::read(folder.join(format!("{name}.rows"))).unwrap();
        for (compression, options) in [(2u16, 0), (3, 0), (3, 1), (4, 0)] {
            let tiff = fs::read(folder.join(format!("{name}_{compression}_{options}.tif"))).unwrap();
            // (One strip, straight after the header: libtiff's own order.)
            let long = |at: usize| u32::from_le_bytes(tiff[at..at + 4].try_into().unwrap()) as usize;
            let ifd = long(4);
            let n = u16::from_le_bytes([tiff[ifd], tiff[ifd + 1]]) as usize;
            let value = |tag: u16| {
                let at = (0..n).map(|k| ifd + 2 + 12 * k).find(|&at| tiff[at..at + 2] == tag.to_le_bytes()).unwrap();
                if tiff[at + 2] == 3 { long(at + 8) & 0xFFFF } else { long(at + 8) }
            };
            let data = &tiff[value(273)..value(273) + value(279)];
            let fax = Fax::from_tiff(compression as u64, options, 4960, 7016, false).unwrap();
            let mut out = vec![0; want.len()];
            let mut best = Duration::MAX;
            let began = Instant::now();
            while began.elapsed() < Duration::from_millis(400) {
                let start = Instant::now();
                assert_eq!(decode(data, fax, &mut out).unwrap(), 7016);
                best = best.min(start.elapsed());
            }
            assert!(out == want, "{name} {compression}");
            println!("{name:9} compression {compression} options {options}: {:7.2} ms, {} bytes", best.as_secs_f64() * 1e3, data.len());
        }
    }
}
