//! Colours that a file names by number (H.273's code points, `nclx` in a HEIF
//! file and the VUI in its stream) and no profile explains, made sRGB's; and the
//! one tone curve that brings HDR to a plain screen (PHASE6_DESIGN 5.1, rule 13).
//! HEIC (all its decoders), AVIF ([`of_avif`]) and JPEG XL go by it.
//!
//! A row comes in as `avif::yuv::Look::row` takes it ([`Look::row`]), as red,
//! green and blue ([`Light::rgb`]; [`Light::shown`] and [`Light::deep`] from a row
//! of each, in 8 and 16 bits), or as grey by a table ([`Light::greys`]).
//! In between: the matrix, the named curve undone, for PQ and HLG the tone curve,
//! the primaries brought to sRGB's in light, sRGB's curve.
//!
//! **The tone curve** is Rec. ITU-R BT.2390's: paper white, 203 nits, would be
//! white; what is darker than a knee stays as it is, and what is brighter, up to
//! 4,000 nits for PQ and to HLG's own 1,000, is rolled off below white. The
//! brightest of the three colours decides for all, so a hue stays what it is.

use std::sync::LazyLock;

use crate::avif::yuv::Sample;
use crate::small::nv12::{kr_kb, Siting};

/// The entries of a table over the values from 0 to 1.
const CURVE: usize = 1 << 14;
const SRGB: usize = 1 << 16;
/// Paper white in nits, and the brightest light of the two HDR curves.
const PAPER: f64 = 203.0;
const PQ_PEAK: f64 = 4000.0;
const HLG_PEAK: f64 = 1000.0;

/// H.273's code points.
pub(crate) const UNSPECIFIED: u16 = 2;
pub(crate) const BT709: u16 = 1;
pub(crate) const SRGB_CURVE: u16 = 13;
pub(crate) const PQ: u16 = 16;
pub(crate) const HLG: u16 = 18;

/// Whether a picture of `bits` bits in the named curve and primaries is taken for
/// sRGB as it stands. With 8 bits so is one that names television's curve and
/// primaries, or neither: Windows' codec leaves its numbers alone (measured
/// 2026-12-24), and it is to look the same on every system. With more bits Windows'
/// applies the curve where one of the two is named, and so does this.
pub(crate) fn is_srgb(primaries: u16, transfer: u16, bits: u8) -> bool {
    match transfer {
        SRGB_CURVE => matches!(primaries, BT709 | UNSPECIFIED),
        1 | UNSPECIFIED | 6 | 14 | 15 if bits == 8 => matches!(primaries, BT709 | UNSPECIFIED | 5 | 6),
        UNSPECIFIED => primaries == UNSPECIFIED,
        _ => false,
    }
}

/// What an AVIF without a profile that names these is brought to sRGB by: a profile
/// made here, or [`Light`]; neither: it is sRGB's.
///
/// Television's curves, or none, are taken for sRGB's, whatever the primaries and
/// the depth, and that curve in other primaries is a picture with a profile: so
/// Chrome and Firefox show them both (measured 2026-12-25), libavif leaves the
/// numbers alone, and what encoders write for ordinary pictures and video looks as
/// it was meant to. Every other curve goes by `Light`, whose 8 bits come after it:
/// light, PQ and HLG have too few dark levels in 8 bits for a profile to come later.
pub(crate) fn of_avif(primaries: u16, transfer: u16, grey: bool) -> (Option<Vec<u8>>, Option<Light>) {
    match transfer {
        4 | 5 | 7..=10 | PQ..=HLG => (None, Some(Light::new(primaries, transfer))),
        _ if grey => (None, None),
        _ => (profile(primaries), None),
    }
}

/// Light by one of H.273's transfer characteristics: 1 is white, for PQ 10,000
/// nits, for HLG the scene's brightest. A curve that isn't named or known counts
/// as BT.709's, as in Windows' codec where it applies one ([`is_srgb`]).
fn light(transfer: u16, v: f64) -> f64 {
    let bt709 = |v: f64| if v < 0.081 { v / 4.5 } else { ((v + 0.099) / 1.099).powf(1.0 / 0.45) };
    match transfer {
        4 => v.powf(2.2),
        5 => v.powf(2.8),
        7 => if v < 0.0913 { v / 4.0 } else { ((v + 0.1115) / 1.1115).powf(1.0 / 0.45) },
        8 => v,
        9 if v > 0.0 => 10f64.powf((v - 1.0) * 2.0),
        10 if v > 0.0 => 10f64.powf((v - 1.0) * 2.5),
        9 | 10 => 0.0,
        SRGB_CURVE => if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) },
        PQ => pq_light(v) / 10_000.0,
        17 => v.powf(2.6) * 52.37 / 48.0,
        HLG => if v <= 0.5 { v * v / 3.0 } else { (((v - 0.559_910_73) / 0.178_832_77).exp() + 0.284_668_92) / 12.0 },
        _ => bt709(v),
    }
}

const M1: f64 = 2610.0 / 16384.0;
const M2: f64 = 2523.0 / 32.0;
const C: [f64; 3] = [3424.0 / 4096.0, 2413.0 / 128.0, 2392.0 / 128.0];

/// Nits of a PQ value, and back (SMPTE ST 2084).
fn pq_light(v: f64) -> f64 {
    let p = v.powf(1.0 / M2);
    10_000.0 * ((p - C[0]).max(0.0) / (C[1] - C[2] * p)).powf(1.0 / M1)
}

fn pq_of(nits: f64) -> f64 {
    let y = (nits / 10_000.0).powf(M1);
    ((C[0] + C[1] * y) / (1.0 + C[2] * y)).powf(M2)
}

/// BT.2390's curve (5.4.1): what `nits` of a picture that goes up to `peak` are
/// where [`PAPER`] is the most there is.
fn rolled(nits: f64, peak: f64) -> f64 {
    let whole = pq_of(peak);
    let (e, most) = (pq_of(nits.min(peak)) / whole, pq_of(PAPER) / whole);
    let knee = 1.5 * most - 0.5;
    if e <= knee {
        return nits;
    }
    let t = (e - knee) / (1.0 - knee);
    let (t2, t3) = (t * t, t * t * t);
    pq_light(((2.0 * t3 - 3.0 * t2 + 1.0) * knee + (t3 - 2.0 * t2 + t) * (1.0 - knee) + (3.0 * t2 - 2.0 * t3) * most) * whole)
}

type Rows = [[f64; 3]; 3];

fn times(a: Rows, b: Rows) -> Rows {
    std::array::from_fn(|r| std::array::from_fn(|c| (0..3).map(|k| a[r][k] * b[k][c]).sum()))
}

fn inverse(m: Rows) -> Rows {
    let minor = |r: usize, c: usize| {
        let (r1, r2, c1, c2) = ((r + 1) % 3, (r + 2) % 3, (c + 1) % 3, (c + 2) % 3);
        m[r1][c1] * m[r2][c2] - m[r1][c2] * m[r2][c1]
    };
    let det: f64 = (0..3).map(|c| m[0][c] * minor(0, c)).sum();
    std::array::from_fn(|r| std::array::from_fn(|c| minor(c, r) / det))
}

/// The chromaticities of H.273's colour primaries: red, green, blue, white.
/// Not said, or none there is: BT.709's.
fn chromaticities(primaries: u16) -> Corners {
    const D65: (f64, f64) = (0.3127, 0.3290);
    const C: (f64, f64) = (0.310, 0.316);
    match primaries {
        4 => [(0.67, 0.33), (0.21, 0.71), (0.14, 0.08), C],
        5 => [(0.64, 0.33), (0.29, 0.60), (0.15, 0.06), D65],
        6 | 7 => [(0.630, 0.340), (0.310, 0.595), (0.155, 0.070), D65],
        8 => [(0.681, 0.319), (0.243, 0.692), (0.145, 0.049), C],
        9 => [(0.708, 0.292), (0.170, 0.797), (0.131, 0.046), D65],
        10 => [(1.0, 0.0), (0.0, 1.0), (0.0, 0.0), (1.0 / 3.0, 1.0 / 3.0)],
        11 => [(0.680, 0.320), (0.265, 0.690), (0.150, 0.060), (0.314, 0.351)],
        12 => [(0.680, 0.320), (0.265, 0.690), (0.150, 0.060), D65],
        22 => [(0.630, 0.340), (0.295, 0.605), (0.155, 0.077), D65],
        _ => SRGB_CORNERS,
    }
}

/// Where red, green, blue and white lie.
pub(crate) type Corners = [(f64, f64); 4];

/// sRGB's.
pub(crate) const SRGB_CORNERS: Corners = [(0.640, 0.330), (0.300, 0.600), (0.150, 0.060), (0.3127, 0.3290)];

/// D50 as ICC profiles have it, in XYZ.
const D50: [f64; 3] = [0.9642, 1.0, 0.8249];

fn xyz((x, y): (f64, f64)) -> [f64; 3] {
    if y == 0.0 { [x, y, 1.0 - x - y] } else { [x / y, 1.0, (1.0 - x - y) / y] }
}

/// Light in the primaries as XYZ, its white brought to D65.
fn to_xyz(primaries: u16) -> Rows {
    adapted(chromaticities(primaries), xyz((0.3127, 0.3290)))
}

/// Light between these corners as XYZ, its white brought to `to` (Bradford's way).
fn adapted(corners: Corners, to: [f64; 3]) -> Rows {
    const BRADFORD: Rows = [[0.8951, 0.2664, -0.1614], [-0.7502, 1.7135, 0.0367], [0.0389, -0.0685, 1.0296]];
    let [r, g, b, w] = corners.map(xyz);
    let own: Rows = std::array::from_fn(|k| [r[k], g[k], b[k]]);
    let across = |m: Rows, v: [f64; 3]| -> [f64; 3] { std::array::from_fn(|r| (0..3).map(|c| m[r][c] * v[c]).sum()) };
    let much = across(inverse(own), w);
    let own: Rows = std::array::from_fn(|r| std::array::from_fn(|c| own[r][c] * much[c]));
    let (from, to) = (across(BRADFORD, w), across(BRADFORD, to));
    let scale: Rows = std::array::from_fn(|r| std::array::from_fn(|c| if r == c { to[r] / from[r] } else { 0.0 }));
    times(times(inverse(BRADFORD), times(scale, BRADFORD)), own)
}

/// What brings light between these corners to light in sRGB's primaries; None: it is.
pub(crate) fn to_srgb(corners: Corners) -> Option<[[f32; 3]; 3]> {
    let near = |(a, b): (&(f64, f64), &(f64, f64))| (a.0 - b.0).abs() < 1e-4 && (a.1 - b.1).abs() < 1e-4;
    let same = corners.iter().zip(&SRGB_CORNERS).all(near);
    (!same).then(|| times(inverse(to_xyz(BT709)), adapted(corners, xyz((0.3127, 0.3290)))).map(|r| r.map(|v| v as f32)))
}

/// A profile for sRGB's curve in other primaries than sRGB's: version 2, with the
/// curve as a table. None for sRGB's own, or a number that names none.
fn profile(primaries: u16) -> Option<Vec<u8>> {
    // (No name with "sRGB" in it: `export::colour_plan` would keep the profile.)
    let name = match primaries {
        4 => "BT.470 M",
        5 => "BT.601 (625 lines)",
        6 | 7 => "BT.601 (525 lines)",
        8 => "Generic film",
        9 => "BT.2020",
        10 => "CIE XYZ",
        11 => "DCI-P3",
        12 => "Display P3",
        22 => "EBU Tech. 3213-E",
        _ => return None,
    };
    let corners = adapted(chromaticities(primaries), D50);
    let fixed = |v: [f64; 3]| v.map(|v| ((v * 65536.0).round() as i32).to_be_bytes()).concat();
    let point = |v: [f64; 3]| [b"XYZ \0\0\0\0".to_vec(), fixed(v)].concat();
    let text = [name.as_bytes(), b"\0"].concat();
    let desc = [b"desc\0\0\0\0", &(text.len() as u32).to_be_bytes()[..], &text, &[0; 78]].concat();
    const STEPS: u32 = 1024;
    let level = |i: u32| ((light(SRGB_CURVE, f64::from(i) / f64::from(STEPS - 1)) * 65535.0).round() as u16).to_be_bytes();
    let curve = [b"curv\0\0\0\0", &STEPS.to_be_bytes()[..], &(0..STEPS).flat_map(level).collect::<Vec<u8>>()].concat();
    let tags: [(&[&[u8; 4]], Vec<u8>); 7] = [
        (&[b"desc"], desc),
        (&[b"cprt"], b"text\0\0\0\0No copyright, use freely\0".to_vec()),
        (&[b"wtpt"], point(D50)),
        (&[b"rXYZ"], point(corners.map(|r| r[0]))),
        (&[b"gXYZ"], point(corners.map(|r| r[1]))),
        (&[b"bXYZ"], point(corners.map(|r| r[2]))),
        (&[b"rTRC", b"gTRC", b"bTRC"], curve),
    ];
    let count: usize = tags.iter().map(|t| t.0.len()).sum();
    let (mut list, mut data) = ((count as u32).to_be_bytes().to_vec(), Vec::new());
    for (names, tag) in &tags {
        let at = (132 + 12 * count + data.len()) as u32;
        for name in *names {
            [**name, at.to_be_bytes(), (tag.len() as u32).to_be_bytes()].iter().for_each(|v| list.extend(v));
        }
        data.extend(tag);
        data.resize(data.len().next_multiple_of(4), 0);
    }
    let mut head = vec![0; 128];
    head[..4].copy_from_slice(&((128 + list.len() + data.len()) as u32).to_be_bytes());
    head[8..10].copy_from_slice(&[2, 0x10]);
    head[12..24].copy_from_slice(b"mntrRGB XYZ ");
    head[24..36].copy_from_slice(&[7, 0xEA, 0, 12, 0, 25, 0, 0, 0, 0, 0, 0]);
    head[36..40].copy_from_slice(b"acsp");
    head[68..80].copy_from_slice(&fixed(D50));
    Some([head, list, data].concat())
}

/// sRGB's number (0 to 1) for light.
fn coded(l: f64) -> f64 {
    if l <= 0.003_130_8 { 12.92 * l } else { 1.055 * l.powf(1.0 / 2.4) - 0.055 }
}

/// sRGB's numbers for light from 0 to 1: in 8 bits, and up to 65,535.
static SHOWN: LazyLock<Vec<u8>> = LazyLock::new(|| (0..=SRGB).map(|i| (coded(i as f64 / SRGB as f64) * 255.0).round() as u8).collect());
static DEEP: LazyLock<Vec<f32>> = LazyLock::new(|| (0..=SRGB).map(|i| (coded(i as f64 / SRGB as f64) * 65535.0) as f32).collect());

/// Light as sRGB's number of 16 bits.
#[inline(always)]
fn deep_level(table: &[f32], l: f32) -> u16 {
    let at = l.clamp(0.0, 1.0) * SRGB as f32;
    let i = (at as usize).min(SRGB - 1);
    (table[i] + (table[i + 1] - table[i]) * (at - i as f32) + 0.5) as u16
}

/// `x` to the power of 0.2, for what isn't below 0, to an f32's last bits: a guess by the
/// exponent and three of Newton's steps, in a tenth of `powf`'s time. (Of 0 it gives a
/// little more than 0.)
#[inline(always)]
fn fifth_root(x: f32) -> f32 {
    let mut y = f32::from_bits(x.to_bits() / 5 + 0x32CC_CCCD);
    for _ in 0..3 {
        let square = y * y;
        y = 0.8 * y + 0.2 * x / (square * square);
    }
    y
}

/// How a value becomes light.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Curve {
    /// One of H.273's transfer characteristics.
    Named(u16),
    /// The value to this power.
    Power(f64),
}

/// What HDR's light is multiplied by, for the brightest of a pixel's three colours.
#[derive(Clone, PartialEq, Debug)]
enum Tone {
    None,
    /// By the entry of the curve's table.
    Pq(Vec<f32>),
    /// By the square root of the light on the screen, 1 for 1,000 nits.
    Hlg(Vec<f32>),
}

/// The curve and the primaries a file names, on the way to sRGB.
#[derive(Clone, PartialEq, Debug)]
pub(crate) struct Light {
    /// Light for the values from 0 to 1; 1 is the screen's white.
    curve: Vec<f32>,
    tone: Tone,
    /// To light in sRGB's primaries; None: they are.
    primaries: Option<[[f32; 3]; 3]>,
    /// [`SHOWN`].
    srgb: &'static [u8],
}

impl Light {
    pub fn new(primaries: u16, transfer: u16) -> Light {
        Light::between(chromaticities(primaries), Curve::Named(transfer))
    }

    pub fn between(corners: Corners, by: Curve) -> Light {
        let steps = |n: usize| (0..=n).map(move |i| i as f64 / n as f64);
        let curve = steps(CURVE).map(|v| match by {
            Curve::Named(PQ) => light(PQ, v) * 10_000.0 / PAPER,
            Curve::Named(transfer) => light(transfer, v),
            Curve::Power(p) => v.powf(p),
        } as f32).collect();
        let tone = match by {
            Curve::Named(PQ) => Tone::Pq(steps(CURVE).map(pq_light).map(|n| if n > 0.0 { (rolled(n, PQ_PEAK) / n) as f32 } else { 1.0 }).collect()),
            Curve::Named(HLG) => {
                let nits = steps(CURVE).map(|v| v * v * HLG_PEAK);
                Tone::Hlg(nits.map(|n| (if n > 0.0 { rolled(n, HLG_PEAK) / n } else { 1.0 } * HLG_PEAK / PAPER) as f32).collect())
            }
            _ => Tone::None,
        };
        Light { curve, tone, primaries: to_srgb(corners), srgb: &SHOWN }
    }

    /// A pixel's red, green and blue (0 to 1, held to it) as sRGB.
    #[inline(always)]
    fn pixel(&self, rgb: [f32; 3]) -> [u8; 3] {
        // (`as` gives 0 for what is no number.)
        self.light(rgb.map(|v| ((v * CURVE as f32 + 0.5) as usize).min(CURVE))).map(|v| self.byte(v))
    }

    #[inline(always)]
    fn byte(&self, light: f32) -> u8 {
        self.srgb[((light * SRGB as f32 + 0.5) as usize).min(SRGB)]
    }

    /// A pixel as light in sRGB's primaries, 1 being white; `at`: its entries of the curve.
    #[inline(always)]
    fn light(&self, at: [usize; 3]) -> [f32; 3] {
        let mut l = at.map(|i| self.curve[i]);
        match &self.tone {
            Tone::None => {}
            Tone::Pq(gain) => {
                let g = gain[at[0].max(at[1]).max(at[2])];
                l = l.map(|v| v * g);
            }
            Tone::Hlg(gain) => {
                // The screen's light: the scene's by the system's gamma, 1.2 at 1,000 nits.
                let scene = fifth_root(0.2627 * l[0] + 0.6780 * l[1] + 0.0593 * l[2]);
                let most = l[0].max(l[1]).max(l[2]) * scene;
                let g = scene * gain[((most.sqrt() * CURVE as f32 + 0.5) as usize).min(CURVE)];
                l = l.map(|v| v * g);
            }
        }
        if let Some(m) = &self.primaries {
            l = std::array::from_fn(|r| m[r][0] * l[0] + m[r][1] * l[1] + m[r][2] * l[2]);
        }
        l
    }

    /// The same of numbers of 16 bits.
    #[inline(always)]
    fn light_of(&self, rgb: [u16; 3]) -> [f32; 3] {
        self.light(rgb.map(|v| (usize::from(v) + 2) >> 2))
    }

    /// A pixel's red, green and blue of 16 bits as sRGB.
    #[inline(always)]
    pub fn one(&self, rgb: [u16; 3]) -> [u8; 3] {
        self.light_of(rgb).map(|v| self.byte(v))
    }

    /// Rows of red, green and blue of 16 bits as packed sRGB.
    pub fn shown(&self, [r, g, b]: [&[u16]; 3], out: &mut [u8]) {
        for (((px, &r), &g), &b) in out.chunks_exact_mut(3).zip(r).zip(g).zip(b) {
            px.copy_from_slice(&self.one([r, g, b]));
        }
    }

    /// The same in 16 bits.
    #[inline(always)]
    pub fn one_deep(&self, rgb: [u16; 3]) -> [u16; 3] {
        self.light_of(rgb).map(|v| deep_level(&DEEP, v))
    }

    /// And made sRGB's where they are, with all of their bits.
    pub fn deep(&self, [r, g, b]: [&mut [u16]; 3]) {
        let table = &DEEP[..];
        for ((r, g), b) in r.iter_mut().zip(g).zip(b) {
            [*r, *g, *b] = self.light_of([*r, *g, *b]).map(|v| deep_level(table, v));
        }
    }

    /// A row of 16-bit red, green and blue (65,535 is 1), `each` samples to a pixel,
    /// as sRGB.
    pub fn rgb(&self, row: &[u16], each: usize, out: &mut [u8]) {
        for (px, v) in out.chunks_exact_mut(3).zip(row.chunks_exact(each)) {
            px.copy_from_slice(&self.pixel([v[0], v[1], v[2]].map(|v| f32::from(v) / 65535.0)));
        }
    }

    /// What each sample of `bits` bits of a grey picture is.
    pub fn greys(&self, bits: u8, full_range: bool) -> Vec<u8> {
        let max = (1u32 << bits) - 1;
        let one = 1 << (bits - 8);
        let (black, span) = if full_range { (0, max) } else { (16 * one, 219 * one) };
        (0..=max).map(|v| self.pixel([(v as f32 - black as f32) / span as f32; 3])[0]).collect()
    }
}

/// How a picture's Y, U and V become sRGB.
#[derive(Clone, PartialEq, Debug)]
pub(crate) struct Look {
    light: Light,
    /// Red, green and blue of a luma sample, of U and V in sixteenths, and what is added.
    luma: f32,
    rgb: [[f32; 2]; 3],
    off: f32,
    /// As in `yuv::Look`.
    across: Option<[[f32; 3]; 2]>,
}

impl Look {
    /// `matrix`: H.273's code; None for one that is no matrix over Y, U and V.
    /// `bits`, `full_range`, `halved` and `siting` as `yuv::Matrix` and `yuv::Look`
    /// have them.
    pub fn new(light: Light, matrix: u16, primaries: u16, full_range: bool, bits: u8, halved: bool, siting: &Siting) -> Option<Look> {
        let weights = if matrix == 8 {
            [[-1.0, 1.0], [1.0, 0.0], [-1.0, -1.0]]
        } else {
            let (kr, kb) = if matrix == 12 {
                let m = to_xyz(primaries);
                (m[1][0], m[1][2])
            } else {
                kr_kb(u8::try_from(matrix).ok()?)?
            };
            let (kg, r, b) = (1.0 - kr - kb, 2.0 * (1.0 - kr), 2.0 * (1.0 - kb));
            [[0.0, r], [-b * kb / kg, -r * kr / kg], [b, 0.0]]
        };
        let (max, one) = (f64::from((1 << bits) - 1), f64::from(1 << (bits - 8)));
        let (black, luma, chroma) = if full_range { (0.0, max, max) } else { (16.0 * one, 219.0 * one, 224.0 * one) };
        Some(Look {
            light,
            luma: (1.0 / luma) as f32,
            rgb: weights.map(|w| w.map(|v| (v / (chroma * 16.0)) as f32)),
            off: (-black / luma) as f32,
            across: halved.then(|| siting.across().map(|w| w.map(f32::from))),
        })
    }

    /// One row, taken as `yuv::Look::row` takes it.
    pub fn row<T: Sample>(&self, y: &[T], uv: &[i16], out: &mut [u8]) {
        assert!(uv.len() >= 2 * if self.across.is_some() { y.len().div_ceil(2) + 2 } else { y.len() } && out.len() >= 3 * y.len());
        for (x, (&luma, px)) in y.iter().zip(out.chunks_exact_mut(3)).enumerate() {
            let c = |i: usize| match &self.across {
                Some(w) => {
                    let (near, w) = (&uv[x / 2 * 2 + i..], &w[x % 2]);
                    f32::from(near[0]) * w[0] + f32::from(near[2]) * w[1] + f32::from(near[4]) * w[2]
                }
                None => 4.0 * f32::from(uv[2 * x + i]),
            };
            let (l, u, v) = (f32::from(luma.number()) * self.luma + self.off, c(0), c(1));
            px.copy_from_slice(&self.light.pixel(self.rgb.map(|w| l + u * w[0] + v * w[1])));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(light: &Light, v: [f64; 3]) -> [u8; 3] {
        light.pixel(v.map(|v| v as f32))
    }

    #[test]
    fn what_is_srgb_stays_what_it_is() {
        let srgb = Light::new(1, 13);
        for v in 0..=255u8 {
            let mut out = [0; 3];
            srgb.rgb(&[u16::from(v) * 257; 3], 3, &mut out);
            assert_eq!(out, [v; 3]);
        }
        assert_eq!(srgb.greys(8, true), (0..=255).collect::<Vec<u8>>());
        assert_eq!((srgb.greys(8, false)[16], srgb.greys(8, false)[235], srgb.greys(10, false)[940]), (0, 255, 255));
    }

    #[test]
    fn eight_bits_in_television_s_colours_are_taken_as_they_are() {
        for (p, t) in [(2, 2), (1, 1), (1, 2), (2, 1), (1, 6), (6, 6), (1, 14), (1, 15), (1, 13)] {
            assert!(is_srgb(p, t, 8), "{p} {t}");
            assert_eq!(is_srgb(p, t, 10), t == SRGB_CURVE || (p, t) == (2, 2), "{p} {t}");
        }
        for (p, t) in [(12, 13), (12, 1), (9, 1), (9, 14), (1, 8), (1, 16), (1, 18), (6, 13)] {
            assert!(!is_srgb(p, t, 8) && !is_srgb(p, t, 10), "{p} {t}");
        }
    }

    #[test]
    fn an_avif_is_srgb_s_as_browsers_have_it() {
        for t in [0, 1, 2, 3, 6, 11, 12, 13, 14, 15, 200] {
            for p in [0, 1, 2, 3, 250] {
                assert_eq!(of_avif(p, t, false), (None, None), "{p} {t}");
            }
            for p in [4, 5, 6, 7, 8, 9, 10, 11, 12, 22] {
                assert_eq!(of_avif(p, t, true), (None, None), "grey, {p} {t}");
                let (Some(icc), None) = of_avif(p, t, false) else { panic!("{p} {t}") };
                // The profile's road and this module's are one.
                let name = crate::colour::profile_name(Some(&icc)).unwrap().unwrap();
                assert!(!crate::export::colour_plan::profile_is_print_ready(Some(&name)), "{name}");
                let to = crate::colour::plan(Some(&icc), false).unwrap().unwrap_or_else(|| panic!("{name} is no sRGB"));
                let light = Light::new(p, SRGB_CURVE);
                for px in [[0u8, 0, 0], [255, 255, 255], [200, 100, 50], [20, 200, 90], [90, 80, 85], [255, 0, 0], [3, 5, 4], [128, 128, 128]] {
                    let (mut a, mut b) = (px, [0; 3]);
                    to.convert(&mut a).unwrap();
                    light.rgb(&px.map(|v| u16::from(v) * 257), 3, &mut b);
                    assert!(a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= 1), "{name}, {px:?}: {a:?} {b:?}");
                }
            }
        }
        for t in [4, 5, 7, 8, 9, 10, 16, 17, 18] {
            assert!(matches!(of_avif(1, t, true), (None, Some(_))), "{t}");
        }
    }

    #[test]
    fn a_fifth_root_is_the_power() {
        let (mut x, mut worst) = (1e-9f32, 0f64);
        while x < 1.1 {
            let want = f64::from(x).powf(0.2);
            worst = worst.max((f64::from(fifth_root(x)) / want - 1.0).abs());
            x *= 1.000_01;
        }
        assert!(worst < 3e-7, "{worst}");
        assert!((0.0..1e-6).contains(&(0.0 * fifth_root(0.0))) && fifth_root(0.0) < 0.01);
    }

    #[test]
    fn sixteen_bits_are_the_eight_with_more() {
        for (p, t) in [(9, PQ), (9, HLG), (12, 8), (1, 4)] {
            let light = Light::new(p, t);
            let (mut seed, n) = (3u32, 4000);
            let rows: [Vec<u16>; 3] = std::array::from_fn(|_| {
                (0..n).map(|i| if i < 40 { i * 1680 } else { seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223); (seed >> 14) as u16 }).collect()
            });
            let mut out = vec![0; 3 * n as usize];
            light.shown([&rows[0], &rows[1], &rows[2]], &mut out);
            let mut deep = rows.clone();
            let [r, g, b] = &mut deep;
            light.deep([r, g, b]);
            for (i, px) in out.chunks_exact(3).enumerate() {
                let was = [rows[0][i], rows[1][i], rows[2][i]];
                let plain = light.pixel(was.map(|v| f32::from(v) / 65535.0));
                for c in 0..3 {
                    assert!((f32::from(deep[c][i]) / 257.0 - f32::from(px[c])).abs() < 0.7, "{p} {t} {was:?}: {px:?}");
                    assert!(plain[c].abs_diff(px[c]) <= 1, "{p} {t} {was:?}: {plain:?} {px:?}");
                }
            }
        }
    }

    #[test]
    fn primaries_and_curves_are_the_standards() {
        // White stays white whatever the primaries; Display P3's red is beyond sRGB's.
        for p in [1, 2, 4, 5, 6, 7, 8, 9, 10, 11, 12, 22, 250] {
            for t in [1, 4, 5, 6, 7, 8, 13, 14, 15] {
                assert_eq!(one(&Light::new(p, t), [1.0; 3]), [255; 3], "{p} {t}");
                assert_eq!(one(&Light::new(p, t), [0.0; 3]), [0; 3], "{p} {t}");
            }
        }
        assert_eq!(one(&Light::new(12, 13), [1.0, 0.0, 0.0]), [255, 0, 0]);
        // Display P3 (200, 100, 50) and BT.2020 light 0.5, 0.25, 0.125, worked out apart from this.
        let near = |got: [u8; 3], want: [u8; 3]| got.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 1);
        let p3 = one(&Light::new(12, 13), [200.0 / 255.0, 100.0 / 255.0, 50.0 / 255.0]);
        assert!(near(p3, [215, 93, 31]), "{p3:?}");
        let wide = one(&Light::new(9, 8), [0.5, 0.25, 0.125]);
        assert!(near(wide, [214, 129, 91]), "{wide:?}");
        // BT.709's curve is a little darker than sRGB's in the middle.
        assert_eq!(one(&Light::new(1, 1), [0.5; 3]), [139; 3]);
        assert_eq!(one(&Light::new(1, 2), [0.5; 3]), [139; 3], "a curve not named");
        assert_eq!(one(&Light::new(1, 4), [0.5; 3]), [128; 3]);
    }

    /// The numbers written down in PHASE6_DESIGN 5.1.
    #[test]
    fn hdr_is_brought_to_the_screen_by_one_curve() {
        let grey = |t: u16, nits: f64| -> u8 {
            let v = if t == PQ {
                pq_of(nits)
            } else {
                // The scene's light behind `nits` of a grey, then HLG's curve.
                let e = (nits / HLG_PEAK).powf(1.0 / 1.2);
                if e <= 1.0 / 12.0 { (3.0 * e).sqrt() } else { 0.178_832_77 * (12.0 * e - 0.284_668_92).ln() + 0.559_910_73 }
            };
            let px = one(&Light::new(9, t), [v; 3]);
            assert!(px[0].abs_diff(px[1]) <= 1 && px[1].abs_diff(px[2]) <= 1, "{px:?}");
            px[1]
        };
        assert_eq!([1.0, 10.0, 26.0, 100.0, 203.0, 1000.0, 4000.0].map(|n| grey(PQ, n)), [15, 63, 100, 174, 208, 250, 255]);
        assert_eq!([1.0, 10.0, 26.0, 100.0, 203.0, 1000.0].map(|n| grey(HLG, n)), [15, 63, 100, 186, 229, 255]);
        assert_eq!(grey(PQ, 10_000.0), 255);
        // A bright colour keeps its hue: its light is made less in all three alike.
        let light = Light::new(1, PQ);
        let px = one(&light, [pq_of(2000.0), pq_of(1000.0), pq_of(500.0)]);
        let back = px.map(|v| light_of(v));
        assert!((back[0] / back[1] - 2.0).abs() < 0.05 && (back[1] / back[2] - 2.0).abs() < 0.05, "{px:?}");
        // It never goes down.
        let steps: Vec<u8> = (0..=1000).map(|i| one(&light, [f64::from(i) / 1000.0; 3])[0]).collect();
        assert!(steps.windows(2).all(|w| w[0] <= w[1]));
    }

    fn light_of(v: u8) -> f64 {
        light(13, f64::from(v) / 255.0)
    }

    #[test]
    fn a_row_is_its_matrix_then_its_light() {
        use crate::avif::yuv;
        let siting = Siting::new(0).unwrap();
        for (matrix, full, bits, halved) in [(9, false, 10, true), (6, true, 8, true), (1, false, 8, false), (12, true, 10, false), (8, true, 8, false)] {
            let w = 37;
            let middle = 1i32 << (bits - 1);
            let mut seed = 5u32;
            let mut next = |below: i32| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 8) as i32 % below
            };
            let y: Vec<u16> = (0..w).map(|_| next(2 * middle) as u16).collect();
            let n = if halved { w / 2 + 3 } else { w };
            let uv: Vec<i16> = (0..2 * n).map(|_| (next(middle) - middle / 2) as i16 * 4).collect();
            let plain = yuv::Look::new(yuv::Matrix::new(matrix, 12, full, bits).unwrap(), halved, &siting);
            // With sRGB's own curve and primaries it is the plain converter's to a level.
            let named = Look::new(Light::new(1, 13), matrix, 12, full, bits, halved, &siting).unwrap();
            let (mut a, mut b) = (vec![0; 3 * w], vec![0; 3 * w]);
            plain.row(&y, &uv, &mut a);
            named.row(&y, &uv, &mut b);
            assert!(a.iter().zip(&b).all(|(a, b)| a.abs_diff(*b) <= 1), "{matrix} {full} {bits} {halved}: {a:?} {b:?}");
        }
        assert!(Look::new(Light::new(1, 13), 0, 1, true, 8, true, &siting).is_none());
        assert!(Look::new(Light::new(1, 13), 14, 1, true, 10, true, &siting).is_none());
    }
}
