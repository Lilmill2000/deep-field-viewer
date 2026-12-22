//! CMYK pictures brought to sRGB, as Python brings them (PHASE5_DESIGN 4.8).
//!
//! Python has a rule for each reader that gives it the inks:
//!
//! - **The plain rule**: `rgb = (255 - ink) * (255 - black) / 255`,
//!   the profile not looked at. For what is read whole: TIFFs by tifffile
//!   (`imaging._plan_whole_tiff`), Photoshop files and Windows' codecs
//!   (`formats._inks_to_rgb8`), each ported with its reader.
//! - **Pillow's** (`pillow`), nearly the same: arithmetic-coded JPEGs, and
//!   Photoshop files the viewer's own reader gives up on.
//! - **libvips' rule** (`Inks`): `colourspace("srgb")` on a CMYK picture,
//!   which is libvips' `CMYK2XYZ` (`icc_import` to XYZ through the picture's
//!   own profile, else through libvips' built-in one), then `XYZ2scRGB` and
//!   `scRGB2sRGB`. For the JPEGs and TIFFs libvips reads.
//!
//! `Inks` is a port of that road from libvips 8.18.8's source
//! (colour/icc_transform.c, CMYK2XYZ.c, XYZ2scRGB.c, scRGB2sRGB.c,
//! LabQ2sRGB.c), over the port of LittleCMS in `pipe.rs`: the profile to a
//! 17 x 17 x 17 x 17 table of XYZ as 16 bits, read by LittleCMS's
//! `Eval4Inputs`; D50 to D65; sRGB's matrix and curve, in single precision.
//!
//! `cmyk.icc` is libvips' built-in CMYK profile ("Chemical proof", by Graeme
//! W. Gill: "Released into the public domain. No Warranty, Use at your own
//! risk."), cut down to what a conversion reads: its header, its name and
//! copyright, and its A2B table (`tests/fixtures/make_cmyk_profile.py`).

use std::sync::atomic::{AtomicI32, Ordering};

use super::icc::{Icc, No};
use super::lcms::{blend, falling, linear_interp, to16, to_fixed_domain, ways};
use super::{be32, lcms_header, pipe, unsure, LCMS_2_20};
use crate::error::Error;

static CMYK_ICC: &[u8] = include_bytes!("cmyk.icc");

/// Pillow's `convert("RGB")` of a CMYK picture (`cmyk2rgb`, Convert.c): what
/// a CMYK JPEG or Photoshop file is shown as where Pillow is its reader.
pub fn pillow(inks: [u8; 4]) -> [u8; 3] {
    let paper = 255 - inks[3] as u32;
    [0, 1, 2].map(|c| {
        // MULDIV255
        let t = inks[c] as u32 * paper + 128;
        (paper - (((t >> 8) + t) >> 8)) as u8
    })
}

/// How libvips brings a CMYK picture to sRGB, made once a picture.
pub struct Inks {
    way: Way,
    /// The first line libvips logs of the picture's profile (without its
    /// "VIPS: "). Python takes any such line for a warning about the file.
    said: Option<String>,
}

impl std::fmt::Debug for Inks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let way = if matches!(self.way, Way::Table(_)) { "a table" } else { "as stored" };
        write!(f, "Inks ({way}, said {:?})", self.said)
    }
}

enum Way {
    Table(Box<Table>),
    /// `colourspace` fails (a profile LittleCMS builds no transform from, or
    /// of more than 4 inks), which `imaging._to_srgb8` passes over: the
    /// first three inks are shown as red, green and blue.
    AsStored,
}

/// The intents' names in libvips' words.
const INTENTS: [&str; 4] = ["perceptual", "relative", "saturation", "absolute"];

/// `vips_icc_load_profile_blob` for a CMYK picture's own profile, asked for
/// the relative intent: the intent it is used by, or None where it is not
/// used (the built-in one is, then), and the line libvips logs first.
fn load(icc: &[u8]) -> Result<(Option<usize>, Option<String>), Error> {
    let Some(head) = lcms_header(icc).filter(|h| h.version <= LCMS_2_20) else {
        return Ok((None, Some("corrupt profile".into())));
    };
    if [b"link", b"abst", b"nmcl"].iter().any(|c| &icc[12..16] == *c) {
        return Err(unsure("a device link, an abstract profile or named colours"));
    }
    // cmsIsIntentSupported: the intent's table, or a matrix-shaper.
    let supported =
        |intent: usize| head.has([b"A2B0", b"A2B1", b"A2B2", b"A2B1"][intent]) || super::matrix_shaper(icc, &head);
    let mut said = None;
    let mut intent = pipe::RELATIVE;
    if !supported(intent) {
        intent = be32(icc, 64).unwrap() as usize;
        if intent > 3 {
            return Ok((None, Some("corrupt profile".into())));
        }
        if intent != pipe::RELATIVE {
            let name = INTENTS[intent];
            said = Some(format!("fallback to suggested {name} intent, as profile does not support relative input intent"));
        }
    }
    // Its table of colour spaces, and vips_image_is_profile_compatible: 4
    // inks or more.
    let refused = match inks(&icc[16..20]) {
        None => Some("unsupported profile".into()),
        Some(0..=3) => Some("profile incompatible with image".into()),
        Some(_) if !supported(intent) => Some(format!("profile does not support {} input intent", INTENTS[intent])),
        Some(_) => return Ok((Some(intent), said)),
    };
    Ok((None, said.or(refused)))
}

/// The channels of a colour space libvips knows (`vips_icc_info_table`).
fn inks(space: &[u8]) -> Option<u8> {
    match space {
        b"GRAY" => Some(1),
        b"RGB " | b"Lab " | b"XYZ " => Some(3),
        b"CMYK" | b"4CLR" => Some(4),
        [n @ b'5'..=b'9', b'C', b'L', b'R'] => Some(n - b'0'),
        [n @ b'A'..=b'C', b'C', b'L', b'R'] => Some(n - b'A' + 10),
        _ => None,
    }
}

impl Inks {
    /// For a CMYK picture that carries `icc` (`icc_import`'s
    /// `vips_icc_set_import`).
    pub fn new(icc: Option<&[u8]>) -> Result<Inks, Error> {
        let (own, said) = match icc.filter(|i| !i.is_empty()) {
            Some(icc) => {
                let (intent, said) = load(icc)?;
                (intent.map(|i| (icc, i)), said)
            }
            None => (None, None),
        };
        let way = match own {
            Some((icc, intent)) if &icc[16..20] == b"CMYK" && matches!(&icc[20..24], b"XYZ " | b"Lab ") => {
                match table(icc, intent) {
                    Ok(t) => Way::Table(t),
                    Err(No::Refused(_)) => Way::AsStored,
                    Err(No::NotPorted(why)) => return Err(unsure(why)),
                }
            }
            Some(_) => Way::AsStored,
            None => Way::Table(table(CMYK_ICC, pipe::RELATIVE).expect("libvips' own profile")),
        };
        Ok(Inks { way, said })
    }

    /// The first line libvips logs of the picture's profile, if any.
    pub fn said(&self) -> Option<&str> {
        self.said.as_deref()
    }

    /// 8-bit samples, four a pixel, to 8-bit RGB. `paper`: the samples say
    /// how much paper shows, not how much ink there is (every CMYK JPEG:
    /// libvips turns those over).
    pub fn rgb8(&self, px: &[u8], paper: bool, rgb: &mut [u8]) {
        let turned = if paper { 0xFF } else { 0 };
        for (p, out) in px.chunks_exact(4).zip(rgb.chunks_exact_mut(3)) {
            let ink = [p[0] ^ turned, p[1] ^ turned, p[2] ^ turned, p[3] ^ turned];
            match &self.way {
                Way::Table(t) => out.copy_from_slice(&t.rgb([0, 1, 2, 3].map(|k| t.cells[k][ink[k] as usize]))),
                Way::AsStored => out.copy_from_slice(&ink[..3]),
            }
        }
    }

    /// 16-bit samples (two bytes each, machine order), four a pixel, to
    /// 8-bit RGB.
    pub fn rgb16(&self, px: &[u8], rgb: &mut [u8]) {
        for (p, out) in px.chunks_exact(8).zip(rgb.chunks_exact_mut(3)) {
            let p = [0, 1, 2, 3].map(|k| u16::from_ne_bytes([p[2 * k], p[2 * k + 1]]));
            match &self.way {
                Way::Table(t) => out.copy_from_slice(&t.rgb([0, 1, 2, 3].map(|k| Table::cell(k, p[k])))),
                // `cast("uchar")` stops at 255.
                Way::AsStored => out.copy_from_slice(&[0, 1, 2].map(|k| p[k].min(255) as u8)),
            }
        }
    }

    /// A whole picture of 8-bit samples (`rgb8`) on the engine's pool, on
    /// `cap` threads at most. `cancel` is looked at before every part (some
    /// 4 ms of one thread's work).
    pub fn frame8(&self, px: &[u8], paper: bool, rgb: &mut [u8], cap: usize, cancel: &AtomicI32) -> Result<(), Error> {
        const PART: usize = 1 << 16;
        let parts: Vec<std::sync::Mutex<&mut [u8]>> = rgb.chunks_mut(PART * 3).map(std::sync::Mutex::new).collect();
        let workers = crate::work::workers_for_in(parts.len(), PIXELS / PART, cap);
        let cancelled = || cancel.load(Ordering::Relaxed) != 0;
        crate::work::spread(parts.len(), workers, |i| {
            if cancelled() {
                return;
            }
            let mut out = parts[i].lock().unwrap_or_else(|p| p.into_inner());
            self.rgb8(&px[i * PART * 4..], paper, &mut out);
        });
        if cancelled() { Err(Error::cancelled()) } else { Ok(()) }
    }
}

/// Pixels a conversion worker gets at least: some 15 ms of work.
const PIXELS: usize = 1 << 18;

/// The table of a profile's own way to XYZ (`link_inks`).
fn table(icc: &[u8], intent: usize) -> Result<Box<Table>, No> {
    let head = lcms_header(icc).ok_or(No::Refused("not a profile"))?;
    let stages = pipe::link_inks(&Icc { data: icc, tags: &head.tags }, head.version, intent)?;
    Ok(Table::new(pipe::inks16(stages)))
}

const N: usize = pipe::GRID_CMYK;
/// Nodes to the next one along each ink.
const STEP: [usize; 4] = [N * N * N, N * N, N, 1];

/// Where an ink's value falls: the node before it, and the rest to the next.
#[derive(Clone, Copy, Default)]
struct Cell {
    node: u32,
    rest: u32,
}

struct Table {
    /// Every 8-bit value of each ink.
    cells: [[Cell; 256]; 4],
    /// `lcms::ways` for the last three inks.
    way: [[usize; 2]; 8],
    /// XYZ (D50) as 16 bits, and an unused 0; one more step past the end
    /// along each ink, which counts for nothing (a rest of 0 there).
    nodes: Vec<[u16; 4]>,
    /// scRGB2sRGB's curve at 256 points and one more (`vips_Y2v_8`).
    curve: [f32; 257],
}

impl Table {
    fn new(mut nodes: Vec<[u16; 4]>) -> Box<Table> {
        nodes.resize(nodes.len() + STEP.iter().sum::<usize>(), [0; 4]);
        let mut curve = [0f32; 257];
        for (i, v) in curve[..256].iter_mut().enumerate() {
            // calcul_tables
            let f = i as f32 / 255.0;
            let y = if f as f64 <= 0.0031308 { 12.92 * f } else { (1.0 + 0.055) * f.powf(1.0 / 2.4) - 0.055 };
            *v = (255.0 * y).round_ties_even();
        }
        curve[256] = curve[255];
        let cells = [0, 1, 2, 3].map(|k| std::array::from_fn(|v| Table::cell(k, to16(v as u8))));
        Box::new(Table { cells, way: ways([STEP[1], STEP[2], STEP[3]]), nodes, curve })
    }

    #[inline(always)]
    fn cell(k: usize, v: u16) -> Cell {
        let f = to_fixed_domain(v as i32 * (N as i32 - 1));
        Cell { node: (f >> 16) as u32 * STEP[k] as u32, rest: f as u32 & 0xFFFF }
    }

    /// `Eval4Inputs`: XYZ as 16 bits.
    #[inline(always)]
    fn xyz(&self, [c, m, y, k]: [Cell; 4]) -> [u16; 3] {
        let way = &self.way[(m.rest >= y.rest) as usize | (y.rest >= k.rest) as usize * 2 | (m.rest >= k.rest) as usize * 4];
        let w = falling(m.rest, y.rest, k.rest);
        let at = (c.node + m.node + y.node + k.node) as usize;
        let between = |at: usize| {
            let nodes = &self.nodes[at..at + STEP[1] + STEP[2] + STEP[3] + 1];
            blend([&nodes[0], &nodes[way[0]], &nodes[way[1]], &nodes[nodes.len() - 1]], w)
        };
        let (a, b) = (between(at), between(at + STEP[0]));
        [0, 1, 2].map(|i| linear_interp(c.rest as i32, a[i] as i32, b[i] as i32))
    }

    /// One colour, all the way: `decode_xyz`, `vips_col_XYZ2scRGB`,
    /// `vips_col_scRGB2sRGB_8`.
    #[inline(always)]
    fn rgb(&self, at: [Cell; 4]) -> [u8; 3] {
        let xyz = self.xyz(at).map(|v| v as f32 / 32768.0 * 100.0);
        // D50 to D65, by Bradford's transform.
        const D65: [[f32; 4]; 3] =
            [[0.955513, -0.028325, 0.012329, 0.0], [-0.023073, 1.009942, -0.020536, 0.0], [0.063309, 0.021055, 1.330714, 0.0]];
        const SRGB: [[f32; 4]; 3] =
            [[3.240625, -0.968931, 0.055710, 0.0], [-1.537208, 1.875756, -0.204021, 0.0], [-0.498629, 0.041518, 1.056996, 0.0]];
        let d65 = through(&D65, xyz);
        let light = through(&SRGB, [d65[0] / 100.0, d65[1] / 100.0, d65[2] / 100.0]);
        [0, 1, 2].map(|c| {
            let v = (light[c] * 255.0).clamp(0.0, 255.0);
            // SAFETY: from 0 to 255 (never not a number: 16-bit whole numbers
            // through two finite matrices).
            let i = unsafe { v.to_int_unchecked::<i32>() };
            let (low, high) = (self.curve[i as usize & 0xFF], self.curve[(i as usize & 0xFF) + 1]);
            let v = low + (high - low) * (v - i as f32);
            // rintf, half to even, for a number from 0 to 255: the whole
            // number is what is left in the lowest bits.
            const WHOLE: f32 = 8_388_608.0;
            (v + WHOLE).to_bits() as u8
        })
    }
}

/// A 3 x 3 matrix, by columns, times `v`: each sum from left to right in
/// single precision, as libvips' C adds it.
#[inline(always)]
fn through(m: &[[f32; 4]; 3], [x, y, z]: [f32; 3]) -> [f32; 4] {
    [0, 1, 2, 3].map(|i| m[0][i] * x + m[1][i] * y + m[2][i] * z)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pillows_rule() {
        // Pillow 13.0.0's own answers.
        assert_eq!(pillow([0; 4]), [255; 3]);
        assert_eq!(pillow([255, 0, 0, 0]), [0, 255, 255]);
        assert_eq!(pillow([10, 20, 30, 255]), [0; 3]);
        assert_eq!(pillow([100, 0, 255, 55]), [122, 200, 0]);
        assert_eq!(pillow([1, 127, 200, 128]), [127, 64, 27]);
    }

    /// Eval4Inputs as LittleCMS writes it (the table itself, 16-bit in and
    /// out) against the one that converts.
    #[test]
    fn four_inks_as_eval4inputs() {
        let mut seed = 3u32;
        let mut noise = move || {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (seed >> 16) as u16
        };
        let nodes: Vec<[u16; 4]> =
            (0..N * N * N * N).map(|_| [noise().wrapping_mul(2), noise(), noise().wrapping_mul(3), 0]).collect();
        let flat = nodes.iter().flat_map(|n| [n[0], n[1], n[2]]).collect();
        let clut = pipe::Clut::new(vec![N; 4], 3, flat);
        let t = Table::new(nodes);
        for i in 0..200_000 {
            let mut v = [noise().wrapping_mul(2), noise().wrapping_mul(2), noise().wrapping_mul(2), noise().wrapping_mul(2)];
            match i % 5 {
                0 => v = v.map(|v| to16(v as u8)),
                1 => v[i % 4] = 0xFFFF,
                2 => v[i % 4] = v[(i + 1) % 4],
                _ => {}
            }
            let mut want = [0u16; 3];
            clut.eval(&v, &mut want);
            assert_eq!(t.xyz([0, 1, 2, 3].map(|k| Table::cell(k, v[k]))), want, "{v:?}");
        }
    }

    #[test]
    fn libvips_picks_a_profile() {
        assert_eq!(load(b"junk").unwrap(), (None, Some("corrupt profile".into())));
        assert_eq!(load(CMYK_ICC).unwrap(), (Some(pipe::RELATIVE), None));
        let with = |at: usize, bytes: &[u8]| {
            let mut icc = CMYK_ICC.to_vec();
            icc[at..at + bytes.len()].copy_from_slice(bytes);
            load(&icc).unwrap()
        };
        assert_eq!(with(16, b"RGB "), (None, Some("profile incompatible with image".into())));
        assert_eq!(with(16, b"zzzz"), (None, Some("unsupported profile".into())));
        assert_eq!(with(16, b"6CLR"), (Some(pipe::RELATIVE), None));
        assert_eq!(with(8, &[4, 0x50]), (None, Some("corrupt profile".into())));
    }
}
