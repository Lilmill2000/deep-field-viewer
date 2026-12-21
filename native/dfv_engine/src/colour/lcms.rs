//! LittleCMS 2.19's own 8-bit roads from a profile to its built-in sRGB, as
//! Pillow's `ImageCms.buildTransform(..., "RGB"/"L", "RGB",
//! RELATIVE_COLORIMETRIC)` takes them (flags 0), for the two kinds of
//! profile nearly every picture carries:
//!
//! - **RGB matrix-shaper** (three colorants and three curves, no A2B
//!   table): `OptimizeMatrixShaper` (cmsopt.c). The input curves sampled at
//!   256 points into 1.14 fixed point, one 3x3 matrix in 1.14, and the
//!   output curves sampled at 16385 points and rounded to 8 bits. When the
//!   matrix comes out as the identity, `OptimizeByJoiningCurves` instead:
//!   both curves joined into a 4096-point 16-bit table.
//! - **Grey** (one curve): no matrix-shaper road exists for one channel, so
//!   LittleCMS resamples the whole pipeline into a 33-point 16-bit table
//!   (`OptimizeByResampling`, `_cmsReasonableGridpointsByColorspace`) and
//!   interpolates (`Eval1Input`). Near black on a linear grey this is up to
//!   7 levels from the exact answer, which is what Python shows and saves.
//!
//! The profile's colorants and curves come from moxcms's parse. The sRGB end
//! is LittleCMS's `cmsCreate_sRGBProfile`: Rec. 709 primaries and D65,
//! Bradford-adapted to D50, and the IEC 61966-2.1 curve. libvips does the
//! same with its own sRGB profile (within 1 level of this one on every
//! fixture).

use moxcms::{ColorProfile, ToneReprCurve};

type Mat = [[f64; 3]; 3];

const MATRIX_DET_TOLERANCE: f64 = 0.0001;
const D50: [f64; 3] = [0.9642, 1.0, 0.8249];

/// `_cmsQuickSaturateWord`.
fn sat_word(d: f64) -> u16 {
    let d = d + 0.5;
    if d <= 0.0 {
        0
    } else if d >= 65535.0 {
        0xFFFF
    } else {
        d.floor() as u16
    }
}

/// `FROM_16_TO_8`.
fn to8(w: u16) -> u8 {
    ((w as u32 * 65281 + 8_388_608) >> 24) as u8
}

/// `FROM_8_TO_16`.
fn to16(b: u8) -> u16 {
    (b as u16) << 8 | b as u16
}

/// `_cmsToFixedDomain`.
fn to_fixed_domain(a: i32) -> i32 {
    a + ((a + 0x7FFF) / 0xFFFF)
}

/// `LinearInterp`.
fn linear_interp(a: i32, l: i32, h: i32) -> u16 {
    let dif = (h - l) * a + 0x8000;
    ((dif >> 16) + l) as u16
}

/// `LinLerp1D` on a 16-bit table.
fn lerp16(table: &[u16], v: u16) -> u16 {
    let domain = table.len() as i32 - 1;
    if v == 0xFFFF || domain == 0 {
        return table[domain as usize];
    }
    let val3 = to_fixed_domain(domain * v as i32);
    let cell0 = (val3 >> 16) as usize;
    let rest = val3 & 0xFFFF;
    linear_interp(rest, table[cell0] as i32, table[cell0 + 1] as i32)
}

/// A tone curve as LittleCMS holds it.
#[derive(Clone, Debug)]
pub(super) enum Curve {
    /// cmsBuildParametricToneCurve(type, params); type < 0 is the inverse.
    Para(i32, [f64; 7]),
    /// A 16-bit table (`curv` with more than one entry).
    Table(Vec<u16>),
}

impl Curve {
    /// `Type_Curve_Read` / `Type_ParametricCurve_Read` of what moxcms read;
    /// None for a curve this port does not know.
    pub(super) fn from_moxcms(c: &ToneReprCurve) -> Option<Curve> {
        let mut p = [0f64; 7];
        match c {
            ToneReprCurve::Lut(t) if t.is_empty() => {
                p[0] = 1.0;
                Some(Curve::Para(1, p))
            }
            ToneReprCurve::Lut(t) if t.len() == 1 => {
                p[0] = t[0] as f64 / 256.0; // u8Fixed8
                Some(Curve::Para(1, p))
            }
            ToneReprCurve::Lut(t) => Some(Curve::Table(t.clone())),
            ToneReprCurve::Parametric(params) => {
                let ty = match params.len() {
                    1 => 1,
                    3 => 2,
                    4 => 3,
                    5 => 4,
                    7 => 5,
                    _ => return None,
                };
                for (d, &s) in p.iter_mut().zip(params) {
                    *d = s as f64;
                }
                Some(Curve::Para(ty, p))
            }
        }
    }

    /// LittleCMS's sRGB curve (`Build_sRGBGamma`), reversed.
    fn srgb_reversed() -> Curve {
        Curve::Para(-4, [2.4, 1.0 / 1.055, 0.055 / 1.055, 1.0 / 12.92, 0.04045, 0.0, 0.0])
    }

    /// `DefaultEvalParametricFn` for the types used here.
    fn para(ty: i32, p: &[f64; 7], r: f64) -> f64 {
        match ty {
            1 => {
                if r < 0.0 {
                    if (p[0] - 1.0).abs() < MATRIX_DET_TOLERANCE {
                        r
                    } else {
                        0.0
                    }
                } else {
                    r.powf(p[0])
                }
            }
            2 => {
                if p[1].abs() < MATRIX_DET_TOLERANCE {
                    return 0.0;
                }
                let disc = -p[2] / p[1];
                if r >= disc {
                    let e = p[1] * r + p[2];
                    if e > 0.0 {
                        e.powf(p[0])
                    } else {
                        0.0
                    }
                } else {
                    0.0
                }
            }
            3 => {
                if p[1].abs() < MATRIX_DET_TOLERANCE {
                    return 0.0;
                }
                let disc = (-p[2] / p[1]).max(0.0);
                if r >= disc {
                    let e = p[1] * r + p[2];
                    if e > 0.0 {
                        e.powf(p[0]) + p[3]
                    } else {
                        0.0
                    }
                } else {
                    p[3]
                }
            }
            4 => {
                if r >= p[4] {
                    let e = p[1] * r + p[2];
                    if e > 0.0 {
                        e.powf(p[0])
                    } else {
                        0.0
                    }
                } else {
                    r * p[3]
                }
            }
            5 => {
                if r >= p[4] {
                    let e = p[1] * r + p[2];
                    if e > 0.0 {
                        e.powf(p[0]) + p[5]
                    } else {
                        p[5]
                    }
                } else {
                    r * p[3] + p[6]
                }
            }
            -4 => {
                let e = p[1] * p[4] + p[2];
                let disc = if e < 0.0 { 0.0 } else { e.powf(p[0]) };
                if r >= disc {
                    if p[0].abs() < MATRIX_DET_TOLERANCE || p[1].abs() < MATRIX_DET_TOLERANCE {
                        0.0
                    } else {
                        (r.powf(1.0 / p[0]) - p[2]) / p[1]
                    }
                } else if p[3].abs() < MATRIX_DET_TOLERANCE {
                    0.0
                } else {
                    r / p[3]
                }
            }
            _ => unreachable!(),
        }
    }

    /// `cmsEvalToneCurveFloat`.
    fn eval(&self, v: f32) -> f32 {
        match self {
            Curve::Para(ty, p) => Curve::para(*ty, p, v as f64) as f32,
            Curve::Table(t) => {
                let w = sat_word(v as f64 * 65535.0);
                (lerp16(t, w) as f64 / 65535.0) as f32
            }
        }
    }

    /// Whether the curve gives finite numbers over 0..=1 (LittleCMS would
    /// carry infinities and NaNs through its tables in ways not ported).
    fn tame(&self) -> bool {
        (0..=64).all(|i| self.eval(i as f32 / 64.0).is_finite())
    }
}

fn mul(a: &Mat, b: &Mat) -> Mat {
    let mut r = [[0f64; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            r[i][j] = (0..3).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    r
}

fn mul_vec(a: &Mat, v: [f64; 3]) -> [f64; 3] {
    [0, 1, 2].map(|i| a[i][0] * v[0] + a[i][1] * v[1] + a[i][2] * v[2])
}

/// `_cmsMAT3inverse`.
fn inverse(a: &Mat) -> Option<Mat> {
    let c0 = a[1][1] * a[2][2] - a[1][2] * a[2][1];
    let c1 = -a[1][0] * a[2][2] + a[1][2] * a[2][0];
    let c2 = a[1][0] * a[2][1] - a[1][1] * a[2][0];
    let det = a[0][0] * c0 + a[0][1] * c1 + a[0][2] * c2;
    if det.abs() < MATRIX_DET_TOLERANCE {
        return None;
    }
    Some([
        [c0 / det, (a[0][2] * a[2][1] - a[0][1] * a[2][2]) / det, (a[0][1] * a[1][2] - a[0][2] * a[1][1]) / det],
        [c1 / det, (a[0][0] * a[2][2] - a[0][2] * a[2][0]) / det, (a[0][2] * a[1][0] - a[0][0] * a[1][2]) / det],
        [c2 / det, (a[0][1] * a[2][0] - a[0][0] * a[2][1]) / det, (a[0][0] * a[1][1] - a[0][1] * a[1][0]) / det],
    ])
}

fn xyy_to_xyz(x: f64, y: f64, big_y: f64) -> [f64; 3] {
    [x / y * big_y, big_y, (1.0 - x - y) / y * big_y]
}

/// `_cmsAdaptationMatrix(NULL (Bradford), from, to)`.
fn bradford(from: [f64; 3], to: [f64; 3]) -> Mat {
    let cone: Mat = [[0.8951, 0.2664, -0.1614], [-0.7502, 1.7135, 0.0367], [0.0389, -0.0685, 1.0296]];
    let s = mul_vec(&cone, from);
    let d = mul_vec(&cone, to);
    let diag: Mat = [[d[0] / s[0], 0.0, 0.0], [0.0, d[1] / s[1], 0.0], [0.0, 0.0, d[2] / s[2]]];
    mul(&inverse(&cone).unwrap(), &mul(&diag, &cone))
}

/// The colorants of `cmsCreate_sRGBProfile` (`_cmsBuildRGB2XYZtransferMatrix`
/// with Rec. 709 primaries and D65, then `_cmsAdaptMatrixToD50`).
fn srgb_colorants() -> Mat {
    let (xn, yn) = (0.3127, 0.3290);
    let [(xr, yr), (xg, yg), (xb, yb)] = [(0.64, 0.33), (0.30, 0.60), (0.15, 0.06)];
    let prim: Mat = [[xr, xg, xb], [yr, yg, yb], [1.0 - xr - yr, 1.0 - xg - yg, 1.0 - xb - yb]];
    let coef = mul_vec(&inverse(&prim).unwrap(), [xn / yn, 1.0, (1.0 - xn - yn) / yn]);
    let m: Mat = [
        [coef[0] * xr, coef[1] * xg, coef[2] * xb],
        [coef[0] * yr, coef[1] * yg, coef[2] * yb],
        [coef[0] * (1.0 - xr - yr), coef[1] * (1.0 - xg - yg), coef[2] * (1.0 - xb - yb)],
    ];
    mul(&bradford(xyy_to_xyz(xn, yn, 1.0), D50), &m)
}

/// `DOUBLE_TO_1FIXED14`.
fn fixed14(x: f64) -> i32 {
    (x * 16384.0 + 0.5).floor() as i32
}

/// A finished 8-bit transform, as LittleCMS would run it.
pub(super) enum Lcms {
    /// MatShaperEval16.
    MatShaper { shaper1: [[i32; 256]; 3], mat: [[i32; 3]; 3], shaper2: Box<[[u8; 16385]; 3]> },
    /// FastEvaluateCurves8, then 16 to 8 bits.
    Curves(Box<[[u8; 256]; 3]>),
}

impl Lcms {
    /// The road LittleCMS takes for an RGB matrix-shaper profile, or None
    /// where this port does not follow it.
    pub(super) fn rgb(p: &ColorProfile) -> Option<Lcms> {
        let curves: Vec<Curve> = [&p.red_trc, &p.green_trc, &p.blue_trc]
            .iter()
            .map(|c| c.as_ref().and_then(Curve::from_moxcms))
            .collect::<Option<_>>()?;
        if !curves.iter().all(Curve::tame) {
            return None;
        }
        let (r, g, b) = (p.red_colorant, p.green_colorant, p.blue_colorant);
        let cin: Mat = [[r.x, g.x, b.x], [r.y, g.y, b.y], [r.z, g.z, b.z]];
        let res = mul(&inverse(&srgb_colorants())?, &cin);
        if res.iter().flatten().any(|v| !v.is_finite() || v.abs() > 1000.0) {
            return None;
        }
        let out = Curve::srgb_reversed();
        // PreOptimize: a product within 1e-5 of the identity is dropped,
        // leaving curves only (isFloatMatrixIdentity).
        let identity = (0..3).all(|i| (0..3).all(|j| (res[i][j] - if i == j { 1.0 } else { 0.0 }).abs() < 0.00001));
        if identity {
            let mut tables = Box::new([[0u8; 256]; 3]);
            for (c, curve) in curves.iter().enumerate() {
                let joined: Vec<u16> = (0..4096)
                    .map(|i| {
                        let x = (i as f64 / 4095.0) as f32;
                        sat_word(out.eval(curve.eval(x)) as f64 * 65535.0)
                    })
                    .collect();
                for j in 0..256 {
                    tables[c][j] = to8(lerp16(&joined, to16(j as u8)));
                }
            }
            return Some(Lcms::Curves(tables));
        }
        let mut shaper1 = [[0i32; 256]; 3];
        for (c, curve) in curves.iter().enumerate() {
            for i in 0..256 {
                let y = curve.eval((i as f64 / 255.0) as f32);
                shaper1[c][i] = if (y as f64) < 131072.0 { fixed14(y as f64) } else { 0x7FFF_FFFF };
            }
        }
        let mut shaper2 = Box::new([[0u8; 16385]; 3]);
        for i in 0..16385 {
            let v = out.eval((i as f64 / 16384.0) as f32).clamp(0.0, 1.0);
            let b = to8(sat_word(v as f64 * 65535.0));
            for s in shaper2.iter_mut() {
                s[i] = b;
            }
        }
        let mat = [0, 1, 2].map(|i| [0, 1, 2].map(|j| fixed14(res[i][j])));
        Some(Lcms::MatShaper { shaper1, mat, shaper2 })
    }

    /// The road for a grey profile on a grey picture: a 256-entry table.
    pub(super) fn grey(p: &ColorProfile) -> Option<[[u8; 3]; 256]> {
        let curve = p.gray_trc.as_ref().and_then(Curve::from_moxcms)?;
        if !curve.tame() {
            return None;
        }
        // Grey to XYZ (D50 white times Y), XYZ to sRGB: the scale each
        // channel gets.
        let inv = inverse(&srgb_colorants())?;
        let scale = mul_vec(&inv, D50);
        let out = Curve::srgb_reversed();
        const GRID: usize = 33;
        let mut nodes = [[0u16; 3]; GRID];
        for (k, node) in nodes.iter_mut().enumerate() {
            let input = sat_word(k as f64 * 65535.0 / (GRID - 1) as f64);
            let y = curve.eval((input as f64 / 65535.0) as f32);
            for c in 0..3 {
                let v = (y as f64 * scale[c]) as f32;
                node[c] = sat_word(out.eval(v) as f64 * 65535.0);
            }
        }
        // FixWhiteMisalignment: white in gives white out.
        nodes[GRID - 1] = [0xFFFF; 3];
        let mut table = [[0u8; 3]; 256];
        for (g, entry) in table.iter_mut().enumerate() {
            let input = to16(g as u8);
            let (k0, k1, rk) = if input == 0xFFFF {
                (GRID - 1, GRID - 1, 0)
            } else {
                let fk = to_fixed_domain(input as i32 * (GRID as i32 - 1));
                ((fk >> 16) as usize, (fk >> 16) as usize + 1, fk & 0xFFFF)
            };
            for c in 0..3 {
                entry[c] = to8(linear_interp(rk, nodes[k0][c] as i32, nodes[k1][c] as i32));
            }
        }
        Some(table)
    }

    /// Convert 8-bit BGRX pixels (4 bytes each, the fourth left as it is)
    /// in place: `run` on another layout (the viewer's back buffer).
    pub(super) fn run_bgrx(&self, px: &mut [u8]) {
        match self {
            Lcms::Curves(t) => {
                for p in px.chunks_exact_mut(4) {
                    p[0] = t[2][p[0] as usize];
                    p[1] = t[1][p[1] as usize];
                    p[2] = t[0][p[2] as usize];
                }
            }
            Lcms::MatShaper { shaper1, mat, shaper2 } => {
                for p in px.chunks_exact_mut(4) {
                    let r = shaper1[0][p[2] as usize];
                    let g = shaper1[1][p[1] as usize];
                    let b = shaper1[2][p[0] as usize];
                    for c in 0..3 {
                        let m = mat[c];
                        let l = m[0]
                            .wrapping_mul(r)
                            .wrapping_add(m[1].wrapping_mul(g))
                            .wrapping_add(m[2].wrapping_mul(b))
                            .wrapping_add(0x2000)
                            >> 14;
                        p[2 - c] = shaper2[c][l.clamp(0, 16384) as usize];
                    }
                }
            }
        }
    }

    /// Convert 8-bit RGB pixels in place.
    pub(super) fn run(&self, rgb: &mut [u8]) {
        match self {
            Lcms::Curves(t) => {
                for px in rgb.chunks_exact_mut(3) {
                    for c in 0..3 {
                        px[c] = t[c][px[c] as usize];
                    }
                }
            }
            Lcms::MatShaper { shaper1, mat, shaper2 } => {
                for px in rgb.chunks_exact_mut(3) {
                    let r = shaper1[0][px[0] as usize];
                    let g = shaper1[1][px[1] as usize];
                    let b = shaper1[2][px[2] as usize];
                    for c in 0..3 {
                        let m = mat[c];
                        // C int arithmetic (wraps where LittleCMS's would).
                        let l = m[0]
                            .wrapping_mul(r)
                            .wrapping_add(m[1].wrapping_mul(g))
                            .wrapping_add(m[2].wrapping_mul(b))
                            .wrapping_add(0x2000)
                            >> 14;
                        px[c] = shaper2[c][l.clamp(0, 16384) as usize];
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conversions_like_littlecms() {
        assert_eq!(to8(0xFFFF), 255);
        assert_eq!(to8(to16(128)), 128);
        assert_eq!(sat_word(-1.0), 0);
        assert_eq!(sat_word(70000.0), 0xFFFF);
        assert_eq!(sat_word(1.5), 2);
    }

    #[test]
    fn srgb_colorants_sum_to_d50() {
        let m = srgb_colorants();
        for (i, w) in D50.iter().enumerate() {
            assert!((m[i].iter().sum::<f64>() - w).abs() < 1e-9, "{i}");
        }
    }

    #[test]
    fn srgb_curve_round_trip() {
        let out = Curve::srgb_reversed();
        let fwd = Curve::Para(4, [2.4, 1.0 / 1.055, 0.055 / 1.055, 1.0 / 12.92, 0.04045, 0.0, 0.0]);
        for i in 0..=100 {
            let x = i as f32 / 100.0;
            assert!((out.eval(fwd.eval(x)) - x).abs() < 1e-5, "{x}");
        }
    }
}
