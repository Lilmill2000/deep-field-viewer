//! JPEG strips: the AVX2 arithmetic is the plain arithmetic, tables are
//! prefix codes, a strip never runs past its buffer, and bad arguments are
//! refused. (That the bytes are libjpeg-turbo's is checked from Python, in
//! tests/test_native_jpeg.py, where libjpeg-turbo is at hand.)

use super::dct::{Quant, ZIGZAG};
use super::lanes::PLAIN;
use super::entropy::{code_block, optimal_table, write_kept, Codes, Counter, Sink, Writer};
use super::*;
use crate::cpu;
use crate::guarded::Guarded;
use crate::{ERR_ARGS, ERR_DATA, NO_ROOM, OK};

/// A small deterministic generator, so the tests need no crates.
struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> u8 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 56) as u8
    }
}

fn quality_table(q: u8) -> [u8; 64] {
    let mut t = [0u8; 64];
    for (i, v) in t.iter_mut().enumerate() {
        *v = (1 + (i as u32 * q as u32) % 255) as u8;
    }
    t
}

/// Noise, flat patches, hard edges and gradients, `bands` bytes a pixel.
fn picture(w: usize, h: usize, bands: usize, seed: u64) -> Vec<u8> {
    let mut rng = Lcg(seed);
    let mut px = vec![0u8; w * h * bands];
    for y in 0..h {
        for x in 0..w {
            for c in 0..bands {
                px[(y * w + x) * bands + c] = match (x / 9 + y / 7 + seed as usize) % 4 {
                    0 => rng.next(),
                    1 => 255 * ((x + y) as u8 & 1),
                    2 => 200 - 60 * c as u8,
                    _ => (x * 5 + y * 3 + c * 40) as u8,
                };
            }
        }
    }
    px
}

/// The tables libjpeg would make for this strip, through the exports.
fn tables_for(px: &[u8], w: usize, h: usize, bands: i32, hs: i32, vs: i32, quant: &[u8; 128], restart: i32) -> [u8; 4 * 272] {
    let mut freq = [0u64; 1024];
    let code = unsafe {
        dfv_jpeg_count(px.as_ptr(), (w * bands as usize) as isize, w as i32, h as i32, bands, hs, vs, quant.as_ptr(), restart, freq.as_mut_ptr())
    };
    assert_eq!(code, OK);
    let mut tables = [0u8; 4 * 272];
    for t in 0..4 {
        let mut used = -1;
        let code = unsafe { dfv_jpeg_optimal_table(freq.as_ptr().add(t * 256), 0, tables.as_mut_ptr().add(t * 272), &mut used) };
        assert_eq!(code, OK);
        assert!(used >= 0);
    }
    tables
}

fn quant_pair(q: u8) -> [u8; 128] {
    let mut quant = [0u8; 128];
    quant[..64].copy_from_slice(&quality_table(q));
    quant[64..].copy_from_slice(&quality_table(q.wrapping_mul(3).max(1)));
    quant
}

/// The steps of every level this CPU has.
fn all_steps() -> Vec<(cpu::Level, &'static Steps)> {
    cpu::available().into_iter().map(|level| (level, steps(level))).collect()
}

#[test]
fn blocks_match_the_plain_ones() {
    let mut rng = Lcg(7);
    const ROW: usize = 5 * 8;
    for round in 0..4000 {
        let mut px = [0u8; 8 * ROW];
        for (i, v) in px.iter_mut().enumerate() {
            let (x, y) = (i % ROW, i / ROW);
            // noise, the extremes, flat, faint, and what a single wave drives furthest
            *v = match round % 6 {
                0 => rng.next(),
                1 => 255 * (rng.next() & 1),
                2 => (round / 6) as u8,
                3 => rng.next() / 8,
                4 => 255 * ((x / (1 + round % 5) + y / (1 + round % 7)) & 1) as u8,
                _ => {
                    let (u, v) = (round / 6 % 8, round / 48 % 8);
                    let wave = |at: usize, of: usize| ((2 * (at % 8) + 1) as f64 * of as f64 * std::f64::consts::PI / 16.0).cos();
                    if (wave(x, u) * wave(y, v) > 0.0) == (round / 384 % 2 == 0) { 255 } else { 0 }
                }
            };
        }
        let q = Quant::new(&if round % 3 == 0 { [1; 64] } else { quality_table((round % 250) as u8 + 1) });
        for n in [1usize, 2, 5] {
            let (mut want, mut bits) = ([[0i16; 64]; 6], [0u64; 6]);
            unsafe { (PLAIN.blocks)(px.as_ptr(), ROW, n, &q, want.as_mut_ptr(), bits.as_mut_ptr()) };
            if cfg!(target_arch = "aarch64") {
                // (There they are asked for in zigzag order, from the top bit down.)
                for bits in &mut bits {
                    *bits = (0..64).fold(0, |m, k| m | (*bits >> ZIGZAG[k] & 1) << (63 - k));
                }
            }
            for (level, with) in all_steps() {
                let (mut got, mut used) = ([[0i16; 64]; 6], [0u64; 6]);
                unsafe { (with.blocks)(px.as_ptr(), ROW, n, &q, got.as_mut_ptr(), used.as_mut_ptr()) };
                assert!(want == got && bits == used, "round {round}, {n} blocks, {level:?}");
            }
        }
    }
}

#[test]
fn quantiser_divides_exactly() {
    for q in 1..=255u32 {
        let quant = Quant::new(&[q as u8; 64]);
        let d = q * 8;
        for x in 0..(1u32 << 15) - d / 2 {
            let high = |a: u32, b: u16| (a * b as u32) >> 16;
            let fast = high(high(x + quant.half[0] as u32, quant.mult[0]), quant.scale[0]);
            assert_eq!(fast, (x + d / 2) / d, "q {q} x {x}");
            if x + d / 2 < 1 << 14 {
                let fast = (x as i32 + quant.half15[0] as i32) * quant.mult15[0] as i32 >> 15 >> -quant.shift15[0];
                assert_eq!(fast as u32, (x + d / 2) / d, "q {q} x {x}, for Arm");
            }
        }
    }
}

#[test]
fn colours_match_the_plain_ones() {
    let mut rng = Lcg(11);
    // Noise, and every primary and grey: the corners of the cube.
    let corners: Vec<u8> = (0..8u8).flat_map(|c| [255 * (c & 1), 255 * (c >> 1 & 1), 255 * (c >> 2)]).collect();
    let mut rows: Vec<Vec<u8>> = [1usize, 7, 8, 9, 15, 16, 17, 18, 31, 34, 100, 257].map(|n| (0..n * 3).map(|_| rng.next()).collect()).to_vec();
    rows.extend([corners.repeat(1), corners.repeat(5)]);
    for rgb in rows {
        let n = rgb.len() / 3;
        let made = |with: &Steps| {
            let mut to = [vec![0u8; n], vec![0u8; n], vec![0u8; n]];
            let [y, cb, cr] = &mut to;
            unsafe { (with.convert)(&rgb, y, cb, cr) };
            to
        };
        for (level, with) in all_steps() {
            assert!(made(&PLAIN) == made(with), "{n} pixels, {level:?}");
        }
    }
    for n in [1usize, 7, 8, 9, 16, 17, 40, 129] {
        let mut row = || (0..2 * n).map(|_| rng.next()).collect::<Vec<u8>>();
        let (a, b) = (row(), row());
        for b in [None, Some(&b[..])] {
            let made = |with: &Steps| {
                let mut out = vec![0u8; n];
                unsafe { (with.shrink)(&a, b, &mut out) };
                out
            };
            for (level, with) in all_steps() {
                assert_eq!(made(&PLAIN), made(with), "{n} samples of {}, {level:?}", if b.is_some() { "two rows" } else { "a row" });
            }
        }
    }
}

#[test]
fn optimal_tables_are_valid_prefix_codes() {
    let mut rng = Lcg(3);
    for round in 0..300 {
        let mut freq = [0u64; 256];
        for f in freq.iter_mut() {
            let r = rng.next() as u64;
            *f = match round % 4 {
                0 => r,
                1 => if r < 200 { 0 } else { 1u64 << (r % 40) }, // wildly lopsided
                2 => (r % 3 == 0) as u64,
                _ => if r < 128 { 0 } else { u64::MAX - r }, // counts that would overflow a sum
            };
        }
        for ensure in 0..3 {
            let mut table = [0u8; 272];
            let used = optimal_table(&freq, ensure, &mut table);
            assert_eq!(table[..16].iter().map(|&n| n as usize).sum::<usize>(), used);
            // Kraft: the codes fit, with the all-ones code of the longest length left over.
            let kraft: u64 = (0..16).map(|i| (table[i] as u64) << (15 - i)).sum();
            assert!(kraft < 1 << 16, "round {round}");
            let codes = Codes::new(&table).expect("a usable table");
            for s in 0..256 {
                if freq[s] > 0 {
                    assert!(codes.size(s) > 0, "symbol {s} has no code");
                }
            }
            if ensure == 2 {
                assert!(codes.size(0x00) > 0 && codes.size(0xF0) > 0 && codes.size(0xFA) > 0);
            }
        }
    }
    // Nothing counted at all: an empty table, not a crash.
    let mut table = [7u8; 272];
    assert_eq!(optimal_table(&[0; 256], 0, &mut table), 0);
    assert_eq!(table, [0u8; 272]);
    // One symbol: one code of one bit.
    let mut one = [0u64; 256];
    one[5] = 9;
    assert_eq!(optimal_table(&one, 0, &mut table), 1);
    assert_eq!((table[0], table[16]), (1, 5));
}

/// The whole encoder at every level this CPU has, the plain one included:
/// same counts, same bytes, for every shape, odd sizes and restart spacing.
#[test]
fn every_cpu_level_writes_the_same_strip() {
    let levels = cpu::available();
    for (n, &(w, h)) in [(1usize, 1usize), (7, 3), (8, 8), (17, 16), (53, 41), (130, 67)].iter().enumerate() {
        for (bands, hs, vs) in [(1usize, 1usize, 1usize), (3, 1, 1), (3, 2, 1), (3, 2, 2)] {
            let px = picture(w, h, bands, n as u64 + 1);
            let quant = quant_pair(n as u8 * 40 + 1);
            let quants = [Quant::new(&quant[..64]), Quant::new(&quant[64..])];
            for restart in [0usize, 1, 2] {
                let strip = Strip { pixels: px.as_ptr(), stride: (w * bands) as isize, width: w, rows: h, bands, hs, vs, restart_rows: restart, first_marker: 5 };
                let tables = tables_for(&px, w, h, bands as i32, hs as i32, vs as i32, &quant, restart as i32);
                let codes = [
                    Codes::new(&tables[..272]).unwrap(),
                    Codes::new(&tables[272..544]).unwrap(),
                    Codes::new(&tables[544..816]).unwrap(),
                    Codes::new(&tables[816..]).unwrap(),
                ];
                let mut first: Option<(Vec<u64>, Vec<u8>)> = None;
                for &level in &levels {
                    let mut freq = [0u64; 1024];
                    assert!(unsafe { run(&strip, &mut Planes::default(), &quants, &mut Counter::new(&mut freq), level) }.unwrap());
                    let mut out = vec![0u8; w.next_multiple_of(16) * h.next_multiple_of(16) * bands * 7 + 4096];
                    let mut writer = unsafe { Writer::new(&codes, out.as_mut_ptr(), out.len()) };
                    assert!(unsafe { run(&strip, &mut Planes::default(), &quants, &mut writer, level) }.unwrap());
                    out.truncate(writer.written());
                    let (mut kept, mut counts) = (Vec::new(), [0u64; 1024]);
                    assert!(unsafe { run(&strip, &mut Planes::default(), &quants, &mut Keeper::new(&mut counts, &mut kept, &|_| true), level) }.unwrap());
                    assert!(counts == freq);
                    // Where it may not ask for more it has the counts all the same, and keeps nothing.
                    for may in [0, 1] {
                        let (mut none, mut counts, asked) = (Vec::with_capacity(9), Box::new([0u64; 1024]), std::cell::Cell::new(0));
                        let ask = |_| asked.replace(asked.get() + 1) < may;
                        let whole = unsafe {
                            count_keeping(&mut Planes::default(), px.as_ptr(), strip.stride, w as i32, h as i32, bands as i32, hs as i32, vs as i32, quant.as_ptr(), restart as i32, &mut counts, &mut none, &ask)
                        };
                        let whole = whole.ok().unwrap();
                        assert!(counts[..] == freq[..] && (whole || none.capacity() == 0) && (may > 0 || !whole));
                    }
                    let mut again = Vec::with_capacity(out.len() + 4096);
                    assert!(write_strip(&kept, &codes, 5, &mut again).ok().unwrap());
                    assert!(again == out, "kept and written: {w} x {h}, {bands} bands {hs} x {vs}, restart {restart}, {level:?}");
                    // In less room than it takes it says so.
                    let mut small = Vec::with_capacity(out.len().min(700));
                    assert!(!write_strip(&kept, &codes, 5, &mut small).ok().unwrap() && small.is_empty() || small == out);
                    let got = (freq.to_vec(), out);
                    match &first {
                        None => first = Some(got),
                        Some(want) => assert!(*want == got, "{w} x {h}, {bands} bands {hs} x {vs}, restart {restart}, {level:?}"),
                    }
                }
                // Restart markers: one after every `restart` MCU rows but the last, numbered on from 5.
                let (_, out) = first.unwrap();
                let marks: Vec<u8> = out.windows(2).filter(|p| p[0] == 0xFF && (0xD0..=0xD7).contains(&p[1])).map(|p| p[1] - 0xD0).collect();
                let mcu_rows = h.div_ceil(8 * vs);
                let want = if restart == 0 { 0 } else { (mcu_rows - 1) / restart };
                assert_eq!(marks.len(), want);
                assert!(marks.iter().enumerate().all(|(i, &m)| m as usize == (5 + i) % 8));
            }
        }
    }
}

#[test]
fn a_strip_fits_the_promised_buffer_and_never_overruns() {
    let (w, h) = (53usize, 41usize);
    let mut rng = Lcg(5);
    let px: Vec<u8> = (0..w * h * 3).map(|_| rng.next()).collect();
    let quant = [1u8; 128];
    for (hs, vs) in [(1i32, 1i32), (2, 1), (2, 2)] {
        let tables = tables_for(&px, w, h, 3, hs, vs, &quant, 1);
        let strip = |out: &mut [u8], cap: usize, written: &mut usize| unsafe {
            dfv_jpeg_strip(px.as_ptr(), (w * 3) as isize, w as i32, h as i32, 3, hs, vs, quant.as_ptr(), tables.as_ptr(), 1, 0, out.as_mut_ptr(), cap, written)
        };
        let mut out = vec![0u8; w.next_multiple_of(16) * h.next_multiple_of(16) * 3 * 7 + 4096];
        let mut n = 0usize;
        let cap = out.len();
        assert_eq!(strip(&mut out, cap, &mut n), OK);
        assert!(n > 0 && n <= out.len());
        // Too small a buffer is reported, not overrun: bytes past the stated size stay as they were.
        for cap in [0usize, 1, 63, 64, 600, n / 2, n - 1, n, n + 100] {
            let mut small = vec![0xA5u8; cap + 4096];
            let mut got = 99usize;
            let code = strip(&mut small, cap, &mut got);
            assert!(small[cap..].iter().all(|&b| b == 0xA5), "cap {cap}: wrote past the end");
            if code == OK {
                assert_eq!(got, n);
                assert_eq!(small[..n], out[..n]);
            } else {
                assert_eq!((code, got), (NO_ROOM, 0), "cap {cap}");
            }
        }
        // With all the room it needs and a little spare, it does not ask for more.
        let mut roomy = vec![0u8; n + 6 * 68 * 8 + 32];
        let cap = roomy.len();
        assert_eq!(strip(&mut roomy, cap, &mut n), OK);
    }
}

#[test]
fn bad_arguments_are_refused() {
    let px = picture(16, 16, 3, 1);
    let quant = [3u8; 128];
    let tables = tables_for(&px, 16, 16, 3, 1, 1, &quant, 0);
    let mut out = vec![0u8; 1 << 16];
    let mut n = 0usize;
    let mut freq = [0u64; 1024];
    let (p, q, t, o) = (px.as_ptr(), quant.as_ptr(), tables.as_ptr(), out.as_mut_ptr());
    let null = std::ptr::null();
    unsafe {
        assert_eq!(dfv_jpeg_strip(p, 48, 16, 16, 3, 1, 1, q, t, 0, 0, o, 1 << 16, &mut n), OK);
        // shapes that do not exist
        for (bands, hs, vs) in [(2, 1, 1), (1, 2, 1), (1, 2, 2), (3, 1, 2), (3, 4, 1), (3, 0, 0), (0, 1, 1), (4, 1, 1), (-3, 1, 1)] {
            assert_eq!(dfv_jpeg_strip(p, 48, 16, 16, bands, hs, vs, q, t, 0, 0, o, 1 << 16, &mut n), ERR_ARGS);
            assert_eq!(dfv_jpeg_count(p, 48, 16, 16, bands, hs, vs, q, 0, freq.as_mut_ptr()), ERR_ARGS);
        }
        // sizes, row distance, NULLs
        assert_eq!(dfv_jpeg_strip(p, 48, 0, 16, 3, 1, 1, q, t, 0, 0, o, 1 << 16, &mut n), ERR_ARGS);
        assert_eq!(dfv_jpeg_strip(p, 48, 16, -1, 3, 1, 1, q, t, 0, 0, o, 1 << 16, &mut n), ERR_ARGS);
        assert_eq!(dfv_jpeg_strip(p, 48, 65501, 1, 1, 1, 1, q, t, 0, 0, o, 1 << 16, &mut n), ERR_ARGS);
        assert_eq!(dfv_jpeg_strip(p, 47, 16, 16, 3, 1, 1, q, t, 0, 0, o, 1 << 16, &mut n), ERR_ARGS);
        assert_eq!(dfv_jpeg_strip(p, -48, 16, 16, 3, 1, 1, q, t, 0, 0, o, 1 << 16, &mut n), ERR_ARGS);
        assert_eq!(dfv_jpeg_strip(null, 48, 16, 16, 3, 1, 1, q, t, 0, 0, o, 1 << 16, &mut n), ERR_ARGS);
        assert_eq!(dfv_jpeg_strip(p, 48, 16, 16, 3, 1, 1, null, t, 0, 0, o, 1 << 16, &mut n), ERR_ARGS);
        assert_eq!(dfv_jpeg_strip(p, 48, 16, 16, 3, 1, 1, q, null, 0, 0, o, 1 << 16, &mut n), ERR_ARGS);
        assert_eq!(dfv_jpeg_strip(p, 48, 16, 16, 3, 1, 1, q, t, 0, 0, std::ptr::null_mut(), 1 << 16, &mut n), ERR_ARGS);
        assert_eq!(dfv_jpeg_strip(p, 48, 16, 16, 3, 1, 1, q, t, 0, 0, o, 1 << 16, std::ptr::null_mut()), ERR_ARGS);
        assert_eq!(dfv_jpeg_strip(p, 48, 16, 16, 3, 1, 1, q, t, -1, 0, o, 1 << 16, &mut n), ERR_ARGS);
        assert_eq!(dfv_jpeg_strip(p, 48, 16, 16, 3, 1, 1, q, t, 0, -1, o, 1 << 16, &mut n), ERR_ARGS);
        assert_eq!(dfv_jpeg_count(p, 48, 16, 16, 3, 1, 1, q, 0, std::ptr::null_mut()), ERR_ARGS);
        assert_eq!(dfv_jpeg_count(p, 48, 16, 16, 3, 1, 1, q, 0, (freq.as_mut_ptr() as *mut u8).add(1) as *mut u64), ERR_ARGS);
        // a Huffman table that is no prefix code: three codes of one bit
        let mut bad = tables;
        bad[272] = 3;
        assert_eq!(dfv_jpeg_strip(p, 48, 16, 16, 3, 1, 1, q, bad.as_ptr(), 0, 0, o, 1 << 16, &mut n), ERR_ARGS);
        // tables with no code for what the strip holds: refused, and nothing reported as written
        let empty = [0u8; 4 * 272];
        n = 77;
        assert_eq!(dfv_jpeg_strip(p, 48, 16, 16, 3, 1, 1, q, empty.as_ptr(), 0, 0, o, 1 << 16, &mut n), ERR_DATA);
        assert_eq!(n, 0);
        // the table builder
        let counts = [1u64; 256];
        let mut table = [0u8; 272];
        let mut used = 0;
        assert_eq!(dfv_jpeg_optimal_table(counts.as_ptr(), 0, table.as_mut_ptr(), &mut used), OK);
        assert_eq!(used, 256);
        assert_eq!(dfv_jpeg_optimal_table(std::ptr::null(), 0, table.as_mut_ptr(), &mut used), ERR_ARGS);
        assert_eq!(dfv_jpeg_optimal_table(counts.as_ptr(), 0, std::ptr::null_mut(), &mut used), ERR_ARGS);
        assert_eq!(dfv_jpeg_optimal_table(counts.as_ptr(), 0, table.as_mut_ptr(), std::ptr::null_mut()), ERR_ARGS);
        assert_eq!(dfv_jpeg_optimal_table(counts.as_ptr(), 3, table.as_mut_ptr(), &mut used), ERR_ARGS);
    }
}

/// A row distance bigger than the row, as a crop of a wider picture has.
#[test]
fn rows_far_apart_give_the_same_bytes() {
    let (w, h) = (37usize, 29usize);
    let px = picture(w, h, 3, 9);
    let pitch = w * 3 + 13;
    let mut wide = vec![0x5Au8; pitch * h];
    for y in 0..h {
        wide[y * pitch..y * pitch + w * 3].copy_from_slice(&px[y * w * 3..(y + 1) * w * 3]);
    }
    let quant = quant_pair(77);
    let tables = tables_for(&px, w, h, 3, 2, 2, &quant, 1);
    let mut a = vec![0u8; 1 << 16];
    let mut b = vec![0u8; 1 << 16];
    let (mut na, mut nb) = (0usize, 0usize);
    unsafe {
        assert_eq!(dfv_jpeg_strip(px.as_ptr(), (w * 3) as isize, w as i32, h as i32, 3, 2, 2, quant.as_ptr(), tables.as_ptr(), 1, 0, a.as_mut_ptr(), a.len(), &mut na), OK);
        assert_eq!(dfv_jpeg_strip(wide.as_ptr(), pitch as isize, w as i32, h as i32, 3, 2, 2, quant.as_ptr(), tables.as_ptr(), 1, 0, b.as_mut_ptr(), b.len(), &mut nb), OK);
    }
    assert_eq!(a[..na], b[..nb]);
}

/// Tables are checked against what the strip needs, not for completeness: a
/// table made for one picture is refused for a picture that needs a symbol
/// it lacks (before, the strip was written without that symbol's bits, and
/// decoded to a wrong picture without a complaint), and taken for every
/// picture it covers.
#[test]
fn tables_that_lack_a_needed_code_are_refused() {
    let _steady = cpu::LIMIT_LOCK.read().unwrap_or_else(|e| e.into_inner());
    let quant = quant_pair(90);
    let (w, h) = (64usize, 48usize);
    let busy = picture(w, h, 3, 5);
    let flat = vec![128u8; w * h * 3];
    let mut out = vec![0u8; w * h * 3 * 7 + 4096];
    let strip = |px: &[u8], bands: i32, tables: &[u8; 4 * 272], out: &mut [u8]| unsafe {
        let mut n = 99usize;
        let code = dfv_jpeg_strip(px.as_ptr(), (w as i32 * bands) as isize, w as i32, h as i32, bands, 1, 1, quant.as_ptr(),
                                  tables.as_ptr(), 0, 0, out.as_mut_ptr(), out.len(), &mut n);
        (code, n)
    };
    // Tables that suit the flat picture: one DC symbol and the end mark.
    let for_flat = tables_for(&flat, w, h, 3, 1, 1, &quant, 0);
    let for_busy = tables_for(&busy, w, h, 3, 1, 1, &quant, 0);
    let (code, n) = strip(&flat, 3, &for_flat, &mut out);
    assert_eq!(code, OK);
    assert!(n > 0);
    let (code, n) = strip(&busy, 3, &for_flat, &mut out);
    assert_eq!((code, n), (ERR_DATA, 0));
    let mut text = [0u8; 200];
    let len = unsafe { crate::dfv_last_error(text.as_mut_ptr() as *mut std::ffi::c_char, text.len()) };
    let message = String::from_utf8_lossy(&text[..len.min(text.len())]).into_owned();
    assert!(message.contains("no code"), "{message}");
    // The busy picture's own tables serve it, and the flat one too if they
    // happen to hold its two symbols; the standard-sized tables serve both.
    let (code, n) = strip(&busy, 3, &for_busy, &mut out);
    assert_eq!(code, OK);
    assert!(n > 0);
    // A grey strip never asks the chroma tables anything: empty ones are fine.
    let grey: Vec<u8> = busy.iter().step_by(3).copied().collect();
    let mut for_grey = tables_for(&grey, w, h, 1, 1, 1, &quant, 0);
    for_grey[544..].fill(0);
    let (code, n) = strip(&grey, 1, &for_grey, &mut out);
    assert_eq!(code, OK);
    assert!(n > 0);
    // And at every CPU level the answer is the same.
    for level in cpu::available() {
        unsafe {
            let h4 = &for_flat;
            let codes = [Codes::new(&h4[..272]).unwrap(), Codes::new(&h4[272..544]).unwrap(), Codes::new(&h4[544..816]).unwrap(),
                         Codes::new(&h4[816..]).unwrap()];
            let (s, q) = strip_args(busy.as_ptr(), (w * 3) as isize, w as i32, h as i32, 3, 1, 1, quant.as_ptr(), 0, 0).ok().unwrap();
            let mut writer = Writer::new(&codes, out.as_mut_ptr(), out.len());
            assert!(run(&s, &mut Planes::default(), &q, &mut writer, level).unwrap());
            assert!(writer.missing(), "{level:?}");
            let (s, q) = strip_args(flat.as_ptr(), (w * 3) as isize, w as i32, h as i32, 3, 1, 1, quant.as_ptr(), 0, 0).ok().unwrap();
            let mut writer = Writer::new(&codes, out.as_mut_ptr(), out.len());
            assert!(run(&s, &mut Planes::default(), &q, &mut writer, level).unwrap());
            assert!(!writer.missing(), "{level:?}");
        }
    }
}

/// MCU rows coded one by one behind each other are the strip that is coded at once, and what
/// was there before them stays.
#[test]
fn rows_behind_each_other_are_the_strip() {
    use crate::api::{jpeg_count, jpeg_strip, jpeg_strip_behind, JpegCodes, JpegPlanes};
    let mut quant = [3u8; 128];
    quant[..9].fill(1);
    let mut planes = JpegPlanes::default();
    let mut x = 7u32;
    for (w, h, bands) in [(201usize, 75usize, 3usize), (8, 8, 3), (1, 33, 3), (97, 40, 1), (640, 48, 3)] {
        let px: Vec<u8> = (0..w * h * bands)
            .map(|i| {
                x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                // (Smooth, noisy and black in turns: near and far coefficients, and long runs.)
                match i / 900 % 3 {
                    0 => (i / 11) as u8,
                    1 => (x >> 24) as u8,
                    _ => 0,
                }
            })
            .collect();
        for (hs, vs) in [(1usize, 1usize), (2, 1), (2, 2)] {
            if bands == 1 && hs * vs > 1 {
                continue;
            }
            let tables: [u8; 4 * 272] = tables_for(&px, w, h, bands as i32, hs as i32, vs as i32, &quant, 1);
            let (w32, h32, b32, hs32, vs32) = (w as u32, h as u32, bands as u32, hs as u32, vs as u32);
            let mut whole = Vec::new();
            jpeg_strip(&px, w * bands, w32, h32, b32, hs32, vs32, &quant, &tables, 1, 0, &mut whole, &std::sync::atomic::AtomicI32::new(0)).unwrap();
            let codes = JpegCodes::new(&tables).unwrap();
            let mut behind = b"before".to_vec();
            let (mut counted, mut freq) = ([0u64; 1024], [0u64; 1024]);
            for (k, rows) in px.chunks(8 * vs * w * bands).enumerate() {
                if k > 0 {
                    behind.extend([0xFF, 0xD0 + (k as u8 - 1) % 8]);
                }
                let high = (rows.len() / (w * bands)) as u32;
                jpeg_strip_behind(&mut planes, rows, w * bands, w32, high, b32, hs32, vs32, &quant, &codes, &mut behind, (k % 2 == 0).then_some(&mut counted)).unwrap();
                if k % 2 == 0 {
                    jpeg_count(&mut planes, rows, w * bands, w32, high, b32, hs32, vs32, &quant, 1, &mut freq, &std::sync::atomic::AtomicI32::new(0)).unwrap();
                }
            }
            assert!(counted == freq, "other symbols: {w} x {h} x {bands}, {hs} x {vs}");
            assert!(behind[..6] == *b"before" && behind[6..] == whole[..], "{w} x {h} x {bands}, {hs} x {vs}");
        }
    }
}

/// Blocks of every kind of coefficient (near and far, after runs of every length, in the last
/// place and not) are counted, kept and written as JPEG says they are, symbol by symbol.
#[test]
fn every_block_is_written_as_the_standard_says() {
    let mut rng = Lcg(29);
    let mut next = |below: usize| (rng.next() as usize | (rng.next() as usize) << 8) % below;
    for round in 0..60 {
        // The symbols of so many blocks, as (table, symbol, raw bits), and the blocks themselves.
        let (mut said, mut blocks) = (Vec::new(), Vec::new());
        let mut last = [0i32; 2];
        for b in 0..40 {
            let mut coef = [0i16; 64];
            let most = [1, 2, 63, 64, 65, 1023, 32767][next(7)];
            let gap = [1, 1, 3, 20, 40][next(5)];
            coef[0] = (next(4001) as i32 - 2000) as i16;
            let mut k = 1 + next(gap);
            while k < 64 {
                let v = [1, most, 1 + next(most as usize) as i32][next(3)];
                coef[ZIGZAG[k]] = if next(2) == 0 { v } else { -v } as i16;
                k += 1 + next(gap);
            }
            let t = b % 2;
            let size = |v: i32| (32 - v.unsigned_abs().leading_zeros(), if v < 0 { v + 65535 } else { v } as u32);
            let mut symbol = |t: usize, run: usize, v: i32| {
                let (n, bits) = size(v);
                said.push((t, run << 4 | n as usize, bits & ((1 << n) - 1), n));
            };
            symbol(2 * t, 0, coef[0] as i32 - last[t]);
            last[t] = coef[0] as i32;
            let (mut run, mut end) = (0, 0);
            for (k, at) in ZIGZAG.iter().enumerate().skip(1).filter(|(_, at)| coef[**at] != 0) {
                run += k - end - 1;
                while run > 15 {
                    symbol(2 * t + 1, 15, 0);
                    run -= 16;
                }
                symbol(2 * t + 1, run, coef[*at] as i32);
                (run, end) = (0, k);
            }
            if end < 63 {
                symbol(2 * t + 1, 0, 0);
            }
            blocks.push(coef);
        }
        let mut freq = [0u64; 1024];
        said.iter().for_each(|&(t, symbol, ..)| freq[t * 256 + symbol] += 1);
        let tables: Vec<[u8; 272]> = (0..4)
            .map(|t| {
                let mut table = [0; 272];
                optimal_table(freq[t * 256..][..256].try_into().unwrap(), 0, &mut table);
                table
            })
            .collect();
        // Bit by bit, with the zero after every 0xFF, and ones at the end.
        let (mut want, mut byte, mut n) = (Vec::new(), 0u8, 0);
        let mut put = |bits: u32, size: u32| {
            for i in (0..size).rev() {
                (byte, n) = (byte << 1 | (bits >> i & 1) as u8, n + 1);
                if n == 8 {
                    want.push(byte);
                    want.extend((byte == 0xFF).then_some(0));
                    (byte, n) = (0, 0);
                }
            }
            n
        };
        let mut left = 0;
        for &(t, symbol, bits, nbits) in &said {
            let (mut code, mut k) = (0u32, 0);
            'found: for len in 1..=16 {
                for _ in 0..tables[t][len - 1] {
                    if tables[t][16 + k] as usize == symbol {
                        put(code, len as u32);
                        break 'found;
                    }
                    (code, k) = (code + 1, k + 1);
                }
                code <<= 1;
            }
            left = put(bits, nbits);
        }
        put(0xFF, (8 - left) % 8);

        fn all<S: Sink>(blocks: &[[i16; 64]], sink: &mut S) {
            let mut last = [0; 2];
            for (b, coef) in blocks.iter().enumerate() {
                // (`Steps::blocks` says how.)
                let used = (0..64).filter(|&k| coef[ZIGZAG[k]] != 0);
                let used = if cfg!(target_arch = "aarch64") { used.fold(0u64, |m, k| m | 1 << (63 - k)) } else { used.fold(0, |m, k| m | 1 << ZIGZAG[k]) };
                assert!(sink.room(1));
                // (`magnitude` has two ways.)
                if b % 3 == 0 {
                    code_block::<S, true>(sink, coef, used, &mut last[b % 2], b % 2 * 2);
                } else {
                    code_block::<S, false>(sink, coef, used, &mut last[b % 2], b % 2 * 2);
                }
            }
            sink.finish();
        }
        let codes: [Codes; 4] = std::array::from_fn(|t| Codes::new(&tables[t]).unwrap());
        let mut out = vec![0u8; 1 << 16];
        let mut writer = unsafe { Writer::new(&codes, out.as_mut_ptr(), out.len()) };
        all(&blocks, &mut writer);
        assert!(!writer.missing() && out[..writer.written()] == want[..], "round {round}: written");
        let mut counted = [0u64; 1024];
        all(&blocks, &mut Counter::new(&mut counted));
        assert!(counted == freq, "round {round}: counted");
        let (mut counted, mut kept) = ([0u64; 1024], Vec::new());
        all(&blocks, &mut Keeper::new(&mut counted, &mut kept, &|_| true));
        assert!(counted == freq, "round {round}: counted and kept");
        let mut writer = unsafe { Writer::new(&codes, out.as_mut_ptr(), out.len()) };
        assert!(write_kept(&mut writer, &kept, 0) && !writer.missing());
        assert!(out[..writer.written()] == want[..], "round {round}: kept and written");
    }
}

/// Every coefficient from -70 to 70 after every number of zeros is counted as its symbol, and
/// call after call adds to the same counters (an export counts each MCU row by itself).
#[test]
fn every_coefficient_counts_as_its_symbol() {
    let (mut counted, mut want) = ([0u64; 1024], [0u64; 1024]);
    for (t, run, v) in (0..2usize).flat_map(|t| (0..63usize).flat_map(move |run| (-70..=70i32).map(move |v| (t, run, v)))).filter(|k| k.2 != 0) {
        let mut coef = [0i16; 64];
        coef[ZIGZAG[run + 1]] = v as i16;
        let used = if cfg!(target_arch = "aarch64") { 1u64 << (62 - run) } else { 1 << ZIGZAG[run + 1] };
        let mut sink = Counter::new(&mut counted);
        assert!(sink.room(1));
        code_block::<_, false>(&mut sink, &coef, used, &mut 0, 2 * t);
        sink.finish();
        want[t * 512] += 1;
        let ac = &mut want[t * 512 + 256..][..256];
        ac[0xF0] += run as u64 / 16;
        ac[run % 16 << 4 | (v.unsigned_abs().ilog2() + 1) as usize] += 1;
        ac[0] += u64::from(run < 62);
    }
    assert!(counted == want);
}

/// Numbers that no `Keeper` kept make no picture, but nothing is written past the room there is.
#[test]
fn whatever_was_kept_stays_in_its_room() {
    let mut rng = Lcg(31);
    // Codes of 16 bits, of which many are ones: the most bytes that symbols take.
    let mut table = [0u8; 272];
    table[15] = 255;
    (0..255).for_each(|k| table[16 + k] = (k as u8).rotate_left(4) | 6);
    let mut long = table;
    (0..255).for_each(|k| long[16 + k] = 255 - k as u8);
    for round in 0..400 {
        let table = if round % 2 == 0 { &long } else { &table };
        let codes: [Codes; 4] = std::array::from_fn(|_| Codes::new(table).unwrap());
        let kept: Vec<u16> = (0..rng.next() as usize * 40)
            .map(|i| {
                let v = u16::from_le_bytes([rng.next(), rng.next()]);
                match round % 5 {
                    0 => v,
                    1 => v | 0x80FF,
                    2 => if i % 256 == 0 { 255 } else { v | 0x7F },
                    3 => v & 0x7FF,
                    _ => if i % 9 == 0 { v & 0x2FF } else { v & 0x87FF },
                }
            })
            .collect();
        let cap = Writer::LEAST + rng.next() as usize * (1 + round);
        let mut out = vec![0xA5u8; cap + 8192];
        let mut writer = unsafe { Writer::new(&codes, out.as_mut_ptr(), cap) };
        write_kept(&mut writer, &kept, 3);
        assert!(writer.written() <= cap && out[cap..].iter().all(|&b| b == 0xA5), "round {round}");
    }
}

/// No step reads or writes outside its rows, whatever their length: they lie at the edge of
/// memory that may not be touched.
#[test]
fn the_steps_stay_in_their_rows() {
    let mut rng = Lcg(37);
    for n in (1..=70usize).chain([255, 256, 257]) {
        for end in [true, false] {
            let mut row = |len: usize| Guarded::of(&(0..len).map(|_| rng.next()).collect::<Vec<u8>>(), end);
            let (rgb, a, b) = (row(3 * n), row(2 * n), row(2 * n));
            // (Seven whole rows and as much of the eighth as there are blocks.)
            let (count, stride) = (n.div_ceil(8), n.div_ceil(8) * 8 + n % 5);
            let px = row(7 * stride + count * 8);
            let q = Quant::new(&quality_table(n as u8));
            for (level, with) in all_steps() {
                let made = |with: &Steps| {
                    let mut to = [(); 5].map(|_| Guarded::new(n, end));
                    let [y, cb, cr, one, two] = &mut to;
                    let mut blocks = Guarded::new(count * 128, end);
                    let mut used = Guarded::new(count * 8, end);
                    unsafe {
                        (with.convert)(&rgb, y, cb, cr);
                        (with.shrink)(&a, None, one);
                        (with.shrink)(&a, Some(&b), two);
                        (with.blocks)(px.as_ptr(), stride, count, &q, blocks.as_mut_ptr().cast(), used.as_mut_ptr().cast());
                    }
                    (to.map(|row| row.to_vec()), blocks.to_vec())
                };
                assert!(made(&PLAIN) == made(with), "{n}, {level:?}");
            }
        }
    }
}
