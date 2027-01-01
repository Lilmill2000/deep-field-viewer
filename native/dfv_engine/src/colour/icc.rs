//! The tags of an ICC profile, read as LittleCMS 2.19 reads them
//! (`cmsReadTag`, cmsio0.c, and the type readers of cmstypes.c), into the
//! stages its pipelines are made of (`pipe::Stage`).
//!
//! The port has its own reader, not moxcms's: LittleCMS's rules decide what
//! a profile means (which types a tag may have, a read that may run past
//! the tag but not past the profile, a grid of 1 point refused, the
//! `lutAtoB` parts it takes), and moxcms gives the tables as numbers it has
//! already scaled its own way. Only the tags a picture's way to sRGB needs
//! are read here: colorants, curves, and the device-to-PCS tables (A2Bx as
//! `mft1`, `mft2` or `mAB `, D2Bx as `mpet`).
//!
//! LittleCMS 2.20 (the version inside libvips 8.18.8) reads these tags the
//! same, except that it refuses an `mpet` of more than 50 elements (`many`).

use super::pipe::{Clut, Curve, Kind, Matrix, Seg, Stage, MINUS_INF, PLUS_INF};
use super::Tag;
use crate::room;

/// LittleCMS's `cmsMAXCHANNELS`.
const MAX_CHANNELS: usize = 16;
/// LittleCMS's `MAX_INPUT_DIMENSIONS`.
const MAX_INPUTS: usize = 15;

/// Why a profile has no pipeline here.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum No {
    /// LittleCMS cannot build the transform (a tag missing, or one it fails
    /// to read, or stages that do not fit together).
    Refused(&'static str),
    /// LittleCMS may build it, by a way this port does not follow.
    NotPorted(&'static str),
}

/// A profile LittleCMS opens, for reading its tags.
#[derive(Clone, Copy)]
pub(super) struct Icc<'a> {
    pub(super) data: &'a [u8],
    pub(super) tags: &'a [Tag],
}

/// LittleCMS's memory reader: every read is checked against the whole
/// profile, not against the tag.
struct Cur<'a> {
    d: &'a [u8],
    at: usize,
}

impl<'a> Cur<'a> {
    fn seek(&mut self, to: u32) -> Option<()> {
        (to as usize <= self.d.len()).then(|| self.at = to as usize)
    }
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(n)?;
        let s = self.d.get(self.at..end)?;
        self.at = end;
        Some(s)
    }
    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }
    fn u16(&mut self) -> Option<u16> {
        self.take(2).map(|b| u16::from_be_bytes([b[0], b[1]]))
    }
    fn u32(&mut self) -> Option<u32> {
        self.take(4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn sig(&mut self) -> Option<[u8; 4]> {
        self.take(4).map(|b| [b[0], b[1], b[2], b[3]])
    }
    /// `_cmsRead15Fixed16Number`.
    fn s15(&mut self) -> Option<f64> {
        self.u32().map(|v| v as i32 as f64 / 65536.0)
    }
    /// `_cmsReadFloat32Number`: absurd values, infinities, NaNs and
    /// denormals are refused.
    fn f32(&mut self) -> Option<f32> {
        let v = f32::from_bits(self.u32()?);
        (v as f64 <= 1e20 && v as f64 >= -1e20 && (v == 0.0 || v.is_normal())).then_some(v)
    }
    fn u16s(&mut self, n: usize) -> Option<Vec<u16>> {
        let b = self.take(n.checked_mul(2)?)?;
        room::or_left_out(room::collected(n, b.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]]))))
    }
    /// `_cmsReadAlignment`: on to the next multiple of 4 from the profile's
    /// start.
    fn align(&mut self) -> Option<()> {
        self.take(self.at.next_multiple_of(4) - self.at).map(|_| ())
    }
}

/// The number of nodes of a grid (`CubeSize`), None where LittleCMS gives 0.
fn cube(grid: &[usize]) -> Option<usize> {
    let mut n = 1u64;
    for &d in grid.iter().rev() {
        if d <= 1 {
            return None;
        }
        n = n.checked_mul(d as u64).filter(|&n| n <= u32::MAX as u64)?;
    }
    (n <= u32::MAX as u64 / 15).then_some(n as usize)
}

/// `_cmsMAT3isIdentity`: each number within 1/65535.
pub(super) fn is_identity(m: &[f64], tolerance: f64) -> bool {
    m.iter().enumerate().all(|(i, v)| (v - if i % 4 == 0 { 1.0 } else { 0.0 }).abs() < tolerance)
}

/// `_cmsMAT3isIdentity`'s tolerance.
pub(super) const IDENTITY: f64 = 1.0 / 65535.0;

fn stages_fit(stages: &[Stage]) -> bool {
    stages.windows(2).all(|w| w[0].outputs() == w[1].inputs())
}

impl<'a> Icc<'a> {
    pub(super) fn has(&self, sig: &[u8; 4]) -> bool {
        self.tags.iter().any(|t| &t.sig == sig)
    }

    /// The connection space is Lab.
    pub(super) fn lab(&self) -> bool {
        &self.data[20..24] == b"Lab "
    }

    /// A cursor after the tag's 8-byte type base, and the type
    /// (`cmsReadTag`, `_cmsReadTypeBase`). A linked tag has the same offset
    /// and size as the tag it is linked to, so reading it in place reads the
    /// same bytes.
    fn open(&self, sig: &[u8; 4]) -> Option<([u8; 4], Cur<'a>, u32)> {
        let tag = self.tags.iter().find(|t| &t.sig == sig)?;
        if tag.size < 8 {
            return None;
        }
        let mut c = Cur { d: self.data, at: 0 };
        c.seek(tag.offset)?;
        let ty = c.sig()?;
        c.take(4)?;
        Some((ty, c, tag.offset))
    }

    /// An XYZ tag (`Type_XYZ_Read`): a colorant.
    pub(super) fn xyz(&self, sig: &[u8; 4]) -> Option<[f64; 3]> {
        let (ty, mut c, _) = self.open(sig)?;
        // 0x17A505B8: cmsCorbisBrokenXYZtype, read the same way.
        if &ty != b"XYZ " && ty != [0x17, 0xA5, 0x05, 0xB8] {
            return None;
        }
        Some([c.s15()?, c.s15()?, c.s15()?])
    }

    /// A curve tag: rTRC, gTRC, bTRC or kTRC.
    pub(super) fn curve(&self, sig: &[u8; 4]) -> Option<Curve> {
        let (ty, mut c, _) = self.open(sig)?;
        // 0x9478EE00: cmsMonacoBrokenCurveType, allowed on the three TRCs.
        if ty == [0x94, 0x78, 0xEE, 0x00] && sig != b"kTRC" {
            return read_curv(&mut c);
        }
        embedded_curve(&ty, &mut c)
    }

    /// An A2Bx tag, and whether it is an `mft2` (whose Lab is in the
    /// version 2 encoding).
    pub(super) fn a2b(&self, sig: &[u8; 4]) -> Option<(Vec<Stage>, bool)> {
        let (ty, mut c, base) = self.open(sig)?;
        let stages = match &ty {
            b"mft1" => read_lut(&mut c, false)?,
            b"mft2" => read_lut(&mut c, true)?,
            b"mAB " => read_mab(&mut c, base)?,
            _ => return None,
        };
        Some((stages, &ty == b"mft2"))
    }

    /// Whether a D2Bx tag has more elements than LittleCMS 2.20 takes. 2.19
    /// has no limit: a tag of 166 KB can list one element 20,000 times, and
    /// a transform through that takes half a minute to make.
    pub(super) fn many(&self, sig: &[u8; 4]) -> bool {
        let count = |mut c: Cur| c.take(4).and_then(|_| c.u32());
        self.open(sig).is_some_and(|(ty, c, _)| &ty == b"mpet" && count(c).is_some_and(|n| n > 50))
    }

    /// A D2Bx tag (`Type_MPE_Read`).
    pub(super) fn d2b(&self, sig: &[u8; 4]) -> Option<Vec<Stage>> {
        let (ty, mut c, base) = self.open(sig)?;
        if &ty != b"mpet" {
            return None;
        }
        let (inputs, outputs) = (c.u16()? as usize, c.u16()? as usize);
        if inputs == 0 || inputs >= MAX_CHANNELS || outputs == 0 || outputs >= MAX_CHANNELS {
            return None;
        }
        let count = c.u32()?;
        let mut stages = Vec::new();
        for at in positions(&mut c, count, base)? {
            c.seek(at)?;
            let element = c.sig()?;
            c.take(4)?;
            stages.push(match &element {
                // "Ignore those elements for now (that's what the spec says)".
                b"bACS" | b"eACS" => continue,
                b"cvst" => mpe_curves(&mut c)?,
                b"matf" => mpe_matrix(&mut c)?,
                b"clut" => mpe_clut(&mut c)?,
                _ => return None,
            });
            if !stages_fit(&stages) {
                return None;
            }
        }
        let fits = match (stages.first(), stages.last()) {
            (Some(a), Some(b)) => a.inputs() == inputs && b.outputs() == outputs,
            _ => true, // only elements it passes over
        };
        fits.then_some(stages)
    }
}

/// `ReadEmbeddedCurve`, after its type.
fn embedded_curve(ty: &[u8; 4], c: &mut Cur) -> Option<Curve> {
    match ty {
        b"curv" => read_curv(c),
        b"para" => {
            let ty = c.u16()?;
            c.take(2)?;
            let n = *[1usize, 3, 4, 5, 7].get(ty as usize)?;
            let mut p = [0f64; 7];
            for v in &mut p[..n] {
                *v = c.s15()?;
            }
            Some(Curve::Para(ty as i32 + 1, p))
        }
        _ => None,
    }
}

/// `Type_Curve_Read`.
fn read_curv(c: &mut Cur) -> Option<Curve> {
    let gamma = |g: f64| Curve::Para(1, [g, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
    match c.u32()? {
        0 => Some(gamma(1.0)),
        1 => Some(gamma(c.u16()? as f64 / 256.0)),
        n if n > 0x7FFF => None,
        n => Some(Curve::Table(c.u16s(n as usize)?)),
    }
}

/// `Type_LUT8_Read` and `Type_LUT16_Read`.
fn read_lut(c: &mut Cur, wide: bool) -> Option<Vec<Stage>> {
    let (inputs, outputs, points) = (c.u8()? as usize, c.u8()? as usize, c.u8()? as usize);
    c.take(1)?;
    if points == 1 || inputs == 0 || inputs > MAX_CHANNELS || outputs == 0 || outputs > MAX_CHANNELS {
        return None;
    }
    let mut stages = Vec::new();
    let mut m = vec![0f64; 9];
    for v in &mut m {
        *v = c.s15()?;
    }
    if inputs == 3 && !is_identity(&m, IDENTITY) {
        stages.push(Stage::Matrix(Matrix { inputs: 3, outputs: 3, m, off: None, kind: Kind::Plain }));
    }
    let (entries_in, entries_out) =
        if wide { (c.u16()? as usize, c.u16()? as usize) } else { (256, 256) };
    if entries_in > 0x7FFF || entries_out > 0x7FFF {
        return None;
    }
    let tables = |c: &mut Cur, channels: usize, entries: usize, stages: &mut Vec<Stage>| -> Option<()> {
        // "Maybe an empty table? (this is a lcms extension)"
        if entries == 0 {
            return Some(());
        }
        if entries < 2 {
            return None;
        }
        let curves = (0..channels)
            .map(|_| words(c, entries, wide).map(Curve::Table))
            .collect::<Option<Vec<_>>>()?;
        stages.push(Stage::Curves(curves));
        stages_fit(stages).then_some(())
    };
    tables(c, inputs, entries_in, &mut stages)?;
    if points > 0 {
        if inputs > MAX_INPUTS {
            return None;
        }
        let grid = vec![points; inputs];
        let t = words(c, cube(&grid)?.checked_mul(outputs)?, wide)?;
        stages.push(Stage::Clut16(Clut::new(grid, outputs, t)));
        if !stages_fit(&stages) {
            return None;
        }
    }
    tables(c, outputs, entries_out, &mut stages)?;
    Some(stages)
}

/// `n` table entries: 16-bit, or 8-bit widened (`FROM_8_TO_16`).
fn words(c: &mut Cur, n: usize, wide: bool) -> Option<Vec<u16>> {
    if wide {
        c.u16s(n)
    } else {
        room::or_left_out(room::collected(n, c.take(n)?.iter().map(|&b| super::lcms::to16(b))))
    }
}

/// `Type_LUTA2B_Read`: "A" curves, CLUT, "M" curves, matrix, "B" curves,
/// each where its offset says, or left out where the offset is 0.
fn read_mab(c: &mut Cur, base: u32) -> Option<Vec<Stage>> {
    let (inputs, outputs) = (c.u8()? as usize, c.u8()? as usize);
    c.take(2)?;
    let at_b = c.u32()?;
    let at_matrix = c.u32()?;
    let at_m = c.u32()?;
    let at_clut = c.u32()?;
    let at_a = c.u32()?;
    if inputs == 0 || inputs >= MAX_CHANNELS || outputs == 0 || outputs >= MAX_CHANNELS {
        return None;
    }
    let mut stages = Vec::new();
    if at_a != 0 {
        stages.push(curve_set(c, base.wrapping_add(at_a), inputs)?);
    }
    if at_clut != 0 {
        c.seek(base.wrapping_add(at_clut))?;
        let grid = c.take(16)?;
        if grid.contains(&1) {
            return None; // "Impossible value, 0 for no CLUT and then 2 at least"
        }
        let grid: Vec<usize> = grid[..inputs].iter().map(|&g| g as usize).collect();
        let precision = c.u8()?;
        c.take(3)?;
        let n = cube(&grid)?.checked_mul(outputs)?;
        let t = match precision {
            1 => words(c, n, false)?,
            2 => words(c, n, true)?,
            _ => return None,
        };
        stages.push(Stage::Clut16(Clut::new(grid, outputs, t)));
    }
    if at_m != 0 {
        stages.push(curve_set(c, base.wrapping_add(at_m), outputs)?);
    }
    if at_matrix != 0 {
        c.seek(base.wrapping_add(at_matrix))?;
        let mut v = [0f64; 12];
        for x in &mut v {
            *x = c.s15()?;
        }
        // The offsets are kept even when all are 0 (LittleCMS does not
        // merge such a matrix with its neighbour).
        stages.push(Stage::Matrix(Matrix {
            inputs: 3,
            outputs: 3,
            m: v[..9].to_vec(),
            off: Some(v[9..].to_vec()),
            kind: Kind::Plain,
        }));
    }
    if at_b != 0 {
        stages.push(curve_set(c, base.wrapping_add(at_b), outputs)?);
    }
    stages_fit(&stages).then_some(stages)
}

/// `ReadSetOfCurves`.
fn curve_set(c: &mut Cur, at: u32, n: usize) -> Option<Stage> {
    c.seek(at)?;
    let mut curves = Vec::with_capacity(n);
    for _ in 0..n {
        let ty = c.sig()?;
        c.take(4)?;
        curves.push(embedded_curve(&ty, c)?);
        c.align()?;
    }
    Some(Stage::Curves(curves))
}

/// `ReadPositionTable`: `count` offsets (and sizes, unused) from `base`. A
/// count of 0 fails (LittleCMS's allocation of no bytes does).
fn positions(c: &mut Cur, count: u32, base: u32) -> Option<Vec<u32>> {
    if count == 0 || ((c.d.len() - c.at) / 8) < count as usize {
        return None;
    }
    let mut at = room::or_left_out(room::collected(count as usize, std::iter::empty()))?;
    for _ in 0..count {
        at.push(c.u32()?.wrapping_add(base));
        c.take(4)?;
    }
    Some(at)
}

/// `Type_MPEcurve_Read`.
fn mpe_curves(c: &mut Cur) -> Option<Stage> {
    let base = c.at as u32 - 8;
    let (inputs, outputs) = (c.u16()?, c.u16()?);
    if inputs != outputs || inputs == 0 {
        return None;
    }
    let curves = positions(c, inputs as u32, base)?
        .into_iter()
        .map(|at| {
            c.seek(at)?;
            segmented_curve(c)
        })
        .collect::<Option<Vec<_>>>()?;
    Some(Stage::Curves(curves))
}

/// `ReadSegmentedCurve`.
fn segmented_curve(c: &mut Cur) -> Option<Curve> {
    if &c.sig()? != b"curf" {
        return None;
    }
    c.take(4)?;
    let n = c.u16()? as usize;
    c.take(2)?;
    if n < 1 {
        return None;
    }
    let mut segs = Vec::with_capacity(n);
    let mut from = MINUS_INF;
    for i in 0..n {
        let to = if i + 1 < n { c.f32()? } else { PLUS_INF };
        segs.push(Seg { x0: from, x1: to, ty: 0, params: [0.0; 7], points: Vec::new() });
        from = to;
    }
    for s in &mut segs {
        let ty = c.sig()?;
        c.take(4)?;
        match &ty {
            b"parf" => {
                let ty = c.u16()?;
                c.take(2)?;
                s.ty = ty as i32 + 6;
                let params = *[4usize, 5, 5].get(ty as usize)?;
                for p in &mut s.params[..params] {
                    *p = c.f32()? as f64;
                }
            }
            b"samf" => {
                let count = c.u32()? as usize;
                if (c.d.len() - c.at) / 4 < count {
                    return None;
                }
                // "The first point is implicit in the last stage."
                s.points.push(0.0);
                for _ in 0..count {
                    s.points.push(c.f32()?);
                }
            }
            _ => return None,
        }
    }
    let mut curve = Curve::Segs(segs);
    curve.fill_implicit_points();
    Some(curve)
}

/// `Type_MPEmatrix_Read`.
fn mpe_matrix(c: &mut Cur) -> Option<Stage> {
    let (inputs, outputs) = (c.u16()? as usize, c.u16()? as usize);
    if inputs == 0 || inputs >= MAX_CHANNELS || outputs == 0 || outputs >= MAX_CHANNELS {
        return None;
    }
    let mut numbers = |n: usize| (0..n).map(|_| c.f32().map(f64::from)).collect::<Option<Vec<f64>>>();
    let m = numbers(inputs * outputs)?;
    let off = numbers(outputs)?;
    Some(Stage::Matrix(Matrix { inputs, outputs, m, off: Some(off), kind: Kind::Plain }))
}

/// `Type_MPEclut_Read`.
fn mpe_clut(c: &mut Cur) -> Option<Stage> {
    let (inputs, outputs) = (c.u16()? as usize, c.u16()? as usize);
    if inputs == 0 || inputs >= MAX_CHANNELS || outputs == 0 || outputs >= MAX_CHANNELS {
        return None;
    }
    let grid: Vec<usize> = c.take(16)?[..inputs].iter().map(|&g| g as usize).collect();
    let n = cube(&grid)?.checked_mul(outputs)?;
    if (c.d.len() - c.at) / 4 < n {
        return None;
    }
    let mut t = Vec::new();
    room::or_left_out(room::more(&mut t, n))?;
    for _ in 0..n {
        t.push(c.f32()?);
    }
    Some(Stage::ClutF(Clut::new(grid, outputs, t)))
}
