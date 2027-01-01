//! LittleCMS 2.19's finished 8-bit transforms from a profile to its built-in
//! sRGB, as Pillow's `ImageCms.buildTransform(..., "RGB"/"L", "RGB",
//! RELATIVE_COLORIMETRIC)` gives them (flags 0), and how they run over
//! pixels. `pipe.rs` builds them from a profile, following LittleCMS's
//! optimiser:
//!
//! - **Matrix-shaper** (three colorants and three curves; nearly every
//!   picture's profile): `MatShaperEval16` (cmsopt.c). The input curves
//!   sampled at 256 points into 1.14 fixed point, one 3x3 matrix in 1.14,
//!   and the output curves sampled at 16385 points and rounded to 8 bits.
//! - **Curves**: where the matrix comes out as the identity, both curves
//!   joined into a 4096-point 16-bit table (`FastEvaluateCurves8`).
//! - **Grid** (tables): a curve per channel, 33 x 33 x 33 nodes of 16 bits
//!   and the tetrahedral interpolation of `PrelinEval8`.
//! - **Grey** (one channel): no such road exists for it, so LittleCMS
//!   samples the whole pipeline at 33 points and interpolates
//!   (`Eval1Input`); here that is a table of the 256 greys. Near black on a
//!   linear grey this is up to 7 levels from the exact answer, which is what
//!   Python shows and saves.
//!
//! The sRGB end is LittleCMS's `cmsCreate_sRGBProfile`: Rec. 709 primaries
//! and D65, Bradford-adapted to D50, and the IEC 61966-2.1 curve. libvips
//! does the same with its own sRGB profile (within 1 level of this one on
//! every fixture).

type Mat = [[f64; 3]; 3];

pub(super) const MATRIX_DET_TOLERANCE: f64 = 0.0001;
pub(super) const D50: [f64; 3] = [0.9642, 1.0, 0.8249];

/// `_cmsQuickSaturateWord`, with `_cmsQuickFloor`'s own rounding: a number
/// within 1/131072 below a whole one counts as that one, and a NaN is
/// 32767.
pub(super) fn sat_word(d: f64) -> u16 {
    let d = d + 0.5;
    if d <= 0.0 {
        0
    } else if d >= 65535.0 {
        0xFFFF
    } else {
        // 2^36 * 1.5: the sum keeps 16 bits after the point.
        let sum = (d - 32767.0) + 103_079_215_104.0;
        ((sum.to_bits() as u32 as i32 >> 16) as u16).wrapping_add(32767)
    }
}

/// C's conversion of a double to an int on x86: a NaN or a number no int
/// holds is the least one.
pub(super) fn c_int(d: f64) -> i32 {
    if d > -2_147_483_649.0 && d < 2_147_483_648.0 {
        d as i32
    } else {
        i32::MIN
    }
}

/// `FROM_16_TO_8`.
pub(super) fn to8(w: u16) -> u8 {
    ((w as u32 * 65281 + 8_388_608) >> 24) as u8
}

/// `FROM_8_TO_16`.
pub(super) fn to16(b: u8) -> u16 {
    (b as u16) << 8 | b as u16
}

/// `_cmsToFixedDomain`.
pub(super) fn to_fixed_domain(a: i32) -> i32 {
    a + ((a + 0x7FFF) / 0xFFFF)
}

/// `LinearInterp`.
pub(super) fn linear_interp(a: i32, l: i32, h: i32) -> u16 {
    let dif = ((h - l) as u32).wrapping_mul(a as u32).wrapping_add(0x8000);
    ((dif >> 16) as i32 + l) as u16
}

pub(super) fn mul(a: &Mat, b: &Mat) -> Mat {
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
pub(super) fn inverse(a: &Mat) -> Option<Mat> {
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
pub(super) fn srgb_colorants() -> Mat {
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
pub(super) fn fixed14(x: f64) -> i32 {
    c_int((x * 16384.0 + 0.5).floor())
}

/// A finished 8-bit transform, as LittleCMS would run it.
pub(super) enum Lcms {
    /// MatShaperEval16.
    MatShaper { shaper1: [[i32; 256]; 3], mat: [[i32; 3]; 3], shaper2: Box<[[u8; 16385]; 3]> },
    /// FastEvaluateCurves8, then 16 to 8 bits.
    Curves(Box<[[u8; 256]; 3]>),
    /// PrelinEval8, then 16 to 8 bits.
    Grid(Box<Grid>),
}

/// Where a channel's 8-bit value falls in the grid: the node before it and
/// the rest to the next, 16 bits.
#[derive(Clone, Copy, Default)]
struct Cell {
    node: u16,
    rest: u16,
}

/// Nodes a grid holds room for: a `u16` can't miss them.
const NODES: usize = 1 << 16;

/// A table transform: `Prelin8Data` and its nodes.
pub(super) struct Grid {
    x: [[Cell; 256]; 3],
    /// `ways`: `PrelinEval8`'s six tetrahedra.
    way: [[u16; 2]; 8],
    /// From a cell's first node to its last.
    across: u16,
    /// Red, green, blue and an unused 0, so that a node is read at once. A
    /// value on a grid's last node has a rest of 0, so what stands past the
    /// end counts for nothing.
    nodes: Box<[[u16; 4]; NODES]>,
}

/// By `Grid::order`, the two nodes on the way from a cell's first node to its
/// last, whose steps along the three channels are `step`. (Two of the eight
/// orders can't happen; where two rests are equal either way gives the same
/// sum.)
pub(super) fn ways(step: [usize; 3]) -> [[usize; 2]; 8] {
    std::array::from_fn(|k| {
        let (rg, gb, rb) = (k & 1 != 0, k & 2 != 0, k & 4 != 0);
        let (first, second) = match (rg, gb, rb) {
            (true, true, _) => (0, 1),
            (true, false, true) => (0, 2),
            (true, false, false) => (2, 0),
            (false, true, true) => (1, 0),
            (false, true, false) => (1, 2),
            (false, false, _) => (2, 1),
        };
        [step[first], step[first] + step[second]]
    })
}

/// Three rests from the greatest to the least.
#[inline(always)]
pub(super) fn falling(rx: u32, ry: u32, rz: u32) -> [u32; 3] {
    let most = rx.max(ry).max(rz);
    let least = rx.min(ry).min(rz);
    [most, rx + ry + rz - most - least, least]
}

/// Between the four nodes on the way through a cell, by the rests from the
/// greatest to the least: LittleCMS's (v1 - v0) w1 + (v2 - v1) w2 +
/// (v3 - v2) w3 in C's int arithmetic, which it lets wrap; gathered by node.
/// `N` numbers a node: four, or those of two nodes at once (`cmyk.rs`).
#[inline(always)]
pub(super) fn blend<const N: usize>([v0, v1, v2, v3]: [&[u16; N]; 4], [w1, w2, w3]: [u32; 3]) -> [u32; N] {
    let mut out = [0u32; N];
    for c in 0..N {
        let rest = (v1[c] as u32)
            .wrapping_mul(w1 - w2)
            .wrapping_add((v2[c] as u32).wrapping_mul(w2 - w3))
            .wrapping_add((v3[c] as u32).wrapping_mul(w3))
            .wrapping_sub((v0[c] as u32).wrapping_mul(w1))
            .wrapping_add(0x8001) as i32;
        out[c] = (v0[c] as i32 + (rest.wrapping_add(rest >> 16) >> 16)) as u32 & 0xFFFF;
    }
    out
}

impl Grid {
    /// `n` nodes along each channel: `curve` is a channel's 8-bit value on
    /// its way in (`PrelinOpt8alloc`), `sample` the colour of a node, and
    /// `at` a node's place as 16 bits.
    pub(super) fn new(
        n: usize,
        curve: impl Fn(usize, u8) -> u16,
        sample: impl Fn([u16; 3]) -> [u16; 3],
        at: impl Fn(usize, usize) -> u16,
    ) -> Grid {
        let step = [n * n, n, 1];
        let across = step.iter().sum::<usize>();
        assert!(n * n * n + across <= NODES);
        let mut nodes: Box<[[u16; 4]; NODES]> = vec![[0u16; 4]; NODES].into_boxed_slice().try_into().unwrap();
        let at: Vec<u16> = (0..n).map(|i| at(i, n)).collect();
        for (i, node) in nodes[..n * n * n].iter_mut().enumerate() {
            let [r, g, b] = sample([at[i / (n * n)], at[i / n % n], at[i % n]]);
            *node = [r, g, b, 0];
        }
        let mut x = [[Cell::default(); 256]; 3];
        for (c, x) in x.iter_mut().enumerate() {
            for (v, cell) in x.iter_mut().enumerate() {
                let f = to_fixed_domain(curve(c, v as u8) as i32 * (n as i32 - 1));
                *cell = Cell { node: ((f >> 16) as usize * step[c]) as u16, rest: (f & 0xFFFF) as u16 };
            }
        }
        Grid { x, way: ways(step).map(|w| w.map(|w| w as u16)), across: across as u16, nodes }
    }

    /// One colour as 16 bits, before `FROM_16_TO_8` (the fourth is unused).
    #[inline(always)]
    fn words(&self, r: u8, g: u8, b: u8) -> [u32; 4] {
        self.between(self.x[0][r as usize], self.x[1][g as usize], self.x[2][b as usize])
    }

    /// `eval` for 16 bits a channel, each through its curve already, of a grid
    /// of `n` nodes along each.
    pub(super) fn eval16(&self, rgb: [u16; 3], n: usize) -> [u16; 3] {
        let cell = |v: u16, step: usize| {
            let f = to_fixed_domain(v as i32 * (n as i32 - 1));
            Cell { node: ((f >> 16) as usize * step) as u16, rest: (f & 0xFFFF) as u16 }
        };
        let [r, g, b, _] = self.between(cell(rgb[0], n * n), cell(rgb[1], n), cell(rgb[2], 1));
        [r as u16, g as u16, b as u16]
    }

    #[inline(always)]
    fn between(&self, x: Cell, y: Cell, z: Cell) -> [u32; 4] {
        let (rx, ry, rz) = (x.rest as u32, y.rest as u32, z.rest as u32);
        let way = self.way[Grid::order(rx, ry, rz)];
        let at = x.node.wrapping_add(y.node).wrapping_add(z.node);
        blend(
            [
                &self.nodes[at as usize],
                &self.nodes[at.wrapping_add(way[0]) as usize],
                &self.nodes[at.wrapping_add(way[1]) as usize],
                &self.nodes[at.wrapping_add(self.across) as usize],
            ],
            falling(rx, ry, rz),
        )
    }

    /// Which rests are not below which: bit 0 red and green, bit 1 green
    /// and blue, bit 2 red and blue.
    #[inline(always)]
    fn order(rx: u32, ry: u32, rz: u32) -> usize {
        (rx >= ry) as usize | (ry >= rz) as usize * 2 | (rx >= rz) as usize * 4
    }

    /// One colour as 8 bits: `PrelinEval8`, then `FROM_16_TO_8`.
    #[inline(always)]
    fn colour(&self, r: u8, g: u8, b: u8) -> [u8; 4] {
        self.words(r, g, b).map(|w| (w.wrapping_mul(65281).wrapping_add(8_388_608) >> 24) as u8)
    }

    /// One colour as 16 bits.
    pub(super) fn eval(&self, rgb: [u8; 3]) -> [u16; 3] {
        let [r, g, b, _] = self.words(rgb[0], rgb[1], rgb[2]);
        [r as u16, g as u16, b as u16]
    }

    /// The node a colour falls on exactly, if it does.
    pub(super) fn exact_node(&self, rgb: [u8; 3]) -> Option<usize> {
        let cells = [0, 1, 2].map(|c| self.x[c][rgb[c] as usize]);
        cells.iter().all(|c| c.rest == 0).then(|| cells.iter().map(|c| c.node as usize).sum())
    }

    pub(super) fn set(&mut self, node: usize, to: [u16; 3]) {
        self.nodes[node][..3].copy_from_slice(&to);
    }
}

impl Lcms {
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
            Lcms::Grid(grid) => {
                for p in px.chunks_exact_mut(4) {
                    let [r, g, b, _] = grid.colour(p[2], p[1], p[0]);
                    p[0] = b;
                    p[1] = g;
                    p[2] = r;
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
            Lcms::Grid(grid) => {
                for px in rgb.chunks_exact_mut(3) {
                    let [r, g, b, _] = grid.colour(px[0], px[1], px[2]);
                    px.copy_from_slice(&[r, g, b]);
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
        assert_eq!(sat_word(1.4999), 1);
        // Within 1/131072 below: rounded up, as LittleCMS's quick floor does.
        assert_eq!(sat_word(1.499999), 2);
        assert_eq!(sat_word(f64::NAN), 32767);
        assert_eq!(c_int(-2.5), -2);
        assert_eq!([c_int(f64::NAN), c_int(3e9), c_int(-3e9)], [i32::MIN; 3]);
    }

    #[test]
    fn srgb_colorants_sum_to_d50() {
        let m = srgb_colorants();
        for (i, w) in D50.iter().enumerate() {
            assert!((m[i].iter().sum::<f64>() - w).abs() < 1e-9, "{i}");
        }
    }

    /// The gathered, branch-free form of `Grid::words` against
    /// `PrelinEval8` as LittleCMS writes it, on nodes of noise (so that the
    /// sums wrap) and on colours with equal rests.
    #[test]
    fn a_grid_reads_as_prelineval8() {
        let mut seed = 99u32;
        let mut noise = move || {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (seed >> 16) as u16
        };
        const N: usize = 33;
        let table: Vec<[u16; 3]> = (0..N * N * N)
            .map(|_| {
                [(); 3].map(|_| match noise() & 3 {
                    0 => 0,
                    1 => 0xFFFF,
                    _ => noise().wrapping_mul(2),
                })
            })
            .collect();
        let index = std::cell::Cell::new(0);
        let grid = Grid::new(
            N,
            |_, v| to16(v),
            |_| {
                index.set(index.get() + 1);
                table[index.get() - 1]
            },
            |i, _| i as u16,
        );
        let littlecms = |rgb: [u8; 3]| {
            let f = rgb.map(|v| to_fixed_domain(to16(v) as i32 * 32));
            let [rx, ry, rz] = f.map(|f| f & 0xFFFF);
            let p = f.map(|f| (f >> 16) as usize);
            let d = |x: usize, y: usize, z: usize, c: usize| {
                let up = |k: usize, on: usize| p[k] + if f[k] & 0xFFFF == 0 { 0 } else { on };
                table[(up(0, x) * N + up(1, y)) * N + up(2, z)][c] as i32
            };
            [0, 1, 2].map(|c| {
                let c0 = d(0, 0, 0, c);
                let (c1, c2, c3) = if rx >= ry && ry >= rz {
                    (d(1, 0, 0, c) - c0, d(1, 1, 0, c) - d(1, 0, 0, c), d(1, 1, 1, c) - d(1, 1, 0, c))
                } else if rx >= rz && rz >= ry {
                    (d(1, 0, 0, c) - c0, d(1, 1, 1, c) - d(1, 0, 1, c), d(1, 0, 1, c) - d(1, 0, 0, c))
                } else if rz >= rx && rx >= ry {
                    (d(1, 0, 1, c) - d(0, 0, 1, c), d(1, 1, 1, c) - d(1, 0, 1, c), d(0, 0, 1, c) - c0)
                } else if ry >= rx && rx >= rz {
                    (d(1, 1, 0, c) - d(0, 1, 0, c), d(0, 1, 0, c) - c0, d(1, 1, 1, c) - d(1, 1, 0, c))
                } else if ry >= rz && rz >= rx {
                    (d(1, 1, 1, c) - d(0, 1, 1, c), d(0, 1, 0, c) - c0, d(0, 1, 1, c) - d(0, 1, 0, c))
                } else {
                    (d(1, 1, 1, c) - d(0, 1, 1, c), d(0, 1, 1, c) - d(0, 0, 1, c), d(0, 0, 1, c) - c0)
                };
                let rest = c1
                    .wrapping_mul(rx)
                    .wrapping_add(c2.wrapping_mul(ry))
                    .wrapping_add(c3.wrapping_mul(rz))
                    .wrapping_add(0x8001);
                (c0 + (rest.wrapping_add(rest >> 16) >> 16)) as u16
            })
        };
        for i in 0..300_000u32 {
            let v = noise();
            let rgb = match i % 4 {
                0 => [v as u8; 3],
                1 => [v as u8, v as u8, noise() as u8],
                _ => [v as u8, (v >> 8) as u8, noise() as u8],
            };
            assert_eq!(grid.eval(rgb), littlecms(rgb), "{rgb:?}");
            let [r, g, b, _] = grid.colour(rgb[0], rgb[1], rgb[2]);
            assert_eq!([r, g, b], littlecms(rgb).map(to8), "{rgb:?}");
        }
    }
}
