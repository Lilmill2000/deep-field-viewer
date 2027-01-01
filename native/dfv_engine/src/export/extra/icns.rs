//! ICNS, Apple's icon: a PNG for each size that macOS asks for, 16 to 1,024
//! pixels, those for its fine screens ("retina") among them. A picture that
//! isn't square is centred on a see-through square, as `ico` does it.
//!
//! The format has these sizes only. A picture gets those that are not larger
//! than it is, and the next one above, enlarged, so that nothing of it is
//! lost; a larger one is brought down to 1,024.
//!
//! 16 and 32 points are never PNGs: macOS draws those (`icp4`, `icp5`) as noise
//! once the file is a program's icon. They are packed pixels, as Apple's
//! `iconutil` writes them: with their opacity ("ARGB", from macOS 11 on), and
//! once more in the old way, colours and opacity apart, for what is older and
//! for Pillow. Such an icon has no place for a profile: its colours are sRGB's.

use dfv_core::api::{self, PngPixels};

use super::ico::squares;
use super::quant::Image;
use super::runs::Runs;
use super::{io_refusal, Out, Page};
use crate::colour::plan_saving;
use crate::export::formats::PNG_EFFORT;
use crate::export::{png, Refusal};
use crate::room::more;

/// The names of the icons of each size, the largest first: 16 to 512 pixels,
/// and 16 to 512 points at twice as many. First the packed ones (all four
/// channels; the colours; their opacity), then the PNGs.
#[allow(clippy::type_complexity)]
const SIZES: [(usize, Option<[&[u8; 4]; 3]>, &[&[u8; 4]]); 7] = [
    (1024, None, &[b"ic10"]),
    (512, None, &[b"ic09", b"ic14"]),
    (256, None, &[b"ic08", b"ic13"]),
    (128, None, &[b"ic07"]),
    (64, None, &[b"ic12"]),
    (32, Some([b"ic05", b"il32", b"l8mk"]), &[b"ic11"]),
    (16, Some([b"ic04", b"is32", b"s8mk"]), &[]),
];

/// Up to 128 bytes as they are, or one 3 to 130 times.
const RUNS: Runs = Runs { least: 3, most: 130, most_other: 128, run: |n| (n + 125) as u8, other: |n| (n - 1) as u8 };

/// The place in `SIZES` of the largest icon of a picture whose longer side is
/// `long`. (One size smaller than the picture, or as large, is enough for the
/// next above it.)
fn first(long: usize) -> usize {
    SIZES.iter().rposition(|s| s.0 >= long).unwrap_or(0)
}

/// The side of that icon.
pub fn largest(long: u32) -> u32 {
    SIZES[first(long as usize)].0 as u32
}

/// Add an icon, or a part of one, to the file.
fn add(file: &mut Vec<u8>, name: &[u8; 4], parts: [&[u8]; 2]) -> Result<(), Refusal> {
    more(file, 8 + parts[0].len() + parts[1].len()).map_err(Refusal::Words)?;
    file.extend_from_slice(name);
    file.extend_from_slice(&((parts[0].len() + parts[1].len()) as u32 + 8).to_be_bytes());
    parts.iter().for_each(|p| file.extend_from_slice(p));
    Ok(())
}

/// `square`, 4 bytes a pixel, as the packed icons of these names.
fn packed(square: &[u8], [argb, rgb, mask]: [&[u8; 4]; 3], icc: Option<&[u8]>, file: &mut Vec<u8>) -> Result<(), Refusal> {
    let mut colours = Vec::from_iter(square.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]));
    // (A profile that nothing can be made of is as good as none: the pixels stay.)
    if let Some(to_srgb) = icc.and_then(|icc| plan_saving(Some(icc), false).ok().flatten()) {
        let mut made = colours.clone();
        if to_srgb.convert(&mut made).is_ok() {
            colours = made;
        }
    }
    let plane = |c: usize| Vec::from_iter(colours.iter().skip(c).step_by(3).copied());
    let opacity = Vec::from_iter(square.iter().skip(3).step_by(4).copied());
    let (mut first, mut rest) = (Vec::new(), Vec::new());
    RUNS.pack(&opacity, &mut first);
    // (Each channel by itself: Pillow doesn't take a run that goes on into the next.)
    (0..3).for_each(|c| RUNS.pack(&plane(c), &mut rest));
    add(file, argb, [b"ARGB", &[&first[..], &rest].concat()])?;
    // (As long as the pixels themselves, it would be taken for them.)
    let zero = &[0][..(rest.len() == colours.len()) as usize];
    add(file, rgb, [&rest, zero])?;
    add(file, mask, [&opacity, &[]])
}

pub fn write(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let Image { w, h, .. } = Image::of(page.pixels)?;
    let sizes = &SIZES[first(w.max(h))..];
    let mut file = b"icns\0\0\0\0".to_vec();
    squares(page, &Vec::from_iter(sizes.iter().map(|s| s.0)), &mut |i, side, square| {
        let (_, small, names) = sizes[i];
        if let Some(small) = small {
            packed(square, small, page.icc, &mut file)?;
        }
        if names.is_empty() {
            return Ok(());
        }
        // (Room for one that no packing makes smaller: a `Vec` that is written to can't ask.)
        let mut icon = Vec::new();
        more(&mut icon, side * side * 4 + side * side / 64 + (64 << 10) + page.icc.map_or(0, <[u8]>::len)).map_err(Refusal::Words)?;
        let n = side as u32;
        // (128 rows are a piece for one thread.)
        api::png_write_rich(
            &mut icon,
            PngPixels::Rgba8(square),
            side * 4,
            n,
            n,
            page.icc,
            0.0,
            png::FILTER,
            png::CODEC,
            PNG_EFFORT as i32,
            128,
            page.threads.clamp(1, 8) as i32,
            page.cancel,
        )
        .map_err(|e| png::refusal(e, page.cancel))?;
        for name in names {
            add(&mut file, name, [&icon, &[]])?;
        }
        Ok(())
    })?;
    let len = file.len() as u32;
    file[4..8].copy_from_slice(&len.to_be_bytes());
    out.write_all(&file).map_err(io_refusal)?;
    (page.rows_done)(h as u32);
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::sync::atomic::AtomicI32;

    use dfv_core::api::PngInto;

    use super::super::quant::tests::{photo, plain};
    use super::*;

    /// The parts of a file: the name and what is in it.
    fn parts(file: &[u8]) -> Vec<(&str, &[u8])> {
        let be = |at: usize| u32::from_be_bytes(file[at..at + 4].try_into().unwrap()) as usize;
        assert_eq!((&file[..4], be(4)), (&b"icns"[..], file.len()));
        let (mut at, mut out) = (8, vec![]);
        while at < file.len() {
            out.push((std::str::from_utf8(&file[at..at + 4]).unwrap(), &file[at + 8..at + be(at + 4)]));
            at += be(at + 4);
        }
        out
    }

    /// `n` planes of `count` bytes, each packed by itself, and what is behind them.
    fn unpacked(mut from: &[u8], n: usize, count: usize) -> (Vec<Vec<u8>>, &[u8]) {
        let planes = (0..n).map(|_| {
            let mut plane = vec![];
            while plane.len() < count {
                let many = from[0] as usize;
                let used = if many < 128 { many + 2 } else { 2 };
                match many {
                    ..128 => plane.extend(&from[1..used]),
                    _ => plane.extend(std::iter::repeat_n(from[1], many - 125)),
                }
                from = &from[used..];
            }
            assert_eq!(plane.len(), count);
            plane
        });
        (planes.collect(), from)
    }

    /// The icons in a file: the name, the side, and the pixels with their opacity.
    fn read(file: &[u8]) -> Vec<(String, usize, Vec<u8>)> {
        let (all, mut out) = (parts(file), vec![]);
        for (i, &(name, icon)) in all.iter().enumerate() {
            let side = match name {
                "ic05" | "il32" => 32,
                "ic04" | "is32" => 16,
                "l8mk" | "s8mk" => continue,
                _ => u32::from_be_bytes(icon[16..20].try_into().unwrap()) as usize,
            };
            let count = side * side;
            let mut pixels = vec![0; count * 4];
            if name.ends_with("32") {
                let (rgb, rest) = unpacked(icon, 3, count);
                let (mask, opacity) = all[i + 1];
                assert_eq!((mask, opacity.len()), (if side == 32 { "l8mk" } else { "s8mk" }, count));
                assert!(icon.len() != count * 3 && rest.len() <= 1);
                (0..count).for_each(|p| pixels[p * 4..][..4].copy_from_slice(&[rgb[0][p], rgb[1][p], rgb[2][p], opacity[p]]));
            } else if side <= 32 && icon.starts_with(b"ARGB") {
                let (argb, rest) = unpacked(&icon[4..], 4, count);
                assert!(rest.is_empty());
                (0..count).for_each(|p| pixels[p * 4..][..4].copy_from_slice(&[argb[1][p], argb[2][p], argb[3][p], argb[0][p]]));
            } else {
                assert_eq!(icon[20..24], icon[16..20]);
                let (n, more) = (side as u32, api::png_more(icon).unwrap().unwrap());
                let place = (0, 1, side as isize);
                assert!(api::png_decode_rich(None, icon, PngInto::U8(&mut pixels), place, n, n, more, 2, &AtomicI32::new(0)).unwrap());
            }
            out.push((name.to_string(), side, pixels));
        }
        out
    }

    fn made(page: &Page) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        write(page, &mut out).unwrap();
        out.into_inner()
    }

    #[test]
    fn the_sizes_a_picture_gets() {
        let all = ["ic10", "ic09", "ic14", "ic08", "ic13", "ic07", "ic12", "ic05", "il32", "ic11", "ic04", "is32"];
        for (w, h, first) in [(1, 1, 10), (16, 9, 10), (17, 3, 7), (32, 32, 7), (16, 16, 10), (64, 64, 6), (100, 40, 5), (513, 20, 0), (1024, 1024, 0), (3000, 20, 0)] {
            let data = photo(w, h);
            let file = made(&Page { threads: 3, ..Page::new(plain(&data, w)) });
            assert!(file == made(&Page::new(plain(&data, w))));
            let icons = read(&file);
            assert_eq!(largest(w.max(h) as u32) as usize, icons[0].1);
            assert_eq!(icons.iter().map(|i| i.0.as_str()).collect::<Vec<_>>(), all[first..], "{w} x {h}");
            for (name, side, pixels) in icons {
                let is = |n: &&[u8; 4]| n[..] == *name.as_bytes();
                assert_eq!(SIZES.iter().find(|s| s.2.iter().any(is) || s.1.iter().flatten().any(is)).unwrap().0, side);
                // The picture is in the middle, whole, and see-through beside it.
                let long = w.max(h);
                let part = |n: usize| ((n * side) as f64 / long as f64).round().max(1.0) as usize;
                let (pw, ph) = (part(w), part(h));
                let (x0, y0) = ((side - pw) / 2, (side - ph) / 2);
                for (i, p) in pixels.chunks_exact(4).enumerate() {
                    let inside = (x0..x0 + pw).contains(&(i % side)) && (y0..y0 + ph).contains(&(i / side));
                    assert_eq!(p[3], if inside { 255 } else { 0 }, "{w} x {h} at {side}, pixel {i}");
                }
                // One that has an icon's size is in it to the bit.
                if (w, h) == (side, side) {
                    assert!(pixels.chunks_exact(4).flat_map(|p| &p[..3]).eq(&data), "{side}");
                }
            }
        }
    }

    /// Each PNG has the profile, and the packed icons are in sRGB.
    #[test]
    fn a_profile_is_in_every_png() {
        let data = photo(40, 40);
        // (One that nothing can be made of: the pixels stay.)
        let file = made(&Page { icc: Some(&[7; 300]), ..Page::new(plain(&data, 40)) });
        let without = made(&Page::new(plain(&data, 40)));
        let count = |file: &[u8], what: &[u8]| file.windows(what.len()).filter(|b| *b == what).count();
        assert_eq!((count(&file, b"IHDR"), count(&file, b"iCCP"), count(&file, b"sRGB")), (2, 2, 0));
        assert_eq!(count(&without, b"sRGB"), 2);
        assert!(read(&file) == read(&without));

        // sRGB with its red and green changed over.
        let mut turned = crate::export::srgb_profile_bytes().to_vec();
        let place = |name: &[u8; 4]| turned.windows(4).position(|b| b == name).unwrap();
        let (red, green) = (place(b"rXYZ"), place(b"gXYZ"));
        (turned[red], turned[green]) = (b'g', b'r');
        let data = [60, 200, 60].repeat(32 * 32);
        let icons = read(&made(&Page { icc: Some(&turned), ..Page::new(plain(&data, 32)) }));
        for (name, side, pixels) in icons {
            let want = if name == "ic11" { [60, 200, 60] } else { [200, 60, 60] };
            assert!(pixels.chunks_exact(4).all(|p| p[..3] == want && p[3] == 255), "{name}, {side}: {:?}", &pixels[..4]);
        }
    }

    /// Packed bytes as long as the pixels would be read as pixels: one more follows.
    #[test]
    fn packed_colours_are_never_as_long_as_the_pixels() {
        // No three alike: 2 bytes more a channel at 16 pixels. A run of 3 takes one
        // away in each place, a run of 4 two.
        let mut lengths = vec![];
        for runs in 0..8 {
            let mut plane = Vec::from_iter((0..256).map(|i| i as u8));
            (0..runs).for_each(|k| plane[k * 30 + 1..][..4].fill(200));
            let square = Vec::from_iter(plane.iter().flat_map(|&v| [v, v, v, 255 - v]));
            let mut file = b"icns\0\0\0\0".to_vec();
            packed(&square, SIZES[6].1.unwrap(), None, &mut file).unwrap();
            let len = file.len() as u32;
            file[4..8].copy_from_slice(&len.to_be_bytes());
            assert!(read(&file).iter().all(|icon| icon.2 == square), "{runs}");
            lengths.push(parts(&file)[1].1.len());
        }
        assert!(lengths.contains(&769) && !lengths.contains(&768), "{lengths:?}");
    }
}
