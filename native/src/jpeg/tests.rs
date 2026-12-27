//! JPEG strips: the AVX2 arithmetic is the plain arithmetic, tables are
//! prefix codes, a strip never runs past its buffer, and bad arguments are
//! refused. (That the bytes are libjpeg-turbo's is checked from Python, in
//! tests/test_native_jpeg.py, where libjpeg-turbo is at hand.)

#[cfg(target_arch = "x86_64")]
use super::dct;
use super::dct::Quant;
use super::entropy::{optimal_table, Codes, Counter, Writer};
use super::*;
use crate::cpu;
#[cfg(target_arch = "x86_64")]
use crate::cpu::Level;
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

#[cfg(target_arch = "x86_64")]
#[test]
fn avx2_block_matches_the_plain_one() {
    if cpu::detected() < Level::Avx2 {
        return;
    }
    let mut rng = Lcg(7);
    for round in 0..2000 {
        let mut px = [0u8; 64 + 16];
        for v in px.iter_mut() {
            // noise, flat, and the extremes
            *v = match round % 4 {
                0 => rng.next(),
                1 => 255 * (rng.next() & 1),
                2 => 200,
                _ => rng.next() / 8,
            };
        }
        let q = Quant::new(&quality_table((round % 250) as u8 + 1));
        let (mut a, mut b) = ([0i16; 64], [0i16; 64]);
        unsafe {
            dct::block(px.as_ptr(), 8, &q, &mut a);
            dct::fast::block(px.as_ptr(), 8, &q, &mut b);
        }
        assert_eq!(a, b, "round {round}");
    }
}

#[test]
fn quantiser_divides_exactly() {
    for q in 1..=255u32 {
        let quant = Quant::new(&[q as u8; 64]);
        let d = q * 8;
        for x in 0..(1u32 << 15) - d / 2 {
            let fast = ((x + quant.half[0]).wrapping_mul(quant.mult[0])) >> quant.shift[0];
            assert_eq!(fast, (x + d / 2) / d, "q {q} x {x}");
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn avx2_colour_matches_the_plain_one() {
    if cpu::detected() < Level::Avx2 {
        return;
    }
    let mut rng = Lcg(11);
    for n in [1usize, 7, 8, 9, 16, 31, 100, 257] {
        let rgb: Vec<u8> = (0..n * 3).map(|_| rng.next()).collect();
        let (mut y0, mut b0, mut r0) = (vec![0u8; n], vec![0u8; n], vec![0u8; n]);
        let (mut y1, mut b1, mut r1) = (vec![0u8; n], vec![0u8; n], vec![0u8; n]);
        dct::convert_row(&rgb, &mut y0, &mut b0, &mut r0);
        unsafe { dct::fast::convert_row(&rgb, &mut y1, &mut b1, &mut r1) };
        assert_eq!((y0, b0, r0), (y1, b1, r1), "{n} pixels");
    }
    // every primary and grey: the corners of the cube
    let corners: Vec<u8> = (0..8u8).flat_map(|c| [255 * (c & 1), 255 * (c >> 1 & 1), 255 * (c >> 2)]).collect();
    let (mut y0, mut b0, mut r0) = (vec![0u8; 8], vec![0u8; 8], vec![0u8; 8]);
    let (mut y1, mut b1, mut r1) = (vec![0u8; 8], vec![0u8; 8], vec![0u8; 8]);
    dct::convert_row(&corners, &mut y0, &mut b0, &mut r0);
    unsafe { dct::fast::convert_row(&corners, &mut y1, &mut b1, &mut r1) };
    assert_eq!((y0, b0, r0), (y1, b1, r1));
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
                    assert!(codes.size[s] > 0, "symbol {s} has no code");
                }
            }
            if ensure == 2 {
                assert!(codes.size[0x00] > 0 && codes.size[0xF0] > 0 && codes.size[0xFA] > 0);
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
                    assert!(unsafe { run(&strip, &quants, &mut Counter { freq: &mut freq }, level) }.unwrap());
                    let mut out = vec![0u8; w.next_multiple_of(16) * h.next_multiple_of(16) * bands * 7 + 4096];
                    let mut writer = unsafe { Writer::new(&codes, out.as_mut_ptr(), out.len()) };
                    assert!(unsafe { run(&strip, &quants, &mut writer, level) }.unwrap());
                    out.truncate(writer.written());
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
            assert!(run(&s, &q, &mut writer, level).unwrap());
            assert!(writer.missing(), "{level:?}");
            let (s, q) = strip_args(flat.as_ptr(), (w * 3) as isize, w as i32, h as i32, 3, 1, 1, quant.as_ptr(), 0, 0).ok().unwrap();
            let mut writer = Writer::new(&codes, out.as_mut_ptr(), out.len());
            assert!(run(&s, &q, &mut writer, level).unwrap());
            assert!(!writer.missing(), "{level:?}");
        }
    }
}
