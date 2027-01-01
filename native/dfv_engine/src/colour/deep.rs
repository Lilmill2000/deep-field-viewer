//! The conversion to sRGB for more than 8 bits a channel (P6-E5): `ToSrgb`'s
//! own stages (`pipe`), with its numbers and its choices, so that a picture's
//! two versions differ by rounding only. LittleCMS's curves and matrix are
//! worked out in floats instead of its 8-bit tables; its grids are read
//! between their nodes at 16 bits.
//!
//! Floats may be brighter than white and stay so: a curve that is a table goes
//! on past its end as the power it ends with, and black is mirrored.

use super::lcms::Grid;
use super::pipe::{self, Curve, Parts};
use super::{lcms_header, plan_saving, stages, How};
use crate::error::Error;
use crate::rich::resize::{to_linear, to_srgb, to_srgb16};

/// A conversion of a picture's numbers to sRGB, made once per picture.
pub struct Deep(To);

enum To {
    /// (`How::Same`)
    Same,
    /// A grey profile on a grey picture: the first channel through this table.
    Grey(Vec<[u16; 3]>),
    Shaper(Box<([Shape; 3], [[f32; 3]; 3])>),
    Grid(Option<[Vec<u16>; 3]>, Box<Grid>),
}

/// `plan_saving`'s conversion for 16 bits and floats. (Asked for when it says
/// that there is one.)
pub fn plan_deep(icc: Option<&[u8]>, grey: bool) -> Result<Deep, Error> {
    let how = plan_saving(icc, grey)?.map(|t| t.how);
    let (Some(icc), Some(How::Lcms(_) | How::Grey(_))) = (icc, &how) else { return Ok(Deep(To::Same)) };
    let head = lcms_header(icc).ok_or_else(|| Error::internal("a profile that was read before"))?;
    let stages = stages(icc, &head)?;
    if let Some(How::Grey(_)) = how {
        return Ok(Deep(To::Grey(pipe::grey16(stages))));
    }
    Ok(Deep(match pipe::parts(stages) {
        Parts::Shaper(curves, m) => {
            let first = Shape::new(curves[0].clone());
            let other = |c: &Curve| if *c == curves[0] { first.clone() } else { Shape::new(c.clone()) };
            let all = [first.clone(), other(&curves[1]), other(&curves[2])];
            To::Shaper(Box::new((all, m.map(|r| r.map(|v| v as f32)))))
        }
        Parts::Grid(curves, grid) => To::Grid(curves, grid),
    }))
}

/// A curve to light at every level of 16 bits, and how it goes on past them.
#[derive(Clone)]
struct Shape {
    levels: std::sync::Arc<Vec<f32>>,
    curve: Curve,
    /// The power that a table ends with.
    power: f32,
}

impl Shape {
    fn new(curve: Curve) -> Shape {
        let levels: Vec<f32> = (0..=u16::MAX).map(|v| curve.eval((v as f64 / 65535.0) as f32)).collect();
        // (Over a 64th of the curve: a table's own steps are rounded.)
        let (end, before) = (levels[65535], levels[65535 - 1024]);
        let power = if before > 0.0 && end > before { (end / before).ln() / (65535.0f32 / 64511.0).ln() } else { 1.0 };
        Shape { levels: levels.into(), curve, power }
    }

    fn level(&self, v: u16) -> f32 {
        self.levels[v as usize]
    }

    fn at(&self, v: f32) -> f32 {
        let a = v.abs();
        let light = if a <= 1.0 {
            let at = a * 65535.0;
            let i = (at as usize).min(65534);
            self.levels[i] + (self.levels[i + 1] - self.levels[i]) * (at - i as f32)
        } else if let Curve::Para(..) = self.curve {
            self.curve.eval(a)
        } else {
            self.levels[65535] * a.powf(self.power)
        };
        light.copysign(v)
    }
}

/// Pixels converted at a time.
const LINE: usize = 512;

impl Deep {
    /// Convert pixels of `channels` samples in place: RGB, or RGBA whose
    /// opacity stays.
    pub fn convert(&self, px: &mut [u16], channels: usize) {
        match &self.0 {
            To::Same => {}
            To::Grey(table) => px.chunks_exact_mut(channels).for_each(|p| {
                let to = table[p[0] as usize];
                p[..3].copy_from_slice(&to);
            }),
            To::Shaper(s) => {
                let (curves, m) = &**s;
                let mut line = [0f32; LINE * 4];
                for px in px.chunks_mut(LINE * channels) {
                    let line = &mut line[..px.len()];
                    for (p, l) in px.chunks_exact(channels).zip(line.chunks_exact_mut(channels)) {
                        let light = by(m, [curves[0].level(p[0]), curves[1].level(p[1]), curves[2].level(p[2])]);
                        l[..3].copy_from_slice(&light);
                        if let (Some(l), Some(&a)) = (l.get_mut(3), p.get(3)) {
                            *l = a as f32 / 65535.0;
                        }
                    }
                    to_srgb16(line, channels == 4, px);
                }
            }
            To::Grid(curves, grid) => {
                for p in px.chunks_exact_mut(channels) {
                    let to = pipe::through(curves, grid, [p[0], p[1], p[2]]);
                    p[..3].copy_from_slice(&to);
                }
            }
        }
    }

    /// The same for floats, 1.0 for white: to sRGB's display values, or to its
    /// light.
    pub fn convert_floats(&self, px: &mut [f32], channels: usize, light: bool) {
        let level = |v: f32| (v.clamp(0.0, 1.0) * 65535.0 + 0.5) as u16;
        let of = |to: [u16; 3]| to.map(|v| v as f32 / 65535.0).map(|v| if light { to_linear(v) } else { v });
        for p in px.chunks_exact_mut(channels) {
            let to = match &self.0 {
                To::Same => {
                    return if light {
                        curve(px, channels, light_of);
                    }
                }
                To::Grey(table) => of(table[level(p[0]) as usize]),
                To::Shaper(s) => {
                    let (curves, m) = &**s;
                    let lit = by(m, [curves[0].at(p[0]), curves[1].at(p[1]), curves[2].at(p[2])]);
                    if light { lit } else { lit.map(to_srgb) }
                }
                To::Grid(curves, grid) => of(pipe::through(curves, grid, [level(p[0]), level(p[1]), level(p[2])])),
            };
            p[..3].copy_from_slice(&to);
        }
    }
}

#[inline(always)]
fn by(m: &[[f32; 3]; 3], v: [f32; 3]) -> [f32; 3] {
    m.map(|r| r[0] * v[0] + r[1] * v[1] + r[2] * v[2])
}

// -- sRGB's curve for floats -----------------------------------------------------------

/// Light becomes sRGB's display values, in place: right to a float's last digit
/// or the one before, so that the way there and back ends where it began.
/// Brighter than white goes on by the same curve, below black it is mirrored.
pub(crate) fn shown(px: &mut [f32], channels: usize) {
    curve(px, channels, |v| if v <= 0.0031308 { v * 12.92 } else { 1.055 * power(v, 1.0 / 2.4) - 0.055 });
}

/// The way back.
#[inline(always)]
fn light_of(v: f64) -> f64 {
    // (Where the two parts of the way there meet.)
    if v <= 0.0031308 * 12.92 { v / 12.92 } else { power((v + 0.055) / 1.055, 2.4) }
}

/// `f` for the colours of `px`, their size; what isn't a number stays that.
#[inline(always)]
fn curve(px: &mut [f32], channels: usize, f: impl Fn(f64) -> f64) {
    let mut were = [0f32; LINE * 4];
    for px in px.chunks_mut(LINE * channels) {
        let were = &mut were[..px.len()];
        were.copy_from_slice(px);
        for (v, &was) in px.iter_mut().zip(&*were) {
            let to = (f(was.abs() as f64) as f32).copysign(was);
            *v = if was.is_finite() { to } else { was };
        }
        if channels == 4 {
            for (p, were) in px.chunks_exact_mut(4).zip(were.chunks_exact(4)) {
                p[3] = were[3];
            }
        }
    }
}

/// `x` to the power `y`, for x over 0 (else some number): `rich::resize`'s, right
/// to 1e-11 of the value.
#[inline(always)]
fn power(x: f64, y: f64) -> f64 {
    const HALF: u64 = 0x3FE6_A09E_667F_3BCD; // the square root of a half
    const ROUND: f64 = 6_755_399_441_055_744.0; // 1.5 * 2^52: a sum with it holds the nearest whole number
    let bits = x.to_bits();
    // x = m * 2^e with m from sqrt(1/2) to sqrt(2). (`e` by way of its bits: AVX2
    // and SSE2 have no such step for 64 bits.)
    let up = bits.wrapping_sub(HALF).wrapping_add(1024 << 52) >> 52;
    let e = f64::from_bits(up | 0x4330_0000_0000_0000) - 4_503_599_627_370_496.0 - 1024.0;
    let m = f64::from_bits(bits.wrapping_sub(up.wrapping_sub(1024) << 52));
    let t = (m - 1.0) / (m + 1.0);
    let u = t * t;
    let series = 1.0 + u * (1.0 / 3.0 + u * (1.0 / 5.0 + u * (1.0 / 7.0 + u * (1.0 / 9.0 + u * (1.0 / 11.0 + u * (1.0 / 13.0 + u / 15.0))))));
    let p = (e + t * series * (2.0 / std::f64::consts::LN_2)) * y;
    let n = p + ROUND;
    let f = (p - (n - ROUND)) * std::f64::consts::LN_2;
    let part = 1.0
        + f * (1.0 + f / 2.0 * (1.0 + f / 3.0 * (1.0 + f / 4.0 * (1.0 + f / 5.0 * (1.0 + f / 6.0 * (1.0 + f / 7.0 * (1.0 + f / 8.0 * (1.0 + f / 9.0 * (1.0 + f / 10.0)))))))));
    part * f64::from_bits(n.to_bits().wrapping_sub(ROUND.to_bits()).wrapping_add(1023) << 52)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_curve_for_floats_is_srgb_s_and_the_way_back_ends_where_it_began() {
        let mut x = 0x1234_5678u32;
        let mut some = || {
            x = x.wrapping_mul(0x915F_77F5).wrapping_add(0x2C1B_3C6D);
            (x >> 8) as f32 / (1 << 24) as f32
        };
        let mut v: Vec<f32> = (0..400_000).map(|i| some() * [1.0, 0.05, 1e-4, 900.0][i / 4 % 4] * if i % 7 == 0 { -1.0 } else { 1.0 }).collect();
        v.extend([0.0, 1.0, 0.0031308, 0.04045, 1e-30, 1e15, f32::NAN, f32::INFINITY, -1.0, 0.5, 2.0, 1e-12]);
        let mut got = v.clone();
        shown(&mut got, 4);
        for (i, (&v, &g)) in v.iter().zip(&got).enumerate() {
            let a = v.abs() as f64;
            let want = (if a <= 0.0031308 { a * 12.92 } else { 1.055 * a.powf(1.0 / 2.4) - 0.055 }) as f32;
            let want = if i % 4 == 3 || !v.is_finite() { v } else { want.copysign(v) };
            let off = (g.to_bits() as i64 - want.to_bits() as i64).abs();
            assert!(off <= 1 || (g.is_nan() && want.is_nan()), "{v}: {g}, not {want}");
        }
        // From display values to light and back.
        let mut back = v.clone();
        curve(&mut back, 3, light_of);
        let light = back.clone();
        shown(&mut back, 3);
        let off = |i: usize| (back[i].to_bits() as i64 - v[i].to_bits() as i64).abs();
        let finite = || (0..v.len()).filter(|&i| v[i].is_finite() && light[i].is_finite());
        let same = finite().filter(|&i| off(i) == 0).count();
        let worst = finite().max_by_key(|&i| off(i)).unwrap();
        eprintln!("{same} of {} the same bits; the worst {} by {} of its last digit", finite().count(), v[worst], off(worst));
        assert!(off(worst) <= 2 && same * 10 > v.len() * 7);
        assert!(back[v.len() - 6].is_nan() && back[v.len() - 5] == f32::INFINITY);
    }
}
