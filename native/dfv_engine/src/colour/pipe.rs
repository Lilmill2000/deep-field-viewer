//! LittleCMS 2.19's pipelines, from a profile to its built-in sRGB: the
//! stages, their evaluation in floating point, and the optimiser that turns
//! them into a finished 8-bit transform (`lcms::Lcms`), as Pillow's
//! `ImageCms.buildTransform(..., "RGB"/"L", "RGB", RELATIVE_COLORIMETRIC)`
//! gets it (flags 0).
//!
//! Written from LittleCMS's source (cmscnvrt.c, cmsio1.c, cmslut.c,
//! cmsintrp.c, cmsgamma.c, cmsopt.c; reference D2 of PHASE5_DESIGN 9), in
//! its order of operations and its precision (floats between stages, 16
//! bits inside a 16-bit table), because Python's pixels carry its rounding:
//!
//! 1. `link`: the profile's own stages (`_cmsReadInputLUT`: D2B1, else
//!    A2B1, else A2B0, else the grey curve or the colorants and curves), the
//!    step from its connection space to XYZ (`AddConversion`), and the sRGB
//!    end (`BuildRGBOutputMatrixShaper`).
//! 2. `pre_optimize`: pairs that undo each other go, neighbouring matrices
//!    are multiplied.
//! 3. `rgb8`: the first of LittleCMS's four optimisers that takes the
//!    pipeline. Curves alone are joined; curves, matrix, curves become the
//!    matrix-shaper (nearly every picture's profile); the rest (tables) is
//!    sampled into 33 x 33 x 33 nodes after curves made from the grey ramp
//!    (`OptimizeByComputingLinearization`) or, where that ramp is not
//!    usable, without them (`OptimizeByResampling`). `grey8` and `inks16`
//!    are `OptimizeByResampling` for one and four channels.
//!
//! LittleCMS is Marti Maria Saguer's, under the MIT licence beside this file
//! (`LICENSE-LCMS2`), which this folder's port of it carries on.
//!
//! LittleCMS 2.20 (libvips' own copy) builds the same numbers on this way;
//! what differs is which profiles it opens (`icc.rs`, `cmyk.rs`).

use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Mutex;

use super::icc::{is_identity, Icc, No, IDENTITY};
use super::lcms::{
    fixed14, inverse, linear_interp, mul, sat_word, srgb_colorants, to16, to8, to_fixed_domain, Grid, Lcms, D50,
    MATRIX_DET_TOLERANCE,
};
use crate::work::{spread, workers_for_in};

/// LittleCMS's `MAX_ENCODEABLE_XYZ`: XYZ is held divided by this.
pub(super) const MAX_XYZ: f64 = 1.0 + 32767.0 / 32768.0;
/// `cmsMAXCHANNELS`.
const MAX_CHANNELS: usize = 16;
/// `PRELINEARIZATION_POINTS`.
const RAMP: usize = 4096;
/// LittleCMS's "infinities".
pub(super) const PLUS_INF: f32 = 1e22;
pub(super) const MINUS_INF: f32 = -1e22;

type Channels = [f32; MAX_CHANNELS];

// -- Curves -----------------------------------------------------------------------

/// One piece of a segmented curve (`cmsCurveSegment`): `ty` 0 is a sampled
/// one, 6 to 8 are the formulas an `mpet` may hold.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Seg {
    pub(super) x0: f32,
    pub(super) x1: f32,
    pub(super) ty: i32,
    pub(super) params: [f64; 7],
    pub(super) points: Vec<f32>,
}

/// A tone curve as LittleCMS holds it.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Curve {
    /// `cmsBuildParametricToneCurve(type, params)`; type < 0 is the inverse.
    Para(i32, [f64; 7]),
    /// A 16-bit table (`curv` with more than one entry, a table profile's
    /// curves).
    Table(Vec<u16>),
    /// `cmsBuildSegmentedToneCurve`.
    Segs(Vec<Seg>),
}

/// `LinLerp1D` on a 16-bit table.
pub(super) fn lerp16(table: &[u16], v: u16) -> u16 {
    let domain = table.len() as i32 - 1;
    if v == 0xFFFF || domain == 0 {
        return table[domain as usize];
    }
    let val3 = to_fixed_domain(domain * v as i32);
    let cell0 = (val3 >> 16) as usize;
    linear_interp(val3 & 0xFFFF, table[cell0] as i32, table[cell0 + 1] as i32)
}

/// `fclamp`.
fn fclamp(v: f32) -> f32 {
    if v < 1.0e-9 || v.is_nan() {
        0.0
    } else if v > 1.0 {
        1.0
    } else {
        v
    }
}

/// `LinLerp1Dfloat`.
fn lerp_f32(table: &[f32], v: f32) -> f32 {
    let domain = table.len() - 1;
    let v = fclamp(v);
    if v == 1.0 || domain == 0 {
        return table[domain];
    }
    let v = v * domain as f32;
    let (cell0, cell1) = (v.floor() as usize, v.ceil() as usize);
    let rest = v - cell0 as f32;
    table[cell0] + (table[cell1] - table[cell0]) * rest
}

impl Curve {
    /// LittleCMS's sRGB curve (`Build_sRGBGamma`), reversed.
    pub(super) fn srgb_reversed() -> Curve {
        Curve::Para(-4, [2.4, 1.0 / 1.055, 0.055 / 1.055, 1.0 / 12.92, 0.04045, 0.0, 0.0])
    }

    /// `DefaultEvalParametricFn` for the types a profile can hold (1 to 5 in
    /// a `para` or `curv`, 6 to 8 in an `mpet`) and the reversed sRGB one.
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
            6 => {
                let e = p[1] * r + p[2];
                // "On gamma 1.0, don't clamp".
                if p[0] == 1.0 {
                    e + p[3]
                } else if e < 0.0 {
                    p[3]
                } else {
                    e.powf(p[0]) + p[3]
                }
            }
            7 => {
                let e = p[2] * r.powf(p[0]) + p[3];
                if e <= 0.0 {
                    p[4]
                } else {
                    p[1] * e.log10() + p[4]
                }
            }
            8 => p[0] * p[1].powf(p[2] * r + p[3]) + p[4],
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
            _ => unreachable!("curve type {ty}"),
        }
    }

    /// `EvalSegmentedFn`: outside every segment (a NaN too) is "minus
    /// infinity", and either infinity comes out as "plus infinity" (C's
    /// `isinf` is true for both).
    fn segmented(&self, r: f64) -> f64 {
        let ends = |v: f64| if v.is_infinite() { PLUS_INF as f64 } else { v };
        let inside = |x0: f32, x1: f32| r > x0 as f64 && r <= x1 as f64;
        match self {
            Curve::Para(ty, p) if inside(MINUS_INF, PLUS_INF) => ends(Curve::para(*ty, p, r)),
            Curve::Segs(segs) => match segs.iter().rev().find(|s| inside(s.x0, s.x1)) {
                Some(s) if s.ty == 0 => {
                    let at = (r - s.x0 as f64) as f32 / (s.x1 - s.x0);
                    ends(lerp_f32(&s.points, at) as f64)
                }
                Some(s) => ends(Curve::para(s.ty, &s.params, r)),
                None => MINUS_INF as f64,
            },
            _ => MINUS_INF as f64,
        }
    }

    /// `cmsEvalToneCurveFloat`.
    pub(super) fn eval(&self, v: f32) -> f32 {
        match self {
            Curve::Table(t) => (lerp16(t, sat_word(v as f64 * 65535.0)) as f64 / 65535.0) as f32,
            _ => self.segmented(v as f64) as f32,
        }
    }

    /// The end of `ReadSegmentedCurve`: a sampled segment's first point is
    /// the value the curve has where the segment before it ends.
    pub(super) fn fill_implicit_points(&mut self) {
        let n = if let Curve::Segs(segs) = self { segs.len() } else { 0 };
        for i in 0..n {
            let Curve::Segs(segs) = &*self else { return };
            if segs[i].ty != 0 {
                continue;
            }
            let first = self.eval(segs[i].x0);
            if let Curve::Segs(segs) = self {
                segs[i].points[0] = first;
            }
        }
    }
}

// -- Tables with more than one input ---------------------------------------------

/// A table over a grid (`cmsStageAllocCLut16bitGranular` and its float
/// twin): the last input moves quickest, the outputs of a node together.
#[derive(Clone, Debug)]
pub(super) struct Clut<T> {
    grid: Vec<usize>,
    /// Entries from a node to the next along each input (LittleCMS's `opta`,
    /// in input order).
    step: Vec<usize>,
    outputs: usize,
    t: Vec<T>,
}

/// The way from a node to the opposite corner of its cell that LittleCMS's
/// tetrahedral interpolation takes: the inputs in falling order of their
/// rests, the earlier one first where two are equal.
fn way<T: PartialOrd>(rx: T, ry: T, rz: T) -> [usize; 3] {
    if rx >= ry && ry >= rz {
        [0, 1, 2]
    } else if rx >= rz && rz >= ry {
        [0, 2, 1]
    } else if rz >= rx && rx >= ry {
        [2, 0, 1]
    } else if ry >= rx && rx >= rz {
        [1, 0, 2]
    } else if ry >= rz && rz >= rx {
        [1, 2, 0]
    } else {
        [2, 1, 0]
    }
}

impl<T: Copy> Clut<T> {
    pub(super) fn new(grid: Vec<usize>, outputs: usize, t: Vec<T>) -> Clut<T> {
        let mut step = vec![outputs; grid.len()];
        for i in (0..grid.len().saturating_sub(1)).rev() {
            step[i] = step[i + 1] * grid[i + 1];
        }
        debug_assert_eq!(t.len(), step[0] * grid[0]);
        Clut { grid, step, outputs, t }
    }
}

impl Clut<u16> {
    /// The cell of input `k` at `v`: the entry it starts at, the step to
    /// the next node (0 at the very end) and the rest, 16 bits.
    fn cell(&self, k: usize, v: u16) -> (usize, usize, i32) {
        let f = to_fixed_domain(v as i32 * (self.grid[k] as i32 - 1));
        let step = if v == 0xFFFF { 0 } else { self.step[k] };
        ((f >> 16) as usize * self.step[k], step, f & 0xFFFF)
    }

    /// `TetrahedralInterp16` on inputs `from` to `from + 2`, from entry
    /// `base` on.
    fn tetrahedral(&self, from: usize, base: usize, v: &[u16], out: &mut [u16]) {
        let c = [0, 1, 2].map(|k| self.cell(from + k, v[k]));
        let r = c.map(|c| c.2);
        let start = base + c[0].0 + c[1].0 + c[2].0;
        let [a, b, d] = way(r[0], r[1], r[2]);
        let (p1, p2) = (start + c[a].1, start + c[a].1 + c[b].1);
        let p3 = p2 + c[d].1;
        for (o, out) in out.iter_mut().enumerate().take(self.outputs) {
            let [v0, v1, v2, v3] = [start, p1, p2, p3].map(|p| self.t[p + o] as i32);
            // C's int arithmetic, which LittleCMS lets wrap.
            let rest = ((v1 - v0).wrapping_mul(r[a]))
                .wrapping_add((v2 - v1).wrapping_mul(r[b]))
                .wrapping_add((v3 - v2).wrapping_mul(r[d]))
                .wrapping_add(0x8001);
            *out = (v0 + (rest.wrapping_add(rest >> 16) >> 16)) as u16;
        }
    }

    /// The table's `Lerp16` for 1, 3 or 4 inputs (`LinLerp1D` and
    /// `Eval1Input`, `TetrahedralInterp16`, `Eval4Inputs`).
    pub(super) fn eval(&self, v: &[u16], out: &mut [u16]) {
        match self.grid.len() {
            1 => {
                let (at, step, rest) = self.cell(0, v[0]);
                for (o, out) in out.iter_mut().enumerate().take(self.outputs) {
                    *out = linear_interp(rest, self.t[at + o] as i32, self.t[at + step + o] as i32);
                }
            }
            3 => self.tetrahedral(0, 0, v, out),
            _ => {
                let (at, step, rest) = self.cell(0, v[0]);
                let (mut a, mut b) = ([0u16; MAX_CHANNELS], [0u16; MAX_CHANNELS]);
                self.tetrahedral(1, at, &v[1..], &mut a);
                self.tetrahedral(1, at + step, &v[1..], &mut b);
                for (o, out) in out.iter_mut().enumerate().take(self.outputs) {
                    *out = linear_interp(rest, a[o] as i32, b[o] as i32);
                }
            }
        }
    }
}

impl Clut<f32> {
    fn cell(&self, k: usize, v: f32) -> (usize, usize, f32) {
        let v = fclamp(v);
        let p = v * (self.grid[k] - 1) as f32;
        let node = p.floor();
        (node as usize * self.step[k], if v >= 1.0 { 0 } else { self.step[k] }, p - node)
    }

    /// `TetrahedralInterpFloat`.
    fn tetrahedral(&self, from: usize, base: usize, v: &[f32], out: &mut [f32]) {
        let c = [0, 1, 2].map(|k| self.cell(from + k, v[k]));
        let r = c.map(|c| c.2);
        let start = base + c[0].0 + c[1].0 + c[2].0;
        let [a, b, d] = way(r[0], r[1], r[2]);
        let (p1, p2) = (start + c[a].1, start + c[a].1 + c[b].1);
        let p3 = p2 + c[d].1;
        for (o, out) in out.iter_mut().enumerate().take(self.outputs) {
            let [v0, v1, v2, v3] = [start, p1, p2, p3].map(|p| self.t[p + o]);
            let mut k = [0f32; 3];
            k[a] = v1 - v0;
            k[b] = v2 - v1;
            k[d] = v3 - v2;
            *out = v0 + k[0] * r[0] + k[1] * r[1] + k[2] * r[2];
        }
    }

    /// The table's `LerpFloat` for 1, 3 or 4 inputs.
    fn eval(&self, v: &[f32], out: &mut [f32]) {
        match self.grid.len() {
            1 => {
                let (at, step, rest) = self.cell(0, v[0]);
                // LittleCMS's second node is `ceil`: the same one where the
                // rest is 0.
                let step = if rest == 0.0 { 0 } else { step };
                for (o, out) in out.iter_mut().enumerate().take(self.outputs) {
                    let (y0, y1) = (self.t[at + o], self.t[at + step + o]);
                    *out = y0 + (y1 - y0) * rest;
                }
            }
            3 => self.tetrahedral(0, 0, v, out),
            _ => {
                let (at, step, rest) = self.cell(0, v[0]);
                let (mut a, mut b) = ([0f32; MAX_CHANNELS], [0f32; MAX_CHANNELS]);
                self.tetrahedral(1, at, &v[1..], &mut a);
                self.tetrahedral(1, at + step, &v[1..], &mut b);
                for (o, out) in out.iter_mut().enumerate().take(self.outputs) {
                    *out = a[o] + (b[o] - a[o]) * rest;
                }
            }
        }
    }
}

// -- Stages -------------------------------------------------------------------------

/// What a matrix stands for (`Implements`): only plain ones are multiplied
/// together.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Kind {
    Plain,
    /// `_cmsStageAllocLabV2ToV4`.
    LabV2ToV4,
    /// `_cmsStageNormalizeFromLabFloat`, `_cmsStageNormalizeFromXyzFloat`.
    ToFloatPcs,
}

/// A matrix of `outputs` rows and `inputs` columns, row by row.
#[derive(Clone, Debug)]
pub(super) struct Matrix {
    pub(super) inputs: usize,
    pub(super) outputs: usize,
    pub(super) m: Vec<f64>,
    pub(super) off: Option<Vec<f64>>,
    pub(super) kind: Kind,
}

#[derive(Clone, Debug)]
pub(super) enum Stage {
    Curves(Vec<Curve>),
    Matrix(Matrix),
    Clut16(Clut<u16>),
    ClutF(Clut<f32>),
    LabToXyz,
    XyzToLab,
}

fn plain(m: [[f64; 3]; 3], kind: Kind, off: Option<[f64; 3]>) -> Stage {
    Stage::Matrix(Matrix { inputs: 3, outputs: 3, m: m.concat(), off: off.map(|o| o.to_vec()), kind })
}

fn diagonal(a: f64, b: f64, c: f64) -> [[f64; 3]; 3] {
    [[a, 0.0, 0.0], [0.0, b, 0.0], [0.0, 0.0, c]]
}

impl Stage {
    pub(super) fn inputs(&self) -> usize {
        match self {
            Stage::Curves(c) => c.len(),
            Stage::Matrix(m) => m.inputs,
            Stage::Clut16(c) => c.grid.len(),
            Stage::ClutF(c) => c.grid.len(),
            Stage::LabToXyz | Stage::XyzToLab => 3,
        }
    }

    pub(super) fn outputs(&self) -> usize {
        match self {
            Stage::Curves(c) => c.len(),
            Stage::Matrix(m) => m.outputs,
            Stage::Clut16(c) => c.outputs,
            Stage::ClutF(c) => c.outputs,
            Stage::LabToXyz | Stage::XyzToLab => 3,
        }
    }

    fn eval(&self, v: &Channels, out: &mut Channels) {
        match self {
            Stage::Curves(curves) => {
                for ((c, &v), out) in curves.iter().zip(v).zip(out) {
                    *out = c.eval(v);
                }
            }
            Stage::Matrix(m) => {
                for (i, (row, out)) in m.m.chunks_exact(m.inputs).zip(out).enumerate() {
                    let mut sum = 0f64;
                    for (&k, &v) in row.iter().zip(v) {
                        sum += v as f64 * k;
                    }
                    if let Some(off) = &m.off {
                        sum += off[i];
                    }
                    *out = sum as f32;
                }
            }
            Stage::Clut16(c) => {
                let mut wide = [0u16; MAX_CHANNELS];
                for (w, &v) in wide.iter_mut().zip(v).take(c.grid.len()) {
                    *w = sat_word(v as f64 * 65535.0);
                }
                let mut got = [0u16; MAX_CHANNELS];
                c.eval(&wide, &mut got);
                for (out, &g) in out.iter_mut().zip(&got).take(c.outputs) {
                    *out = g as f32 / 65535.0;
                }
            }
            Stage::ClutF(c) => c.eval(v, out),
            Stage::LabToXyz => {
                let l = v[0] as f64 * 100.0;
                let a = v[1] as f64 * 255.0 - 128.0;
                let b = v[2] as f64 * 255.0 - 128.0;
                let f1 = |t: f64| {
                    if t <= 24.0 / 116.0 {
                        (108.0 / 841.0) * (t - (16.0 / 116.0))
                    } else {
                        t * t * t
                    }
                };
                let y = (l + 16.0) / 116.0;
                let x = y + 0.002 * a;
                let z = y - 0.005 * b;
                for (out, (t, w)) in out.iter_mut().zip([x, y, z].into_iter().zip(D50)) {
                    *out = (f1(t) * w / MAX_XYZ) as f32;
                }
            }
            Stage::XyzToLab => {
                const LIMIT: f64 = (24.0 / 116.0) * (24.0 / 116.0) * (24.0 / 116.0);
                let f = |t: f64| if t <= LIMIT { (841.0 / 108.0) * t + (16.0 / 116.0) } else { t.powf(1.0 / 3.0) };
                let [fx, fy, fz] = [0, 1, 2].map(|i| f(v[i] as f64 * MAX_XYZ / D50[i]));
                out[0] = ((116.0 * fy - 16.0) / 100.0) as f32;
                out[1] = ((500.0 * (fx - fy) + 128.0) / 255.0) as f32;
                out[2] = ((200.0 * (fy - fz) + 128.0) / 255.0) as f32;
            }
        }
    }
}

/// `cmsPipelineEvalFloat`.
fn eval(stages: &[Stage], v: &[f32]) -> Channels {
    let (mut a, mut b) = ([0f32; MAX_CHANNELS], [0f32; MAX_CHANNELS]);
    a[..v.len()].copy_from_slice(v);
    for s in stages {
        s.eval(&a, &mut b);
        std::mem::swap(&mut a, &mut b);
    }
    a
}

/// `XFormSampler16`: 16 bits in, 16 bits out, floats between.
fn sample(stages: &[Stage], v: &[u16]) -> [u16; 3] {
    let mut f = [0f32; 4];
    for (f, &v) in f.iter_mut().zip(v) {
        *f = (v as f64 / 65535.0) as f32;
    }
    let out = eval(stages, &f[..v.len()]);
    [0, 1, 2].map(|c| sat_word(out[c] as f64 * 65535.0))
}

/// `_cmsQuantizeVal`: node `i` of `n` as 16 bits.
fn quantize(i: usize, n: usize) -> u16 {
    sat_word(i as f64 * 65535.0 / (n - 1) as f64)
}

// -- From a profile to sRGB --------------------------------------------------------

/// Rendering intents, as LittleCMS numbers them.
pub(super) const RELATIVE: usize = 1;

/// `_cmsReadInputLUT`: the stages from the profile's device numbers to its
/// connection space. `many`: what a floating-point table of more than 50
/// elements comes to (`Icc::many`).
fn device_to_pcs(icc: &Icc, intent: usize, many: No) -> Result<Vec<Stage>, No> {
    let float: &[u8; 4] = [b"D2B0", b"D2B1", b"D2B2", b"D2B3"][intent];
    let table: &[u8; 4] = [b"A2B0", b"A2B1", b"A2B2", b"A2B1"][intent];
    if icc.has(float) {
        if icc.many(float) {
            return Err(many);
        }
        let mut stages = icc.d2b(float).ok_or(No::Refused("a floating-point table LittleCMS can't read"))?;
        let n = 1.0 / 255.0;
        stages.push(if icc.lab() {
            plain(diagonal(1.0 / 100.0, n, n), Kind::ToFloatPcs, Some([0.0, 128.0 / 255.0, 128.0 / 255.0]))
        } else {
            let n = 32768.0 / 65535.0;
            plain(diagonal(n, n, n), Kind::ToFloatPcs, None)
        });
        return Ok(stages);
    }
    // "Revert to perceptual if no tag is found".
    let table = if icc.has(table) { table } else { b"A2B0" };
    if icc.has(table) {
        let (mut stages, v2) = icc.a2b(table).ok_or(No::Refused("a table LittleCMS can't read"))?;
        if v2 && icc.lab() {
            let n = 65535.0 / 65280.0;
            stages.push(plain(diagonal(n, n, n), Kind::LabV2ToV4, None));
        }
        return Ok(stages);
    }
    let grey = &icc.data[16..20] == b"GRAY";
    if grey {
        let curve = icc.curve(b"kTRC").ok_or(No::Refused("a grey profile without a curve LittleCMS reads"))?;
        let column = |m: [f64; 3]| {
            Stage::Matrix(Matrix { inputs: 1, outputs: 3, m: m.to_vec(), off: None, kind: Kind::Plain })
        };
        return Ok(if icc.lab() {
            let neutral = Curve::Table(vec![0x8080, 0x8080]);
            vec![column([1.0; 3]), Stage::Curves(vec![curve, neutral.clone(), neutral])]
        } else {
            vec![Stage::Curves(vec![curve]), column(D50.map(|w| (1.0 / MAX_XYZ) * w))]
        });
    }
    let read = || -> Option<Vec<Stage>> {
        let c = [icc.xyz(b"rXYZ")?, icc.xyz(b"gXYZ")?, icc.xyz(b"bXYZ")?];
        let m = [0, 1, 2].map(|i| [0, 1, 2].map(|j| c[j][i] * (1.0 / MAX_XYZ)));
        let curves = vec![icc.curve(b"rTRC")?, icc.curve(b"gTRC")?, icc.curve(b"bTRC")?];
        let mut stages = vec![Stage::Curves(curves), plain(m, Kind::Plain, None)];
        if icc.lab() {
            stages.push(Stage::XyzToLab);
        }
        Some(stages)
    };
    read().ok_or(No::Refused("no table, and no colorants and curves LittleCMS reads"))
}

/// The pipeline from the profile to LittleCMS's sRGB (`DefaultICCintents`
/// for a relative colorimetric transform), `inputs` channels in.
pub(super) fn link(icc: &Icc, inputs: usize) -> Result<Vec<Stage>, No> {
    let mut stages = device_to_pcs(icc, RELATIVE, No::NotPorted("a floating-point table of more than 50 elements"))?;
    if icc.lab() {
        stages.push(Stage::LabToXyz);
    }
    let inv = inverse(&srgb_colorants()).expect("sRGB's colorants have an inverse");
    stages.push(plain(inv.map(|r| r.map(|v| v * MAX_XYZ)), Kind::Plain, None));
    stages.push(Stage::Curves(vec![Curve::srgb_reversed(); 3]));
    check(&stages, inputs)?;
    Ok(stages)
}

/// The pipeline from an ink profile to XYZ (`cmsCreateXYZProfile` at the
/// other end), by the rendering intent `cmyk.rs` has settled on. With the
/// perceptual and saturation intents LittleCMS
/// brings the profile's black to 0 (black point compensation, forced because
/// the XYZ profile is version 4).
pub(super) fn link_inks(icc: &Icc, version: u32, intent: usize) -> Result<Vec<Stage>, No> {
    let mut stages = device_to_pcs(icc, intent, No::Refused("a floating-point table of more than 50 elements"))?;
    // Before the stages are run for their black; what comes after them here
    // takes three channels and gives three.
    check(&stages, 4)?;
    let black = match intent {
        RELATIVE => [0.0; 3],
        // cmsDetectBlackPoint: version 4's fixed black, else the profile's
        // own for all inks full (BlackPointAsDarkerColorant).
        _ if version >= 0x0400_0000 => [0.00336, 0.0034731, 0.00287],
        _ => full_ink_black(&stages, icc.lab()),
    };
    if icc.lab() {
        stages.push(Stage::LabToXyz);
    }
    // ComputeBlackPointCompensation to 0, 0, 0; ComputeConversion's encoding.
    let gain = [0, 1, 2].map(|i| D50[i] / (D50[i] - black[i]));
    let off = [0, 1, 2].map(|i| -D50[i] * black[i] / (D50[i] - black[i]) / MAX_XYZ);
    // IsEmptyLayer
    let empty = (0..3).map(|i| (gain[i] - 1.0).abs() + off[i].abs()).sum::<f64>() < 0.002;
    if !empty {
        stages.push(plain(diagonal(gain[0], gain[1], gain[2]), Kind::Plain, Some(off)));
    }
    Ok(stages)
}

/// `BlackPointAsDarkerColorant`: XYZ of all four inks full, made neutral. An
/// L* from 50 to 95 counts as 50; above 95 the profile is taken for a
/// negative one, whose black is 0.
fn full_ink_black(stages: &[Stage], lab: bool) -> [f64; 3] {
    let mut pcs = eval(stages, &[1.0; 4]);
    if !lab {
        let mut out = pcs;
        Stage::XyzToLab.eval(&pcs, &mut out);
        pcs = out;
    }
    let l = match pcs[0] as f64 * 100.0 {
        l if !(0.0..=95.0).contains(&l) => 0.0,
        l => l.min(50.0),
    };
    let y = (l + 16.0) / 116.0;
    let y = if y <= 24.0 / 116.0 { (108.0 / 841.0) * (y - 16.0 / 116.0) } else { y * y * y };
    D50.map(|w| w * y)
}

/// `BlessLUT`, `cmsCreateExtendedTransform`'s check of the channels (`inputs`
/// in, three out; a tag may hold no stage at all), and what this port leaves
/// out: tables of 2 or more than 4 inputs.
fn check(stages: &[Stage], inputs: usize) -> Result<(), No> {
    let ends = stages.first().is_some_and(|s| s.inputs() == inputs) && stages.last().is_some_and(|s| s.outputs() == 3);
    if !ends || !stages.windows(2).all(|w| w[0].outputs() == w[1].inputs()) {
        return Err(No::Refused("stages that do not fit together"));
    }
    let known = stages.iter().all(|s| match s {
        Stage::Clut16(_) | Stage::ClutF(_) => matches!(s.inputs(), 1 | 3 | 4),
        _ => true,
    });
    known.then_some(()).ok_or(No::NotPorted("a table of 2 or more than 4 inputs"))
}

// -- LittleCMS's optimiser ----------------------------------------------------------

/// `_MultiplyMatrix`: whether it changed anything, as LittleCMS reports it
/// (a pair it can't multiply ends it with "no", whatever it did before).
fn multiply_matrices(stages: &mut Vec<Stage>) -> bool {
    let mut any = false;
    let mut i = 0;
    while i + 1 < stages.len() {
        let (Stage::Matrix(a), Stage::Matrix(b)) = (&stages[i], &stages[i + 1]) else {
            i += 1;
            continue;
        };
        if a.kind != Kind::Plain || b.kind != Kind::Plain {
            i += 1;
            continue;
        }
        if a.off.is_some() || b.off.is_some() || [a.inputs, a.outputs, b.inputs, b.outputs] != [3; 4] {
            return false;
        }
        let res = mul(&square(b), &square(a));
        stages.remove(i + 1);
        // isFloatMatrixIdentity: within 1e-5.
        if is_identity(res.as_flattened(), 0.00001) {
            stages.remove(i);
        } else {
            stages[i] = plain(res, Kind::Plain, None);
        }
        any = true;
    }
    any
}

fn square(m: &Matrix) -> [[f64; 3]; 3] {
    [0, 1, 2].map(|i| [0, 1, 2].map(|j| m.m[i * 3 + j]))
}

/// `PreOptimize`. The other pairs it knows (a version 4 Lab going back to
/// version 2, a floating-point connection space turned back) can't meet on
/// the way to sRGB.
pub(super) fn pre_optimize(stages: &mut Vec<Stage>) {
    loop {
        let before = stages.len();
        for pair in [true, false] {
            let mut i = 0;
            while i + 1 < stages.len() {
                let hit = match (&stages[i], &stages[i + 1]) {
                    (Stage::XyzToLab, Stage::LabToXyz) => pair,
                    (Stage::LabToXyz, Stage::XyzToLab) => !pair,
                    _ => false,
                };
                if hit {
                    stages.drain(i..i + 2);
                } else {
                    i += 1;
                }
            }
        }
        let removed = stages.len() != before;
        if !(multiply_matrices(stages) || removed) {
            return;
        }
    }
}

/// `OptimizeByJoiningCurves` for 8-bit input: the curves one after another
/// as one 4096-point table a channel, or nothing at all when each comes out
/// as a straight line.
fn join_curves(stages: &[Stage]) -> Lcms {
    let mut joined = [0, 1, 2].map(|_| Vec::with_capacity(RAMP));
    for i in 0..RAMP {
        let out = eval(stages, &[(i as f64 / (RAMP - 1) as f64) as f32; 3]);
        for (c, t) in joined.iter_mut().enumerate() {
            t.push(sat_word(out[c] as f64 * 65535.0));
        }
    }
    let mut tables = Box::new([[0u8; 256]; 3]);
    let linear = joined.iter().all(|t| is_linear(t));
    for (table, t) in tables.iter_mut().zip(&joined) {
        for (v, b) in table.iter_mut().enumerate() {
            *b = if linear { v as u8 } else { to8(lerp16(t, to16(v as u8))) };
        }
    }
    Lcms::Curves(tables)
}

/// `cmsIsToneCurveLinear`: each entry within 15 of a straight line.
fn is_linear(t: &[u16]) -> bool {
    t.iter().enumerate().all(|(i, &v)| (v as i32 - quantize(i, t.len()) as i32).abs() <= 0x0F)
}

/// Curves, one or two 3 x 3 matrices, curves, as what `OptimizeMatrixShaper`
/// takes. (Three stages: the matrix takes 3 channels, as the curves before it
/// give. The last curves are sRGB's, three times the same.)
pub(super) fn shaper(stages: &[Stage]) -> Option<(&[Curve], [[f64; 3]; 3], &[Curve])> {
    // The last matrix is sRGB's, alone or multiplied by the one before it:
    // it has no offset (LittleCMS keeps one here).
    match stages {
        [Stage::Curves(a), Stage::Matrix(m1), Stage::Matrix(m2), Stage::Curves(b)]
            if [m1.inputs, m1.outputs] == [3; 2] && m1.off.is_none() =>
        {
            Some((a, mul(&square(m2), &square(m1)), b))
        }
        [Stage::Curves(a), Stage::Matrix(m), Stage::Curves(b)] => Some((a, square(m), b)),
        _ => None,
    }
}

/// `OptimizeMatrixShaper`.
fn matrix_shaper(stages: &[Stage]) -> Option<Lcms> {
    let (first, res, last) = shaper(stages)?;
    // _cmsMAT3isIdentity: "We can get rid of full matrix".
    if is_identity(res.as_flattened(), IDENTITY) {
        return Some(join_curves(&[Stage::Curves(first.to_vec()), Stage::Curves(last.to_vec())]));
    }
    let mut shaper1 = [[0i32; 256]; 3];
    for (table, curve) in shaper1.iter_mut().zip(first) {
        for (i, v) in table.iter_mut().enumerate() {
            let y = curve.eval((i as f64 / 255.0) as f32) as f64;
            *v = if y < 131072.0 { fixed14(y) } else { 0x7FFF_FFFF };
        }
    }
    let mut shaper2 = Box::new([[0u8; 16385]; 3]);
    // The last curves are sRGB's, three times the same.
    for i in 0..16385 {
        let v = last[0].eval((i as f64 / 16384.0) as f32).clamp(0.0, 1.0);
        let b = to8(sat_word(v as f64 * 65535.0));
        for s in shaper2.iter_mut() {
            s[i] = b;
        }
    }
    Some(Lcms::MatShaper { shaper1, mat: res.map(|r| r.map(fixed14)), shaper2 })
}

/// LittleCMS's `_cmsReasonableGridpointsByColorspace` with no flags.
const GRID_RGB: usize = 33;
pub(super) const GRID_CMYK: usize = 17;

/// `SlopeLimiting`: the first and last 2 percent of a curve become straight
/// lines to its ends.
fn slope_limit(t: &mut [u16]) {
    let n = t.len();
    let at_begin = (n as f64 * 0.02 + 0.5).floor() as usize;
    let at_end = n - at_begin - 1;
    let (begin, end) = if t[0] > t[n - 1] { (65535.0, 0.0) } else { (0.0, 65535.0) };
    let v = t[at_begin] as f64;
    let slope = (v - begin) / at_begin as f64;
    let beta = v - slope * at_begin as f64;
    for (i, t) in t[..at_begin].iter_mut().enumerate() {
        *t = sat_word(i as f64 * slope + beta);
    }
    let v = t[at_end] as f64;
    let slope = (end - v) / at_begin as f64;
    let beta = v - slope * at_end as f64;
    for (i, t) in t.iter_mut().enumerate().skip(at_end) {
        *t = sat_word(i as f64 * slope + beta);
    }
}

/// `cmsIsToneCurveMonotonic`: "we allow some ripple" of 2.
fn is_monotonic(t: &[u16]) -> bool {
    let falling = t[0] > t[t.len() - 1];
    let mut last = if falling { t[0] } else { t[t.len() - 1] } as i32;
    let mut step = |v: u16| {
        let ok = v as i32 - last <= 2;
        last = v as i32;
        ok
    };
    if falling {
        t[1..].iter().all(|&v| step(v))
    } else {
        t[..t.len() - 1].iter().rev().all(|&v| step(v))
    }
}

/// `IsDegenerated`: "curves that contain wide empty areas are not
/// optimizeable".
fn is_degenerated(t: &[u16]) -> bool {
    let zeros = t.iter().filter(|&&v| v == 0).count();
    let poles = t.iter().filter(|&&v| v == 0xFFFF).count();
    !(zeros == 1 && poles == 1) && (zeros > t.len() / 20 || poles > t.len() / 20)
}

/// `cmsReverseToneCurveEx` of a table, to `t.len()` points.
fn reverse(t: &[u16]) -> Vec<u16> {
    let n = t.len();
    let ascending = t[0] <= t[n - 1];
    let mut cells = Cells::new(t);
    let (mut a, mut b) = (0f64, 0f64);
    (0..n)
        .map(|i| {
            let y = i as f64 * 65535.0 / (n - 1) as f64;
            if let Some(j) = cells.find(y) {
                let (x1, x2) = (t[j] as f64, t[j + 1] as f64);
                let y1 = (j as f64 * 65535.0) / (n - 1) as f64;
                let y2 = ((j + 1) as f64 * 65535.0) / (n - 1) as f64;
                if x1 == x2 {
                    return sat_word(if ascending { y2 } else { y1 });
                }
                a = (y2 - y1) / (x2 - x1);
                b = y2 - a * x2;
            }
            // Outside every cell LittleCMS goes on along the last line.
            sat_word(a * y + b)
        })
        .collect()
}

/// `GetInterval` for growing `y`: the cell of a table a value falls in, the
/// last one for a table that rises overall and the first for one that falls.
/// LittleCMS looks through the table for each value (16 million steps for a
/// curve); this goes through it once.
struct Cells<'a> {
    t: &'a [u16],
    rising: bool,
    /// Per cell, the least value of it and of every later cell (rising), or
    /// of it and of every earlier one (falling).
    least: Vec<u16>,
    at: usize,
}

impl<'a> Cells<'a> {
    fn new(t: &'a [u16]) -> Cells<'a> {
        let rising = t[0] < t[t.len() - 1];
        let mut least: Vec<u16> = t.windows(2).map(|w| w[0].min(w[1])).collect();
        let cells = least.len();
        if rising {
            for i in (0..cells - 1).rev() {
                least[i] = least[i].min(least[i + 1]);
            }
        } else {
            for i in 1..cells {
                least[i] = least[i].min(least[i - 1]);
            }
        }
        Cells { t, rising, least, at: if rising { 0 } else { cells - 1 } }
    }

    fn find(&mut self, y: f64) -> Option<usize> {
        let cells = self.least.len();
        let near = if self.rising { self.t[cells] } else { self.t[0] };
        if y > near as f64 {
            // Above the end the search starts from: a cell further in may
            // still reach it, so look as LittleCMS does.
            let holds = |&j: &usize| {
                let (lo, hi) = (self.t[j].min(self.t[j + 1]), self.t[j].max(self.t[j + 1]));
                y >= lo as f64 && y <= hi as f64
            };
            return if self.rising { (0..cells).rev().find(holds) } else { (0..cells).find(holds) };
        }
        // Up to that end's value, the first cell whose least value is not
        // above `y` holds it (its other end is above, or it would have been
        // a later cell), and as `y` grows that cell only moves one way.
        if self.rising {
            while self.at + 1 < cells && self.least[self.at + 1] as f64 <= y {
                self.at += 1;
            }
        } else {
            while self.at > 0 && self.least[self.at - 1] as f64 <= y {
                self.at -= 1;
            }
        }
        (self.least[self.at] as f64 <= y).then_some(self.at)
    }
}

/// `OptimizeByComputingLinearization` for 8-bit RGB: the pipeline sampled
/// after curves that undo what it does to the grey ramp. None where
/// LittleCMS leaves it to resampling: the pipeline as it was. (It also leaves a pipeline whose last
/// curves are "degenerated"; sRGB's are not.)
fn linearized(stages: Vec<Stage>) -> Result<([Vec<u16>; 3], Grid), Vec<Stage>> {
    let mut trans = [0, 1, 2].map(|_| Vec::with_capacity(RAMP));
    for i in 0..RAMP {
        let out = eval(&stages, &[(i as f64 / (RAMP - 1) as f64) as f32; 3]);
        for (c, t) in trans.iter_mut().enumerate() {
            t.push(sat_word(out[c] as f64 * 65535.0));
        }
    }
    for t in &mut trans {
        slope_limit(t);
    }
    if !trans.iter().all(|t| is_monotonic(t) && !is_degenerated(t)) {
        return Err(stages);
    }
    let mut whole = vec![Stage::Curves(trans.iter().map(|t| Curve::Table(reverse(t))).collect())];
    whole.extend(stages);
    let mut grid = Grid::new(GRID_RGB, |c, v| lerp16(&trans[c], to16(v)), |rgb| sample(&whole, &rgb), quantize);
    fix_white(&mut grid);
    Ok((trans, grid))
}

/// `OptimizeByResampling` for 8-bit RGB.
fn resampled(stages: &[Stage]) -> Grid {
    let mut grid = Grid::new(GRID_RGB, |_, v| to16(v), |rgb| sample(stages, &rgb), quantize);
    fix_white(&mut grid);
    grid
}

/// `WhitesAreEqual`: "values are so extremely different that the fixup
/// should be avoided" count as equal.
fn white_is_right(got: [u16; 3]) -> bool {
    for v in got {
        if 0xFFFF - v as i32 > 0xF000 {
            return true;
        }
        if v != 0xFFFF {
            return false;
        }
    }
    true
}

/// `FixWhiteMisalignment` with `PatchLUT`: the node white falls on gives
/// white.
fn fix_white(grid: &mut Grid) {
    if !white_is_right(grid.eval([255; 3])) {
        if let Some(node) = grid.exact_node([255; 3]) {
            grid.set(node, [0xFFFF; 3]);
        }
    }
}

/// The finished transform for 8-bit RGB in and out (`_cmsOptimizePipeline`).
pub(super) fn rgb8(mut stages: Vec<Stage>) -> Lcms {
    pre_optimize(&mut stages);
    if stages.iter().all(|s| matches!(s, Stage::Curves(_))) {
        return join_curves(&stages);
    }
    if let Some(m) = matrix_shaper(&stages) {
        return m;
    }
    Lcms::Grid(Box::new(grid(stages).1))
}

/// The grid for a pipeline of any other kind, and the curves (`RAMP` points)
/// that a value goes through on its way in, if it has them.
fn grid(stages: Vec<Stage>) -> (Option<[Vec<u16>; 3]>, Grid) {
    match linearized(stages) {
        Ok((curves, grid)) => (Some(curves), grid),
        Err(stages) => (None, resampled(&stages)),
    }
}

/// What `deep` makes its transform of: the same numbers as `rgb8`'s.
pub(super) enum Parts {
    /// Curves to light, and a matrix to sRGB's light.
    Shaper(Vec<Curve>, [[f64; 3]; 3]),
    /// As `grid`.
    Grid(Option<[Vec<u16>; 3]>, Box<Grid>),
}

pub(super) fn parts(mut stages: Vec<Stage>) -> Parts {
    pre_optimize(&mut stages);
    // (With sRGB's own colorants the matrices are gone.)
    if let [Stage::Curves(first), Stage::Curves(_)] = &stages[..] {
        return Parts::Shaper(first.clone(), [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]);
    }
    if let Some((first, m, _)) = shaper(&stages) {
        return Parts::Shaper(first.to_vec(), m);
    }
    let (curves, grid) = grid(stages);
    Parts::Grid(curves, Box::new(grid))
}

/// `parts`' grid at one colour of 16 bits a channel.
pub(super) fn through(curves: &Option<[Vec<u16>; 3]>, grid: &Grid, rgb: [u16; 3]) -> [u16; 3] {
    let on = |c: usize| curves.as_ref().map_or(rgb[c], |t| lerp16(&t[c], rgb[c]));
    grid.eval16([on(0), on(1), on(2)], GRID_RGB)
}

/// The finished transform for one 8-bit grey channel to 8-bit RGB: 33 nodes
/// (`OptimizeByResampling`), read by `Eval1Input`, as a table of every grey.
pub(super) fn grey8(stages: Vec<Stage>) -> [[u8; 3]; 256] {
    let clut = greys(stages);
    let mut table = [[0u8; 3]; 256];
    for (g, entry) in table.iter_mut().enumerate() {
        let mut out = [0u16; 3];
        clut.eval(&[to16(g as u8)], &mut out);
        *entry = out.map(to8);
    }
    table
}

/// The same for every grey of 16 bits.
pub(super) fn grey16(stages: Vec<Stage>) -> Vec<[u16; 3]> {
    let clut = greys(stages);
    (0..=u16::MAX)
        .map(|g| {
            let mut out = [0u16; 3];
            clut.eval(&[g], &mut out);
            out
        })
        .collect()
}

fn greys(mut stages: Vec<Stage>) -> Clut<u16> {
    pre_optimize(&mut stages);
    let mut nodes: Vec<u16> = (0..GRID_RGB).flat_map(|k| sample(&stages, &[quantize(k, GRID_RGB)])).collect();
    let white: [u16; 3] = nodes[nodes.len() - 3..].try_into().unwrap();
    if !white_is_right(white) {
        nodes[3 * (GRID_RGB - 1)..].fill(0xFFFF);
    }
    Clut::new(vec![GRID_RGB], 3, nodes)
}

/// Four inks to XYZ as 16 bits (`OptimizeByResampling`, 17 nodes an ink,
/// the last ink moving quickest): the nodes of the table, as X, Y, Z
/// and an unused 0. There is no white to fix: LittleCMS knows none for XYZ.
/// (`stages`: after `pre_optimize`.)
/// Each is worked out by itself, so `workers` threads share them (P6-N4: 15 ms
/// on one, which a small picture waited for). An error: `cancel` came first, or
/// there is no memory for them.
pub(super) fn inks16(stages: &[Stage], workers: usize, cancel: &AtomicI32) -> Result<Vec<[u16; 4]>, crate::Error> {
    /// Nodes of a part: 0.05 ms.
    const PART: usize = GRID_CMYK * GRID_CMYK;
    /// Nodes that are worth one more thread: 1 ms.
    const PER_WORKER: usize = 1 << 12;
    let n = GRID_CMYK;
    let node: [u16; GRID_CMYK] = std::array::from_fn(|i| quantize(i, n));
    let mut nodes = crate::room::filled::<[u16; 4]>(n * n * n * n)?;
    let workers = workers_for_in(nodes.len(), PER_WORKER, workers);
    let parts: Vec<_> = nodes.chunks_mut(PART).map(Mutex::new).collect();
    let stopped = AtomicBool::new(false);
    spread(parts.len(), workers, |part| {
        if cancel.load(Ordering::Relaxed) != 0 {
            return stopped.store(true, Ordering::Relaxed);
        }
        for (i, to) in parts[part].lock().unwrap_or_else(|p| p.into_inner()).iter_mut().enumerate() {
            let [x, y, z] = sample(stages, &[part / n, part % n, i / n, i % n].map(|k| node[k]));
            *to = [x, y, z, 0];
        }
    });
    drop(parts);
    if stopped.into_inner() { Err(crate::Error::cancelled()) } else { Ok(nodes) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `GetInterval` as LittleCMS writes it.
    fn get_interval(y: f64, t: &[u16]) -> Option<usize> {
        let holds = |&i: &usize| {
            let (y0, y1) = (t[i] as f64, t[i + 1] as f64);
            if y0 <= y1 {
                y >= y0 && y <= y1
            } else {
                y >= y1 && y <= y0
            }
        };
        if t[0] < t[t.len() - 1] {
            (0..t.len() - 1).rev().find(holds)
        } else {
            (0..t.len() - 1).find(holds)
        }
    }

    #[test]
    fn a_table_is_reversed_as_littlecms_does() {
        let mut seed = 7u32;
        let mut noise = move |n: i32| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (seed >> 16) as i32 % n
        };
        for case in 0..60 {
            let n = [2, 3, 17, 256, 4096][case % 5];
            let falling = case % 2 == 1;
            let ripple = [0, 2, 500, 9000][case % 4];
            let t: Vec<u16> = (0..n)
                .map(|i| {
                    let i = if falling { n - 1 - i } else { i };
                    let up = i * 60000 / (n - 1) + if case % 3 == 0 { 0 } else { 2500 };
                    (up + noise(ripple + 1) - ripple / 2).clamp(0, 65535) as u16
                })
                .collect();
            let mut cells = Cells::new(&t);
            for i in 0..n {
                let y = i as f64 * 65535.0 / (n - 1) as f64;
                assert_eq!(cells.find(y), get_interval(y, &t), "case {case}, {y}");
            }
        }
        // There and back again (to the nearest line between two points).
        let gamma: Vec<u16> = (0..4096).map(|i| sat_word((i as f64 / 4095.0).powf(1.8) * 65535.0)).collect();
        let back = reverse(&gamma);
        for i in (0..4096).step_by(5) {
            let v = quantize(i, 4096);
            assert!((lerp16(&gamma, lerp16(&back, v)) as i32 - v as i32).abs() <= 40, "{i}");
        }
        assert_eq!(back[4095], 0xFFFF);
    }

    #[test]
    fn matrices_are_multiplied_as_littlecms_does() {
        let plain3 = |m| plain(m, Kind::Plain, None);
        let m = [[0.5, 0.1, 0.0], [0.2, 0.7, 0.1], [0.0, 0.1, 0.9]];
        let back = inverse(&m).unwrap();
        // A pair that undoes itself goes, and what then meets goes too.
        let mut s = vec![Stage::XyzToLab, plain3(m), plain3(back), Stage::LabToXyz];
        pre_optimize(&mut s);
        assert!(s.is_empty(), "{s:?}");
        // A matrix that stands for something is left, and so is one with an
        // offset, even of 0.
        let mut s = vec![plain(m, Kind::LabV2ToV4, None), plain3(back)];
        pre_optimize(&mut s);
        assert_eq!(s.len(), 2);
        let mut s = vec![plain(m, Kind::Plain, Some([0.0; 3])), plain3(back)];
        pre_optimize(&mut s);
        assert_eq!(s.len(), 2);
    }

    /// Four inputs: K is the slowest, the rest tetrahedral. On a table that
    /// is a plane LittleCMS's interpolation is exact but for its rounding.
    #[test]
    fn four_inputs_on_a_plane() {
        let n = 5;
        let t: Vec<u16> = (0..n * n * n * n)
            .flat_map(|i| {
                let at = [i / 125, i / 25 % 5, i / 5 % 5, i % 5].map(|k| k as u16);
                [at[0] * 4000 + at[1] * 3000 + at[2] * 2000 + at[3] * 1000, at[3] * 16000, 9]
            })
            .collect();
        let clut = Clut::new(vec![n; 4], 3, t);
        for v in [[0u16, 0, 0, 0], [65535; 4], [30000, 500, 65535, 41234], [1, 2, 3, 4], [9999, 60000, 60000, 60000]] {
            let mut out = [0u16; 3];
            clut.eval(&v, &mut out);
            let at = v.map(|v| v as f64 * 4.0 / 65535.0);
            let want = [at[0] * 4000.0 + at[1] * 3000.0 + at[2] * 2000.0 + at[3] * 1000.0, at[3] * 16000.0, 9.0];
            for (got, want) in out.iter().zip(want) {
                assert!((*got as f64 - want).abs() <= 1.0, "{v:?}: {out:?}, not {want}");
            }
        }
    }
}
