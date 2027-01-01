//! The rich road's resampling against a slow reference in f64, against the
//! plain road, and against what goes wrong at see-through edges, with numbers
//! that aren't, without memory, and when stopped.

use super::*;
use crate::error::ErrorKind;
use crate::export::geometry::View;
use crate::tries;
use std::f64::consts::PI;
use std::time::{Duration, Instant};

static GO: AtomicI32 = AtomicI32::new(0);

// -- Pictures ------------------------------------------------------------------------

struct Rng(u64);

impl Rng {
    /// 0.0 to 1.0.
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 24) as f64 / (1u64 << 40) as f64
    }
}

/// Every kind of samples: (alpha, bits).
const KINDS: [(bool, u8); 6] = [(false, 8), (true, 8), (false, 16), (true, 16), (false, 32), (true, 32)];

/// A picture whose sample `c` of pixel (x, y) is `light(x, y, c)`.
fn picture(w: u32, h: u32, (alpha, bits): (bool, u8), mut light: impl FnMut(u32, u32, usize) -> f64) -> Picture {
    let mut p = Picture::blank(w, h, alpha, bits).unwrap();
    let c = p.channels();
    let n = p.samples.len();
    let v = (0..n).map(|i| light((i / c) as u32 % w, (i / c) as u32 / w, i % c));
    match &mut p.samples {
        Samples::U8(s) => s.iter_mut().zip(v).for_each(|(s, v)| *s = (v * 255.0).round() as u8),
        Samples::U16(s) => s.iter_mut().zip(v).for_each(|(s, v)| *s = (v * 65535.0).round() as u16),
        Samples::F32(s) => s.iter_mut().zip(v).for_each(|(s, v)| *s = v as f32),
    }
    p
}

/// Noise, hard edges, slopes and flat parts, in the colours and in the opacity
/// (with parts that are empty and parts that are whole).
fn mixed(w: u32, h: u32, kind: (bool, u8), seed: u64) -> Picture {
    let mut rng = Rng(seed * 2_654_435_761 + 88_172_645_463_325_252);
    picture(w, h, kind, |x, y, c| {
        let r = rng.next();
        match (x * 5 / w + y * 4 / h + seed as u32 + if c == 3 { 2 } else { 0 }) % 5 {
            0 => r,
            1 => ((x / 3 + y / 2) % 2) as f64,
            2 => (x as f64 / w as f64 + c as f64 * 0.2) % 1.0,
            3 => (c != 1) as u8 as f64,
            _ => (0.02 + 0.5 * (y as f64 / h as f64) + 0.1 * r).min(1.0),
        }
    })
}

/// The samples as light.
fn lights(p: &Picture) -> Vec<f64> {
    match &p.samples {
        Samples::U8(s) => s.iter().map(|v| *v as f64 / 255.0).collect(),
        Samples::U16(s) => s.iter().map(|v| *v as f64 / 65535.0).collect(),
        Samples::F32(s) => s.iter().map(|v| *v as f64).collect(),
    }
}

/// How much one level is.
fn a_level(p: &Picture) -> f64 {
    if p.bits() == 8 { 1.0 / 255.0 } else { 1.0 / 65535.0 }
}

// -- The reference -------------------------------------------------------------------

/// (Below black, which only float pictures keep, the curves are mirrored.)
fn linear_of(v: f64) -> f64 {
    let a = v.abs();
    (if a <= 0.04045 { a / 12.92 } else { ((a + 0.055) / 1.055).powf(2.4) }).copysign(v)
}

fn srgb_of(v: f64) -> f64 {
    let a = v.abs();
    (if a <= 0.0031308 { a * 12.92 } else { 1.055 * a.powf(1.0 / 2.4) - 0.055 }).copysign(v)
}

fn lanczos(x: f64) -> f64 {
    let sinc = |x: f64| if x == 0.0 { 1.0 } else { (PI * x).sin() / (PI * x) };
    if x.abs() < 3.0 { sinc(x) * sinc(x / 3.0) } else { 0.0 }
}

fn catmull_rom(x: f64) -> f64 {
    let x = x.abs();
    if x < 1.0 {
        1.5 * x * x * x - 2.5 * x * x + 1.0
    } else if x < 2.0 {
        -0.5 * x * x * x + 2.5 * x * x - 4.0 * x + 2.0
    } else {
        0.0
    }
}

/// The area's pixels as four numbers: linear if asked, times the opacity.
fn worked(p: &Picture, [x0, y0, w, h]: [u32; 4], linear: bool) -> Vec<[f64; 4]> {
    let (all, c) = (lights(p), p.channels());
    let mut out = Vec::new();
    for y in y0..y0 + h {
        for x in x0..x0 + w {
            let s = &all[(y as usize * p.width as usize + x as usize) * c..][..c];
            let a = if c == 4 { s[3] } else { 1.0 };
            let v = |v: f64| if linear { linear_of(v) } else { v } * a;
            out.push([v(s[0]), v(s[1]), v(s[2]), a]);
        }
    }
    out
}

/// Four numbers back to colours and opacity, not rounded or clipped.
fn finished(v: [f64; 4], linear: bool) -> [f64; 4] {
    if v[3] <= 0.5 / 65535.0 {
        return [0.0; 4];
    }
    let c = |c: f64| {
        let c = c / v[3];
        if linear { srgb_of(c) } else { c }
    };
    [c(v[0]), c(v[1]), c(v[2]), v[3].min(1.0)]
}

/// Every result is the sum over the source of weight * pixel, the weights
/// adding up to one along each axis; along the rows first, then down.
fn reference(p: &Picture, area: [u32; 4], part: [f64; 4], out_w: u32, out_h: u32, linear: bool) -> Vec<[f64; 4]> {
    let (from, w, h) = (worked(p, area, linear), area[2] as usize, area[3] as usize);
    let weights = |n_in: usize, at: f64, scale: f64, i: u32| -> Vec<f64> {
        let centre = at + (i as f64 + 0.5) * scale;
        let v: Vec<f64> = (0..n_in).map(|j| lanczos((j as f64 + 0.5 - centre) / scale.max(1.0))).collect();
        let sum: f64 = v.iter().sum();
        v.into_iter().map(|v| v / sum).collect()
    };
    let sum = |it: &mut dyn Iterator<Item = (f64, [f64; 4])>| it.fold([0.0; 4], |s, (k, v)| std::array::from_fn(|c| s[c] + k * v[c]));
    let mut rows = Vec::new();
    for x in 0..out_w {
        let k = weights(w, part[0], part[2] / out_w as f64, x);
        rows.push((0..h).map(|y| sum(&mut (0..w).map(|j| (k[j], from[y * w + j])))).collect::<Vec<_>>());
    }
    let mut out = Vec::new();
    for y in 0..out_h {
        let k = weights(h, part[1], part[3] / out_h as f64, y);
        for column in &rows {
            out.push(finished(sum(&mut (0..h).map(|j| (k[j], column[j]))), linear));
        }
    }
    out
}

fn turned_reference(p: &Picture, area: [u32; 4], call: &AffineCall) -> Vec<[f64; 4]> {
    let (from, w, h, m) = (worked(p, area, false), area[2] as i64, area[3] as i64, call.matrix);
    let mut out = Vec::new();
    for y in 0..call.h {
        for x in 0..call.w {
            let sx = m[0] * x as f64 + m[1] * y as f64 + m[2];
            let sy = m[3] * x as f64 + m[4] * y as f64 + m[5];
            let mut v = [0.0; 4];
            for j in sy.floor() as i64 - 1..=sy.floor() as i64 + 2 {
                for i in sx.floor() as i64 - 1..=sx.floor() as i64 + 2 {
                    let k = catmull_rom(sx - i as f64) * catmull_rom(sy - j as f64);
                    let s = from[(j.clamp(0, h - 1) * w + i.clamp(0, w - 1)) as usize];
                    v = std::array::from_fn(|c| v[c] + k * s[c]);
                }
            }
            out.push(finished(v, false));
        }
    }
    out
}

/// The most that `got` is off, in levels: (opacity, and colours as they are
/// seen: times the opacity; colours by themselves where a pixel is at least
/// 1/32 there).
fn off(got: &Picture, want: &[[f64; 4]]) -> (f64, f64) {
    let (v, c, level) = (lights(got), got.channels(), a_level(got));
    assert_eq!(v.len(), want.len() * c);
    let (mut seen, mut alone) = (0f64, 0f64);
    for (g, want) in v.chunks_exact(c).zip(want) {
        assert!(g.iter().all(|v| v.is_finite()));
        // Whole numbers are clipped at the end. A float is as fine as the number is big.
        let held = |v: f64| if got.bits() == 32 { v } else { v.clamp(0.0, 1.0) };
        let level = |v: f64| level * v.abs().max(1.0);
        let a = if c == 4 { want[3].max(0.0) } else { 1.0 };
        for k in 0..3 {
            let d = (g[k] - held(want[k])).abs() / level(want[k]);
            seen = seen.max(d * a);
            if a >= 1.0 / 32.0 {
                alone = alone.max(d);
            }
        }
        if c == 4 {
            seen = seen.max((g[3] - a).abs() / level(1.0));
        }
    }
    (seen, alone)
}

fn every_simd() -> Vec<Simd> {
    let mut all = vec![Simd::Plain];
    if Simd::best() != Simd::Plain {
        all.push(Simd::best());
    }
    all
}

// -- Tests ---------------------------------------------------------------------------

#[test]
fn every_kind_is_the_reference_within_one_level() {
    // (source, area, part, result): smaller, bigger, both at once, by
    // fractions, in parts of a picture, thin, and with very many pixels to a result.
    type Case = ((u32, u32), [u32; 4], [f64; 4], (u32, u32));
    let cases: [Case; 18] = [
        ((97, 61), [0, 0, 97, 61], [0.0, 0.0, 97.0, 61.0], (48, 30)),
        ((97, 61), [0, 0, 97, 61], [0.0, 0.0, 97.0, 61.0], (13, 50)),
        ((97, 61), [0, 0, 97, 61], [3.37, 1.81, 90.123, 55.5], (31, 19)),
        ((97, 61), [0, 0, 97, 61], [3.37, 1.81, 20.4, 11.7], (77, 41)),
        ((97, 61), [0, 0, 97, 61], [0.0, 0.0, 97.0, 61.0], (150, 20)),
        ((97, 61), [10, 7, 63, 40], [0.25, 0.75, 61.5, 38.875], (29, 45)),
        ((97, 61), [0, 0, 97, 61], [0.0, 0.0, 97.0, 61.0], (97, 61)),
        ((97, 61), [0, 0, 97, 61], [40.6, 20.2, 0.3, 0.4], (9, 7)),
        ((300, 200), [0, 0, 300, 200], [0.0, 0.0, 300.0, 200.0], (2, 3)),
        ((211, 1), [0, 0, 211, 1], [0.0, 0.0, 211.0, 1.0], (70, 1)),
        ((1, 211), [0, 0, 1, 211], [0.0, 0.0, 1.0, 211.0], (3, 70)),
        ((1, 1), [0, 0, 1, 1], [0.0, 0.0, 1.0, 1.0], (5, 4)),
        ((40, 40), [0, 0, 40, 40], [0.0, 0.0, 40.0, 40.0], (1, 1)),
        ((5, 4), [0, 0, 5, 4], [0.0, 0.0, 5.0, 4.0], (1, 90)),
        ((3, 65_500), [0, 0, 3, 65_500], [0.0, 0.0, 3.0, 65_500.0], (3, 1)),
        ((65_500, 3), [0, 0, 65_500, 3], [0.0, 0.0, 65_500.0, 3.0], (1, 3)),
        ((3, 65_500), [0, 0, 3, 65_500], [0.0, 0.0, 3.0, 65_500.0], (3, 14)),
        ((65_500, 3), [0, 0, 65_500, 3], [0.0, 0.0, 65_500.0, 3.0], (14, 3)),
    ];
    for kind in KINDS {
        let mut most = (0f64, 0f64);
        for (n, ((w, h), area, part, (out_w, out_h))) in cases.into_iter().enumerate() {
            for linear in [false, true] {
                let from = mixed(w, h, kind, n as u64);
                let want = reference(&from, area, part, out_w, out_h, linear);
                let mut same: Option<Picture> = None;
                for simd in every_simd() {
                    for threads in [1, 5] {
                        let got = resize_on(simd, &from, area, part, out_w, out_h, linear, threads, &GO).unwrap();
                        assert_eq!((got.width, got.height, got.alpha, got.bits()), (out_w, out_h, kind.0, kind.1));
                        let d = off(&got, &want);
                        assert!(d.0 <= 1.0 && d.1 <= 1.0, "{kind:?} case {n} linear {linear} {simd:?}: {d:?} levels");
                        most = (most.0.max(d.0), most.1.max(d.1));
                        assert!(same.get_or_insert(got.clone()) == &got, "{kind:?} case {n}: {simd:?} on {threads} threads differs");
                    }
                }
            }
        }
        println!("{kind:?}: at most {:.3} levels as seen, {:.3} in a colour by itself", most.0, most.1);
    }
}

#[test]
fn turns_are_the_reference_within_one_level() {
    let turn_by = |deg: f64, grow: f64, (w, h): (u32, u32), (cx, cy): (f64, f64)| {
        let (s, c) = (deg * PI / 180.0).sin_cos();
        let (c, s) = (c / grow, s / grow);
        let (ox, oy) = (w as f64 / 2.0 - 0.5, h as f64 / 2.0 - 0.5);
        AffineCall { src: (0, 0), w, h, matrix: [c, -s, cx - c * ox + s * oy, s, c, cy - s * ox - c * oy] }
    };
    let calls = [
        turn_by(3.4, 1.0, (120, 70), (48.0, 30.0)),
        turn_by(-41.0, 1.0, (90, 150), (48.3, 30.2)),
        turn_by(12.0, 6.5, (140, 133), (20.0, 50.0)),
        turn_by(90.0, 1.0, (61, 97), (48.0, 30.0)),
        turn_by(30.0, 0.01, (9, 8), (48.0, 30.0)), // far outside on all sides, and a matrix that shrinks
        turn_by(5.0, 1.0, (70, 70), (-500.0, 30.0)), // wholly beside the picture
        AffineCall { src: (0, 0), w: 200, h: 61, matrix: [0.485, 0.0, -0.2575, 0.0, 1.0, 0.0] },
        AffineCall { src: (0, 0), w: 1, h: 1, matrix: [0.0; 6] },
    ];
    for kind in KINDS {
        let mut most = (0f64, 0f64);
        for (n, call) in calls.iter().enumerate() {
            for (from, area) in [(mixed(97, 61, kind, n as u64), [0, 0, 97, 61]), (mixed(97, 61, kind, 9), [5, 6, 80, 50]), (mixed(1, 1, kind, 3), [0, 0, 1, 1])] {
                let want = turned_reference(&from, area, call);
                let mut same: Option<Picture> = None;
                for simd in every_simd() {
                    let got = turn_on(simd, &from, area, None, call, 3, &GO).unwrap();
                    let d = off(&got, &want);
                    assert!(d.0 <= 1.0 && d.1 <= 1.0, "{kind:?} call {n} {simd:?}: {d:?} levels");
                    most = (most.0.max(d.0), most.1.max(d.1));
                    assert!(same.get_or_insert(got.clone()) == &got, "{kind:?} call {n}: {simd:?} differs");
                }
            }
        }
        println!("{kind:?}: at most {:.3} levels as seen, {:.3} in a colour by itself", most.0, most.1);
    }
}

#[test]
fn see_through_edges_have_no_rims() {
    // A saturated colour in a disc; around it nothing, but with black, white or
    // another colour written in the empty pixels.
    let colour = [1.0, 0.25, 0.0];
    let crops: [[f64; 4]; 2] = [[0.0, 0.0, 120.0, 90.0], [20.3, 11.7, 60.9, 47.1]];
    for bits in [8, 16, 32] {
        for around in [[0.0; 3], [1.0; 3], [0.0, 1.0, 1.0]] {
            let from = picture(120, 90, (true, bits), |x, y, c| {
                let inside = (x as f64 - 60.0).hypot(y as f64 - 45.0) < 30.0;
                match c {
                    3 => inside as u8 as f64,
                    _ => if inside { colour[c] } else { around[c] },
                }
            });
            let mut all = Vec::new();
            for part in crops {
                for (w, h) in [(41, 29), (60, 45), (200, 170), (121, 89), (300, 20)] {
                    for linear in [false, true] {
                        all.push(resize(&from, from.whole(), part, w, h, linear, 4, &GO).unwrap());
                    }
                }
            }
            all.push(turned(&from, [60.0, 45.0, 100.0, 70.0], 17.0, 100, 70, false, 4, &GO).unwrap());
            all.push(turned(&from, [60.0, 45.0, 100.0, 70.0], 17.0, 33, 23, true, 4, &GO).unwrap());
            all.push(resized(&from, [10, 5, 100, 80], 250, 200, false, 4, &GO).unwrap());
            let level = a_level(&from);
            for (n, got) in all.iter().enumerate() {
                let (mut edge, mut full) = (0, 0);
                for p in lights(got).chunks_exact(4) {
                    // 8 bit: a pixel under half a level there is stored as not there.
                    if p[3] > 0.0 {
                        for c in 0..3 {
                            // Where next to nothing is there, single precision tells for less.
                            let may = if bits == 8 { 1.0 } else { 1f64.max(0.03 / p[3]) };
                            let d = (p[c] - colour[c]).abs() / level;
                            assert!(d <= may + 1e-6, "{bits} bit, {around:?} around, {n}: {p:?} is off by {d} levels");
                        }
                    }
                    edge += (p[3] > 0.0 && p[3] < 1.0) as u32;
                    full += (p[3] == 1.0) as u32;
                }
                assert!(edge > 20 && full > 100, "{n}: {edge} pixels at the edge, {full} inside");
            }
        }
    }
}

#[test]
fn light_over_white_survives() {
    // Flat and very bright stays as it is, linear or not.
    for v in [7.5f64, 900.0, -0.25] {
        for kind in [(false, 32), (true, 32)] {
            let from = picture(50, 40, kind, |_, _, c| if c == 3 { 1.0 } else { v });
            for linear in [false, true] {
                for got in [
                    resize(&from, from.whole(), [1.3, 2.4, 44.4, 33.3], 20, 17, linear, 2, &GO).unwrap(),
                    turned(&from, [25.0, 20.0, 30.0, 20.0], 5.0, 45, 30, linear, 2, &GO).unwrap(),
                ] {
                    let c = got.channels();
                    for p in lights(&got).chunks_exact(c) {
                        assert!(p[..3].iter().all(|g| ((g - v) / v).abs() < 1e-5) && (c == 3 || p[3] == 1.0), "{p:?} for {v}");
                    }
                }
            }
        }
    }
    // A bright spot, and noise up to 60: the reference has them as bright.
    let mut rng = Rng(77);
    for kind in [(false, 32), (true, 32)] {
        let from = picture(64, 48, kind, |x, y, c| if c == 3 { rng.next() } else if (30..34).contains(&x) && (20..24).contains(&y) { 50.0 } else { rng.next().powi(8) * 60.0 });
        for linear in [false, true] {
            let part = [0.0, 0.0, 64.0, 48.0];
            let got = resize(&from, from.whole(), part, 32, 24, linear, 3, &GO).unwrap();
            let want = reference(&from, from.whole(), part, 32, 24, linear);
            if linear {
                // Single precision tells 1 in 65,535 of the brightest light in
                // reach, 18,500 times white here, and the curve is steep near black.
                let brightest = linear_of(60.0);
                for (g, w) in lights(&got).chunks_exact(got.channels()).zip(&want) {
                    let a = w[3].max(0.0);
                    assert!((0..3).all(|c| (linear_of(g[c]) - linear_of(w[c])).abs() * a <= brightest / 65535.0), "{g:?} for {w:?}");
                }
            } else {
                let d = off(&got, &want);
                assert!(d.0 <= 1.0, "{kind:?}: {d:?}");
            }
            assert!(lights(&got).iter().fold(0f64, |m, v| m.max(*v)) > 45.0);
        }
    }
}

#[test]
fn what_is_not_a_number_does_not_spread() {
    let clean = mixed(90, 70, (true, 32), 1);
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::MAX, -f32::MAX, 3e30] {
        for sample in 0..4usize {
            let mut from = clean.clone();
            let Samples::F32(s) = &mut from.samples else { unreachable!() };
            s[(35 * 90 + 45) * 4 + sample] = bad;
            for linear in [false, true] {
                let (part, w, h) = ([0.0, 0.0, 90.0, 70.0], 45, 35);
                let got = resize(&from, from.whole(), part, w, h, linear, 2, &GO).unwrap();
                let want = resize(&clean, from.whole(), part, w, h, linear, 2, &GO).unwrap();
                let (g, c) = (lights(&got), lights(&want));
                assert!(g.iter().all(|v| v.is_finite()), "{bad} in sample {sample}");
                for (i, (g, c)) in g.chunks_exact(4).zip(c.chunks_exact(4)).enumerate() {
                    // Only results whose window (3 x 2 pixels on each side) holds it.
                    let (x, y) = ((i % 45) as i32, (i / 45) as i32);
                    assert!(g == c || ((x - 22).abs() <= 4 && (y - 17).abs() <= 4), "{bad} reaches {x}, {y}");
                    assert!((0.0..=1.0).contains(&g[3]));
                }
                let got = turned(&from, [45.0, 35.0, 60.0, 50.0], 9.0, 60, 50, linear, 2, &GO).unwrap();
                assert!(lights(&got).iter().all(|v| v.is_finite()));
            }
        }
    }
    // Nothing but such numbers.
    for bad in [f32::NAN, f32::INFINITY] {
        for alpha in [false, true] {
            let from = picture(20, 20, (alpha, 32), |_, _, _| bad as f64);
            assert!(lights(&resized(&from, from.whole(), 9, 33, true, 1, &GO).unwrap()).iter().all(|v| v.is_finite()));
        }
    }
}

#[test]
fn plain_pictures_come_out_as_on_the_plain_road() {
    let (w, h) = (523u32, 377u32);
    for seed in 0..5 {
        let from = mixed(w, h, (false, 8), seed);
        let Samples::U8(rgb) = &from.samples else { unreachable!() };
        let view = View { data: rgb, stride: w as usize * 3, w, h };
        let near = |what: &str, got: Picture, want: Vec<u8>| {
            let Samples::U8(got) = got.samples else { unreachable!() };
            assert_eq!(got.len(), want.len());
            let most = got.iter().zip(&want).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
            let some = got.iter().zip(&want).filter(|(a, b)| a != b).count();
            assert!(most <= 1, "{what}, picture {seed}: {most} levels");
            println!("{what}, picture {seed}: {:.3}% of the samples differ by a level", 100.0 * some as f64 / want.len() as f64);
        };
        for linear in [false, true] {
            for (out_w, out_h) in [(261, 188), (400, 100), (37, 27), (800, 577), (200, 600), (9, 7)] {
                let area = [11, 9, 480, 350];
                let got = resized(&from, area, out_w, out_h, linear, 4, &GO).unwrap();
                let want = geometry::native_resized(&view.crop(11, 9, 480, 350), out_w, out_h, linear, 4, &GO).unwrap();
                near(&format!("to {out_w} x {out_h}, linear {linear}"), got, want);
            }
            for (b, angle, out_w, out_h) in [
                ([260.0, 180.0, 300.0, 200.0], 3.4, 300, 200),
                ([260.0, 180.0, 300.0, 200.0], -20.0, 131, 87),
                ([100.0, 90.0, 260.0, 170.0], 45.0, 700, 458),
            ] {
                let got = turned(&from, b, angle, out_w, out_h, linear, 4, &GO).unwrap();
                let want = geometry::native_turned(&view, b, angle, (out_w, out_h), linear, 4);
                near(&format!("turned by {angle} to {out_w}, linear {linear}"), got, want);
            }
        }
    }
}

#[test]
fn an_area_is_read_as_if_it_were_all_there_is() {
    for kind in KINDS {
        let from = mixed(83, 59, kind, 2);
        let area = [7, 5, 61, 40];
        let alone = resized(&from, area, 61, 40, true, 2, &GO).unwrap(); // a copy
        let c = from.channels();
        let (a, b) = (lights(&from), lights(&alone));
        for y in 0..40 {
            assert_eq!(b[y * 61 * c..][..61 * c], a[((y + 5) * 83 + 7) * c..][..61 * c]);
        }
        for (w, h) in [(30, 20), (90, 90), (20, 90)] {
            let got = resized(&from, area, w, h, false, 2, &GO).unwrap();
            assert!(got == resized(&alone, alone.whole(), w, h, false, 2, &GO).unwrap(), "{kind:?} to {w} x {h}");
        }
    }
}

#[test]
fn a_flat_opaque_picture_stays_flat_and_opaque() {
    for (kind, scale) in [((true, 16), 0.3), ((true, 8), 3.0), ((false, 16), 0.013), ((true, 32), 1.7)] {
        let from = picture(400, 300, kind, |_, _, c| [0.2, 1.0, 0.0, 1.0][c]);
        let (w, h) = ((400.0 * scale) as u32, (300.0 * scale) as u32);
        for linear in [false, true] {
            let got = resize(&from, from.whole(), [0.0, 0.0, 400.0, 300.0], w, h, linear, 4, &GO).unwrap();
            let c = got.channels();
            let level = a_level(&got) * if kind.1 == 32 { 1.0 } else { 0.0 };
            let first = lights(&from)[..c].to_vec();
            for p in lights(&got).chunks_exact(c) {
                assert!(p.iter().zip(&first).all(|(a, b)| (a - b).abs() <= level) && (c == 3 || p[3] == 1.0), "{p:?} for {first:?}");
            }
        }
    }
}

#[test]
fn it_stops_when_told_to() {
    let from = Picture::blank(6000, 6000, true, 16).unwrap();
    let whole = [0.0, 0.0, 6000.0, 6000.0];
    let set = AtomicI32::new(1);
    let turn_call = AffineCall { src: (0, 0), w: 9000, h: 9000, matrix: [0.7, -0.1, 0.0, 0.1, 0.7, 0.0] };
    let runs: [(&str, &(dyn Fn(&AtomicI32) -> Result<Picture, Error> + Sync)); 4] = [
        ("resize", &|stop| resize(&from, from.whole(), whole, 5000, 5000, true, 1, stop)),
        ("a big shrink", &|stop| resize(&from, from.whole(), whole, 10, 10, true, 1, stop)),
        ("an enlargement", &|stop| resize(&from, from.whole(), [0.0, 0.0, 3000.0, 3000.0], 9000, 9000, true, 1, stop)),
        ("a turn", &|stop| turn(&from, from.whole(), &turn_call, 1, stop)),
    ];
    for (what, run) in runs {
        assert_eq!(run(&set).unwrap_err().kind, ErrorKind::Cancelled);
        // (Where the teller got its turn only when all was done, that says nothing: seen on
        // GitHub's Windows Server, 2026-12-25, whose threads wait for up to 180 ms.)
        let mark = Duration::from_millis(50);
        tries::tried(what, 1, || {
            let stop = AtomicI32::new(0);
            let (result, told, back) = std::thread::scope(|s| {
                let teller = s.spawn(|| {
                    std::thread::sleep(Duration::from_millis(30));
                    stop.store(1, Ordering::Relaxed);
                    Instant::now()
                });
                let result = run(&stop);
                let back = Instant::now();
                let told = teller.join().unwrap();
                (result.map(|_| ()), told, back)
            });
            match result {
                Ok(()) => return Err(tries::raced("done before the stop")),
                Err(e) => assert_eq!(e.kind, ErrorKind::Cancelled, "{what}"),
            }
            let late = back.saturating_duration_since(told);
            println!("{what}: back {:.1} ms after the stop", late.as_secs_f64() * 1000.0);
            match late < mark || late < mark.mul_f64(tries::allowed(1)) {
                true => Ok(()),
                false => Err(tries::Miss::from(format!("{late:?} instead of {mark:?}"))),
            }
        });
    }
}

/// (In a process of its own: such a request, refused while a page or a picture that can't be
/// refused is made, stops all work there is, also that of the tests beside it. So on three of
/// GitHub's machines, 2026-12-28.)
#[test]
fn memory_that_is_not_there_is_an_error() {
    let mut run = std::process::Command::new(std::env::current_exe().unwrap());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut run, 0x0800_0000); // CREATE_NO_WINDOW
    let out = run.args(["--exact", "--ignored", "rich::resize::tests::asked_for_what_is_not_there"]).output().unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && said.contains(" 1 passed"), "{said}{}", String::from_utf8_lossy(&out.stderr));
}

#[test]
#[ignore = "may stop all work: memory_that_is_not_there_is_an_error runs it"]
fn asked_for_what_is_not_there() {
    let from = mixed(9, 9, (true, 16), 0);
    let part = [0.0, 0.0, 9.0, 9.0];
    // 32 TB, and more than there are addresses.
    for (w, h) in [(2_000_000, 2_000_000), (4_000_000_000, 4_000_000_000)] {
        assert_eq!(resize(&from, from.whole(), part, w, h, false, 4, &GO).unwrap_err().kind, ErrorKind::Memory);
        assert_eq!(resized(&from, from.whole(), w, h, false, 4, &GO).unwrap_err().kind, ErrorKind::Memory);
    }
    assert_eq!(Picture::blank(2_000_000, 2_000_000, true, 32).unwrap_err().kind, ErrorKind::Memory);
}

#[test]
fn impossible_calls_are_refused() {
    let from = mixed(9, 9, (true, 16), 0);
    let part = [0.0, 0.0, 9.0, 9.0];
    let refused = |r: Result<Picture, Error>| assert_eq!(r.unwrap_err().kind, ErrorKind::Value);
    refused(resize(&from, from.whole(), part, 0, 5, false, 4, &GO));
    refused(resize(&from, from.whole(), part, 5, 0, false, 4, &GO));
    for bad in [[f64::NAN, 0.0, 9.0, 9.0], [0.0, 0.0, 9.1, 9.0], [-1.0, 0.0, 3.0, 3.0], [0.0, 0.0, 0.0, 3.0], [9.0, 0.0, 1e-7, 3.0], [0.0, 0.0, f64::INFINITY, 1.0]] {
        refused(resize(&from, from.whole(), bad, 5, 5, false, 4, &GO));
    }
    for area in [[0, 0, 0, 5], [5, 5, 5, 5], [u32::MAX, 0, 2, 2], [0, 0, 10, 9]] {
        refused(resize(&from, area, [0.0, 0.0, 1.0, 1.0], 5, 5, false, 4, &GO));
        refused(resized(&from, area, 5, 5, false, 4, &GO));
    }
    let short = Picture { samples: Samples::U16(vec![0; 9 * 9 * 4 - 1]), ..from.clone() };
    refused(resize(&short, short.whole(), part, 5, 5, false, 4, &GO));
    for m in [[f64::NAN; 6], [1e9, 0.0, 0.0, 0.0, 1.0, 0.0]] {
        refused(turn(&from, from.whole(), &AffineCall { src: (9, 9), w: 5, h: 5, matrix: m }, 1, &GO));
    }
    assert_eq!(turned(&from, [500.0, 500.0, 5.0, 5.0], 10.0, 3, 3, false, 1, &GO).unwrap_err().reason, geometry::OUTSIDE);
}

/// Made smaller and then turned, or bigger one way and smaller the other: two
/// steps, with nothing rounded in between, but clipped as samples are.
#[test]
fn two_steps_stay_close_too() {
    for kind in KINDS {
        let from = mixed(97, 61, kind, 4);
        let mut most = 0f64;
        for (what, got, small, call) in [
            {
                let (b, angle) = ([48.0, 30.0, 60.0, 40.0], 7.0);
                let plan = geometry::turned_plan(97, 61, b, angle, 33, 22, true).unwrap();
                ("turned", turned(&from, b, angle, 33, 22, true, 2, &GO).unwrap(), plan.resize.unwrap(), plan.affine)
            },
            {
                let plan = geometry::resized_plan(97, 61, 40, 150, false);
                ("one side each", resized(&from, from.whole(), 40, 150, false, 2, &GO).unwrap(), plan.resize.unwrap(), plan.affine.unwrap())
            },
        ] {
            let [_, _, w, h] = small.region;
            let part = small.crop.unwrap_or([0.0, 0.0, w as f64, h as f64]);
            let mid = reference(&from, small.region, part, small.w, small.h, small.linear);
            let held = |v: f64| if kind.1 == 32 { v } else { v.clamp(0.0, 1.0) };
            let c = from.channels();
            let mid = picture(small.w, small.h, (kind.0, 32), |x, y, k| held(mid[(y * small.w + x) as usize][k]));
            assert_eq!(mid.channels(), c);
            let d = off(&got, &turned_reference(&mid, mid.whole(), &call));
            assert!(d.0 <= 1.0 && d.1 <= 1.0, "{kind:?} {what}: {d:?}");
            most = most.max(d.0);
        }
        println!("{kind:?}: at most {most:.3} levels");
    }
}

/// The marks' times: `cargo test --release -p dfv_engine --lib -- --ignored
/// --nocapture rich_times`, in a process of its own.
#[test]
#[ignore = "a timing run"]
fn rich_times() {
    let (w, h) = (5200u32, 3464u32);
    let threads: Vec<usize> = std::env::var("DFV_RICH_THREADS").ok().map(|v| v.split(',').map(|v| v.parse().unwrap()).collect()).unwrap_or(vec![16, 4, 2, 1]);
    let time = |what: &str, run: &dyn Fn(usize) -> Result<Picture, Error>| {
        let mut line = format!("{what:<38}");
        for &t in &threads {
            let mut ms: Vec<f64> = (0..7)
                .map(|_| {
                    let start = Instant::now();
                    let made = run(t).unwrap();
                    let ms = start.elapsed().as_secs_f64() * 1000.0;
                    drop(made);
                    ms
                })
                .collect();
            ms.sort_by(f64::total_cmp);
            line += &format!("  {t:>2} threads {:6.1} ms ({:.1})", ms[3], ms[0]);
        }
        println!("{line}");
    };
    println!("{:?}; medians of 7 (and the best)", Simd::best());
    for kind in KINDS {
        let from = mixed(w, h, kind, 3);
        let whole = [0.0, 0.0, w as f64, h as f64];
        let half = |linear: bool| move |t: usize, from: &Picture| resize(from, from.whole(), whole, w / 2, h / 2, linear, t, &GO);
        time(&format!("{kind:?} to half"), &|t| half(false)(t, &from));
        time(&format!("{kind:?} to half, linear"), &|t| half(true)(t, &from));
        if kind == (true, 16) {
            time("  to a tenth", &|t| resize(&from, from.whole(), whole, w / 10, h / 10, false, t, &GO));
            time("  a quarter of it, twice as big", &|t| resized(&from, [1000, 1000, w / 2, h / 2], w, h, false, t, &GO));
            time("  turned by 3.4", &|t| turned(&from, [2600.0, 1732.0, 4900.0, 3100.0], 3.4, 4900, 3100, false, t, &GO));
            time("  copied", &|t| resized(&from, from.whole(), w, h, false, t, &GO));
        }
        if kind == (false, 8) {
            let Samples::U8(rgb) = &from.samples else { unreachable!() };
            let view = View { data: rgb, stride: w as usize * 3, w, h };
            let as_picture = |v: Vec<u8>| Ok(Picture { width: 0, height: 0, alpha: false, samples: Samples::U8(v) });
            time("  the plain road to half", &|t| as_picture(geometry::native_resized(&view, w / 2, h / 2, false, t, &GO).unwrap()));
            time("  the plain road to half, linear", &|t| as_picture(geometry::native_resized(&view, w / 2, h / 2, true, t, &GO).unwrap()));
        }
    }
}
