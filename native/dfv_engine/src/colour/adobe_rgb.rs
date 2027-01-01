//! Adobe RGB that only EXIF tells of (PHASE6_DESIGN 6.4, item C1).
//!
//! A camera set to Adobe RGB puts no profile into its files. DCF 2.0 has it
//! say so in EXIF: ColorSpace 65535 ("uncalibrated"), and the index `R03` in
//! the interoperability directory. Some old cameras write ColorSpace 2 instead.
//! A reader that finds this, and no profile, puts [`PROFILE`] into
//! `Header::icc`: from there on the picture is one that has a profile.

use std::path::Path;

use crate::budget::ram_for_an_open;
use crate::jpeg::segments::read_header;
use crate::mapped::{is_lost, Mapped, Reading};
use crate::sniff::{identify, Kind};
use crate::store::Header;
use crate::tiff::ifd::{first_ifd, Ifd, Layout, Numbers, Source, Value};

/// EXIF's directory, in IFD0; and in that, ColorSpace and the pointer to the
/// interoperability directory, whose tag 1 is the index.
const EXIF: u16 = 0x8769;
const COLOR_SPACE: u16 = 0xA001;
const INTEROP: u16 = 0xA005;
const INDEX: u16 = 1;

/// Whether the EXIF directory at `exif.first` says that the picture is in Adobe
/// RGB. None: it doesn't say what the colours are.
///
/// ColorSpace goes first, as in darktable and in what is advised to programmers
/// (docs, C1's note): with 1, sRGB, an `R03` counts for nothing; 65535 without
/// `R03` is some other space, and no one knows which.
fn said_at(src: &dyn Source, exif: Layout) -> Option<bool> {
    let dir = first_ifd(src, exif).ok()?;
    let one = |tag| match dir.numbers(src, tag) {
        Ok(Numbers::Whole(v)) if v.len() == 1 => Some(v[0]),
        _ => None,
    };
    Some(match one(COLOR_SPACE)? {
        2 => true,
        0xFFFF => {
            let index = one(INTEROP).and_then(|at| first_ifd(src, Layout { first: at, ..exif }).ok()?.value(src, INDEX).ok());
            matches!(index, Some(Value::Bytes(b)) if b.starts_with(b"R03"))
        }
        _ => false,
    })
}

/// The same of an EXIF block whose directory is at `exif`.
pub(crate) fn said(block: &[u8], exif: u32) -> Option<bool> {
    said_at(&block, Layout { little: block.starts_with(b"I"), big: false, first: exif.into() })
}

/// The same of a TIFF, or a camera RAW built like one, by its first directory.
pub(crate) fn said_in(src: &dyn Source, main: &Ifd) -> Option<bool> {
    match main.numbers(src, EXIF) {
        Ok(Numbers::Whole(at)) => said_at(src, Layout { first: *at.first()?, ..main.layout }),
        _ => None,
    }
}

/// The same of an EXIF block by itself.
pub(crate) fn said_by(block: Option<&[u8]>) -> Option<bool> {
    let block = block?;
    let main = first_ifd(&block, Layout { little: block.starts_with(b"I"), big: false, first: be_or_le(block)? }).ok()?;
    said_in(&block, &main)
}

/// Where a block's first directory is.
fn be_or_le(block: &[u8]) -> Option<u64> {
    let at: [u8; 4] = block.get(4..8)?.try_into().ok()?;
    Some(if block.starts_with(b"I") { u32::from_le_bytes(at) } else { u32::from_be_bytes(at) }.into())
}

/// Whether the picture's profile is [`PROFILE`].
pub fn is_of(h: &Header) -> bool {
    h.icc.as_deref() == Some(&PROFILE)
}

/// `is_of` the picture in `path`, from its header alone: nothing is planned, so no
/// want of memory changes the answer. Only the kinds whose readers ask EXIF. True, too,
/// where the drive goes away as it is asked: whoever asks shows an old preview if not.
pub fn is_of_file(path: &Path) -> bool {
    let file = crate::paths::long_path(path);
    // (A `Reading` of its own: what is lost of a mapped file is known only in one, P6-L10.)
    let icc = Reading::default().run(|| {
        Ok(match identify(&file)? {
            Some(Kind::Jpeg) => read_header(&Mapped::open(&file, ram_for_an_open(), "JPEG")?).ok().and_then(|h| h.facts.icc),
            Some(Kind::Heif) => crate::small::heif::profile_of(&Mapped::open(&file, ram_for_an_open(), "HEIC")?),
            Some(Kind::Tiff) => crate::tiff::profile_of(&file),
            _ => None,
        })
    });
    match icc {
        Ok(icc) => icc.as_deref() == Some(&PROFILE),
        Err(e) => is_lost(&e),
    }
}

/// A profile for these pictures, made here from the numbers that Adobe
/// published ("Adobe RGB (1998) Color Image Encoding", 2005): the primaries and
/// D65 adapted to D50 by Bradford's matrix, gamma 563/256. Not Adobe's file, and
/// its name says so in the words that others use for theirs. Version 2, where the
/// white point of a screen's profile is that of the space itself.
pub static PROFILE: [u8; LEN] = profile();

const LEN: usize = 496;
/// The name has "Adobe RGB" in it, so what is saved keeps these colours
/// (`export::colour_plan::profile_is_print_ready`).
const NAME: &[u8] = b"Compatible with Adobe RGB (1998)\0";
const TERMS: &[u8] = b"text\0\0\0\0No copyright, use freely\0";
const WHITE: [f64; 3] = [0.95045, 1.0, 1.08905];
const RED: [f64; 3] = [0.60974, 0.31111, 0.01947];
const GREEN: [f64; 3] = [0.20528, 0.62567, 0.06087];
const BLUE: [f64; 3] = [0.14919, 0.06322, 0.74457];
const GAMMA: u8 = 0x33; // 2 + 51/256

const fn put(p: &mut [u8; LEN], at: usize, bytes: &[u8]) {
    let mut i = 0;
    while i < bytes.len() {
        p[at + i] = bytes[i];
        i += 1;
    }
}

const fn number(p: &mut [u8; LEN], at: usize, v: usize) {
    put(p, at, &(v as u32).to_be_bytes());
}

const fn xyz(p: &mut [u8; LEN], at: usize, v: [f64; 3]) {
    let mut i = 0;
    while i < 3 {
        number(p, at + 4 * i, (v[i] * 65536.0 + 0.5) as usize);
        i += 1;
    }
}

const fn profile() -> [u8; LEN] {
    let mut p = [0; LEN];
    number(&mut p, 0, LEN);
    put(&mut p, 8, &[2, 0x10]);
    put(&mut p, 12, b"mntrRGB XYZ ");
    put(&mut p, 24, &[7, 0xEA, 0, 12, 0, 22]);
    put(&mut p, 36, b"acsp");
    xyz(&mut p, 68, [0.9642, 1.0, 0.8249]);
    // What each tag is of, where it lies and how long it is.
    let (desc, terms, white, curve) = (240, 364, 400, 480);
    let tags: [(&[u8; 4], usize, usize); 9] = [
        (b"desc", desc, 12 + NAME.len() + 78),
        (b"cprt", terms, TERMS.len()),
        (b"wtpt", white, 20),
        (b"rXYZ", 420, 20),
        (b"gXYZ", 440, 20),
        (b"bXYZ", 460, 20),
        (b"rTRC", curve, 14),
        (b"gTRC", curve, 14),
        (b"bTRC", curve, 14),
    ];
    number(&mut p, 128, tags.len());
    let mut i = 0;
    while i < tags.len() {
        put(&mut p, 132 + 12 * i, tags[i].0);
        number(&mut p, 136 + 12 * i, tags[i].1);
        number(&mut p, 140 + 12 * i, tags[i].2);
        i += 1;
    }
    put(&mut p, desc, b"desc");
    number(&mut p, desc + 8, NAME.len());
    put(&mut p, desc + 12, NAME);
    put(&mut p, terms, TERMS);
    let colours = [WHITE, RED, GREEN, BLUE];
    i = 0;
    while i < 4 {
        put(&mut p, white + 20 * i, b"XYZ ");
        xyz(&mut p, white + 20 * i + 8, colours[i]);
        i += 1;
    }
    put(&mut p, curve, b"curv\0\0\0\0\0\0\0\x01\x02");
    p[curve + 13] = GAMMA;
    p
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::colour::{plan, profile_name};
    use crate::export::colour_plan::profile_is_print_ready;

    type M = [[f64; 3]; 3];

    fn times(m: &M, v: [f64; 3]) -> [f64; 3] {
        m.map(|r| r[0] * v[0] + r[1] * v[1] + r[2] * v[2])
    }

    fn inverse(m: &M) -> M {
        let minor = |r: usize, c: usize| {
            let at = |i: usize, j: usize| m[(r + i) % 3][(c + j) % 3];
            at(1, 1) * at(2, 2) - at(1, 2) * at(2, 1)
        };
        let det: f64 = (0..3).map(|c| m[0][c] * minor(0, c)).sum();
        std::array::from_fn(|r| std::array::from_fn(|c| minor(c, r) / det))
    }

    /// The colorants, worked out from Adobe's chromaticities, are those of the
    /// profile; and what the profile holds, taken back to D65, is Adobe's.
    #[test]
    fn the_published_numbers() {
        let of = |x: f64, y: f64| [x / y, 1.0, (1.0 - x - y) / y];
        let xy = [(0.64, 0.33), (0.21, 0.71), (0.15, 0.06)];
        let (d65, d50) = (of(0.3127, 0.3290), [0.9642, 1.0, 0.8249]);
        let bradford: M = [[0.8951, 0.2664, -0.1614], [-0.7502, 1.7135, 0.0367], [0.0389, -0.0685, 1.0296]];
        let (from, to) = (times(&bradford, d65), times(&bradford, d50));
        let adapt = |v: [f64; 3]| {
            let cone = times(&bradford, v);
            times(&inverse(&bradford), std::array::from_fn(|i| cone[i] * to[i] / from[i]))
        };
        let back = |v: [f64; 3]| {
            let cone = times(&bradford, v);
            times(&inverse(&bradford), std::array::from_fn(|i| cone[i] * from[i] / to[i]))
        };
        let held = |tag: &[u8; 4]| -> [f64; 3] {
            let at = PROFILE[132..240].chunks(12).find(|t| t[..4] == *tag).map(|t| u32::from_be_bytes(t[4..8].try_into().unwrap()) as usize).unwrap();
            std::array::from_fn(|i| i32::from_be_bytes(PROFILE[at + 8 + 4 * i..][..4].try_into().unwrap()) as f64 / 65536.0)
        };
        let columns: [[f64; 3]; 3] = xy.map(|(x, y)| of(x, y));
        let rows: M = std::array::from_fn(|r| columns.map(|c| c[r]));
        let light = times(&inverse(&rows), d65);
        let near = |a: [f64; 3], b: [f64; 3], by: f64| assert!(a.iter().zip(b).all(|(a, b)| (a - b).abs() <= by), "{a:?} {b:?}");
        for (i, tag) in [b"rXYZ", b"gXYZ", b"bXYZ"].into_iter().enumerate() {
            near(held(tag), adapt(columns[i].map(|v| v * light[i])), 2e-5);
            let [x, y, z] = back(held(tag));
            near([x / (x + y + z), y / (x + y + z), 0.0], [xy[i].0, xy[i].1, 0.0], 1e-4);
        }
        near(held(b"wtpt"), d65, 2e-5);
        // Grey is grey: the three add up to D50 to the last bit.
        let sum = |i: usize| [b"rXYZ", b"gXYZ", b"bXYZ"].map(|t| held(t)[i]).iter().sum::<f64>();
        assert_eq!([sum(0), sum(1), sum(2)], [0xF6D6 as f64 / 65536.0, 1.0, 0xD32D as f64 / 65536.0]);
        assert_eq!(PROFILE[492..], [2, 0x33, 0, 0], "gamma 563/256");
    }

    #[test]
    fn what_the_program_makes_of_it() {
        let name = profile_name(Some(&PROFILE)).unwrap();
        assert_eq!(name.as_deref(), Some("Compatible with Adobe RGB (1998)"));
        assert!(profile_is_print_ready(name.as_deref()));
        let to = plan(Some(&PROFILE), false).unwrap().expect("not sRGB");
        let mut px = [0, 0, 0, 128, 128, 128, 255, 255, 255, 0, 255, 0, 200, 100, 50];
        to.convert(&mut px).unwrap();
        assert_eq!(px[..3], [0; 3]);
        assert_eq!(px[6..12], [255, 255, 255, 0, 255, 0]);
        // (Its grey is a little lighter than sRGB's of that number, its colours stronger.)
        assert_eq!((&px[3..6], &px[12..]), (&[129; 3][..], &[227, 100, 42][..]));
    }

    /// An EXIF directory at byte 8, and the interoperability directory it leads to.
    fn block(little: bool, space: Option<(u16, u32)>, index: Option<&[u8; 4]>) -> Vec<u8> {
        let n16 = |v: u16| if little { v.to_le_bytes() } else { v.to_be_bytes() };
        let n32 = |v: u32| if little { v.to_le_bytes() } else { v.to_be_bytes() };
        let entry = |tag, typ, count, value: [u8; 4]| [&n16(tag)[..], &n16(typ), &n32(count), &value].concat();
        let entries = space.is_some() as u16 + index.is_some() as u16;
        let mut b = [if little { &b"II*\0"[..] } else { b"MM\0*" }, &n32(8), &n16(entries)].concat();
        if let Some((typ, v)) = space {
            let value = if typ == 3 { [n16(v as u16), [0; 2]].concat().try_into().unwrap() } else { n32(v) };
            b.extend(entry(COLOR_SPACE, typ, 1, value));
        }
        let at = b.len() as u32 + 16;
        b.extend(index.iter().flat_map(|_| entry(INTEROP, 4, 1, n32(at))));
        b.extend(n32(0));
        b.extend(index.iter().flat_map(|index| [&n16(1)[..], &entry(INDEX, 2, 4, **index), &n32(0)].concat()));
        b
    }

    #[test]
    fn colour_space_goes_before_the_index() {
        const R03: &[u8; 4] = b"R03\0";
        for little in [true, false] {
            let said = |space, index| said(&block(little, space, index), 8);
            for typ in [3, 4] {
                assert_eq!(said(Some((typ, 0xFFFF)), Some(R03)), Some(true));
                assert_eq!(said(Some((typ, 0xFFFF)), Some(b"R98\0")), Some(false));
                assert_eq!(said(Some((typ, 0xFFFF)), Some(b"THM\0")), Some(false));
                assert_eq!(said(Some((typ, 0xFFFF)), None), Some(false));
                for index in [None, Some(R03), Some(b"R98\0")] {
                    assert_eq!(said(Some((typ, 1)), index), Some(false));
                    assert_eq!(said(Some((typ, 2)), index), Some(true));
                    assert_eq!(said(Some((typ, 0xFFFD)), index), Some(false), "Sony's wide gamut");
                }
            }
            assert_eq!(said(None, Some(R03)), None);
            assert_eq!(said(None, None), None);
        }
        let whole = block(true, Some((3, 0xFFFF)), Some(R03));
        assert!((0..whole.len()).all(|n| super::said(&whole[..n], 8) != Some(true) || n >= whole.len() - 4), "cut short");
        assert_eq!(super::said(&whole, 0), None);
        assert_eq!(super::said(&whole, u32::MAX), None);
    }
}
