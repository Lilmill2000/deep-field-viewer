//! ICO: the picture as an icon, at every size Windows and browsers ask for
//! that is not larger than the picture itself, the largest first (some
//! readers take the first). A picture that isn't square is centred on a
//! see-through square.
//!
//! The 256 px icon is stored as a PNG and the others as 32-bit bitmaps with a
//! mask, as Windows' own icons are: a reader older than PNG icons still finds
//! one, and a reader older than opacity uses the mask. (1.1.0 put a smaller
//! picture in the middle of an empty 256 px icon, and shrank that.)

use std::io;
use std::path::Path;

use super::quant::Image;
use super::{io_refusal, Out, Page, Pixels};
use crate::error::Error;
use crate::export::geometry::{cos_sin, native_resized_told, CropBox, View};
use crate::export::progress::Told;
use crate::export::{cancelled, resample_refused, Refusal};
use crate::rich::{resize, Picture, Samples};
use crate::store::Header;

pub const READY: bool = true;

pub const SIZES: [usize; 7] = [256, 128, 64, 48, 32, 24, 16];
/// A larger picture is brought down to this once, and the icons made from that.
const ONCE: usize = 1024;

pub fn write(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    file(page, out, 1)
}

/// CUR: the same sizes with the hot spot in the top left corner (`point` moves
/// it), and all of them bitmaps: Pillow, and who else reads pointers in the old
/// way, know nothing of a PNG in one.
pub fn pointer(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    file(page, out, 2)
}

/// `kind`: 1 for an icon, 2 for a pointer.
fn file(page: &Page, out: &mut dyn Out, kind: u8) -> Result<(), Refusal> {
    let Image { w, h, .. } = Image::of(page.pixels)?;
    // (A picture smaller than the largest icon is kept at its own size too.)
    let mut sizes = vec![w.max(h).min(SIZES[0])];
    for side in SIZES {
        if side < sizes[0] {
            sizes.push(side);
        }
    }

    // The directory, then the icons.
    let mut file = vec![0u8; 6 + 16 * sizes.len()];
    file[2] = kind;
    file[4] = sizes.len() as u8;
    squares(page, &sizes, &mut |i, side, square| {
        let at = file.len();
        if side == 256 && kind == 1 { png(square, &mut file)? } else { bitmap(square, side, &mut file) };
        let len = (file.len() - at) as u32;
        let entry = &mut file[6 + 16 * i..][..16];
        // (256 is written as 0.) No palette; one plane and 32 bits a pixel, or
        // where the pointer points.
        entry[..2].fill(side as u8);
        if kind == 1 {
            (entry[4], entry[6]) = (1, 32);
        }
        entry[8..12].copy_from_slice(&len.to_le_bytes());
        entry[12..].copy_from_slice(&(at as u32).to_le_bytes());
        Ok(())
    })?;
    out.write_all(&file).map_err(io_refusal)?;
    (page.rows_done)(h as u32);
    Ok(())
}

/// `take` the picture in the middle of a see-through square, 4 bytes a pixel,
/// for each of the `sizes`: with the size's place in the list and its side.
pub(super) fn squares(
    page: &Page,
    sizes: &[usize],
    take: &mut dyn FnMut(usize, usize, &[u8]) -> Result<(), Refusal>,
) -> Result<(), Refusal> {
    let Image { w, h, .. } = Image::of(page.pixels)?;
    let long = w.max(h);
    // To bring a picture down to `ONCE` is most of the work of a large one.
    let first = if long > ONCE { 0.75 } else { 0.0 };
    let told = |share: f64| (page.rows_done)((h as f64 * share) as u32);
    // (Of the work, `before` is done, and this is up to `then` of it.)
    let fitted = |from: Pixels, side: usize, before: f64, then: f64| {
        let part = |n: usize| shrunk(n, side, long) as u32;
        resized(from, part(w), part(h), page, &|x| told(before + (then - before) * x))
    };
    let from = simplest(page.pixels);
    let once = if long > ONCE { fitted(from, ONCE, 0.0, first)? } else { None };
    let from = once.as_ref().map_or(from, |p| simplest(Pixels::Rich(p)));
    for (i, &side) in sizes.iter().enumerate() {
        if cancelled(page.cancel) {
            return Err(Refusal::Cancelled);
        }
        let done = |sizes_done: f64| first + (1.0 - first) * sizes_done / (sizes.len() + 1) as f64;
        let fitted = fitted(from, side, done(i as f64), done(i as f64 + 0.5))?;
        take(i, side, &squared(&Image::of(fitted.as_ref().map_or(from, Pixels::Rich))?, side)?)?;
        told(done(i as f64 + 1.0));
    }
    Ok(())
}

/// Where the pointer that `opened` was made from points, in the picture made of
/// the box `b` (its middle and its sides) turned by `angle`: as parts of that
/// picture's sides. None: it isn't a pointer.
pub(in crate::export) fn hot_spot(opened: &Header, b: CropBox, angle: f64) -> Option<[f64; 2]> {
    let [x, y] = opened.spot?.map(f64::from);
    // The middle of the pixel it points with, from the middle of the box, turned back.
    let (dx, dy, (c, s)) = (x + 0.5 - b[0], y + 0.5 - b[1], cos_sin(angle));
    Some([(c * dx + s * dy) / b[2] + 0.5, (c * dy - s * dx) / b[3] + 0.5])
}

/// Have the pointer in the file `part`, made of a picture of these sides, point
/// there (`hot_spot`); where that was cut away, to the edge it was behind.
pub(in crate::export) fn point(part: &Path, at: [f64; 2], sides: [u32; 2]) -> io::Result<()> {
    let mut file = std::fs::read(part)?;
    let long = sides[0].max(sides[1]) as usize;
    for i in 0..file[4] as usize {
        let entry = &mut file[6 + 16 * i..][..16];
        let side = if entry[0] == 0 { 256 } else { entry[0] as usize };
        for (k, (at, n)) in at.into_iter().zip(sides).enumerate() {
            // (As `squares` puts the picture on its square.)
            let part = shrunk(n as usize, side, long);
            let place = (side - part) / 2 + ((at * part as f64).max(0.0) as usize).min(part - 1);
            entry[4 + 2 * k..][..2].copy_from_slice(&(place as u16).to_le_bytes());
        }
    }
    std::fs::write(part, file)
}

/// `n` pixels of a picture whose longer side, `long`, is brought to `side`.
fn shrunk(n: usize, side: usize, long: usize) -> usize {
    ((n * side + long / 2) / long).max(1)
}

/// 8-bit RGB as the plain road's view, whichever way it is held.
fn simplest(pixels: Pixels) -> Pixels {
    match pixels {
        Pixels::Rich(Picture { width, height, alpha: false, samples: Samples::U8(data) }) => {
            Pixels::Plain(View { data, stride: *width as usize * 3, w: *width, h: *height })
        }
        other => other,
    }
}

/// `from` at `w` x `h` pixels, or None when it has that size.
fn resized(from: Pixels, w: u32, h: u32, page: &Page, told: Told) -> Result<Option<Picture>, Refusal> {
    match from {
        Pixels::Plain(v) if (v.w, v.h) != (w, h) => {
            let samples = native_resized_told(&v, (w, h), false, page.threads, page.cancel, told).map_err(|e| resample_refused(e, page.cancel))?;
            Ok(Some(Picture { width: w, height: h, alpha: false, samples: Samples::U8(samples) }))
        }
        Pixels::Rich(p) if (p.width, p.height) != (w, h) => {
            let all = [0.0, 0.0, p.width as f64, p.height as f64];
            resize::resize(p, p.whole(), all, w, h, false, page.threads, page.cancel)
                .map(Some)
                .map_err(|e| if cancelled(page.cancel) { Refusal::Cancelled } else { Refusal::Words(e) })
        }
        _ => Ok(None),
    }
}

/// The picture in the middle of a see-through square, 4 bytes a pixel.
fn squared(image: &Image, side: usize) -> Result<Vec<u8>, Refusal> {
    // (An ICNS' largest takes 4 MB.)
    let mut out = crate::room::filled(side * side * 4).map_err(Refusal::Words)?;
    let first = (side - image.h) / 2 * side + (side - image.w) / 2;
    for y in 0..image.h {
        let row = image.row(y);
        for x in 0..image.w {
            let p = &row[x * image.step..][..image.step];
            out[(first + y * side + x) * 4..][..4].copy_from_slice(&[p[0], p[1], p[2], image.opacity(p)]);
        }
    }
    Ok(out)
}

/// A bitmap as icons have it: no file header, the height doubled for the mask,
/// the bottom row first, blue first; then the mask, a bit a pixel, 1 where
/// nothing is drawn.
fn bitmap(rgba: &[u8], n: usize, out: &mut Vec<u8>) {
    let (row, mask) = (n * 4, n.div_ceil(32) * 4);
    let size = (row + mask) * n;
    let at = out.len();
    out.resize(at + 40 + size, 0);
    let (head, rest) = out[at..].split_at_mut(40);
    // The header's length, width, height, one plane of 32 bits, the bytes that follow.
    for (at, v) in [(0, 40), (4, n), (8, n * 2), (12, 1 | 32 << 16), (20, size)] {
        head[at..at + 4].copy_from_slice(&(v as u32).to_le_bytes());
    }
    let (pixels, masks) = rest.split_at_mut(row * n);
    for (i, p) in rgba.chunks_exact(4).enumerate() {
        let (x, y) = (i % n, n - 1 - i / n);
        pixels[y * row + x * 4..][..4].copy_from_slice(&[p[2], p[1], p[0], p[3]]);
        masks[y * mask + x / 8] |= ((p[3] < 128) as u8) << (7 - x % 8);
    }
}

/// The PNG of 256 x 256 pixels. (dfv_core's writer has no opacity until item E3.)
fn png(rgba: &[u8], out: &mut Vec<u8>) -> Result<(), Refusal> {
    // Up to the size of the packed pixels, and from their checksum on.
    const HEAD: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR\0\0\x01\0\0\0\x01\0\x08\x06\0\0\0\x5c\x72\xa8\x66";
    const TAIL: &[u8] = b"\0\0\0\0IEND\xae\x42\x60\x82";
    // Every row with the fourth filter: what differs from the best guess of
    // the pixels to the left, above and between.
    let row = 256 * 4;
    let mut lines = Vec::with_capacity(rgba.len() + 256);
    for (i, &v) in rgba.iter().enumerate() {
        let near = |inside: bool, back: usize| if inside { rgba[i - back] } else { 0 };
        let (left, above) = (i % row >= 4, i >= row);
        if i % row == 0 {
            lines.push(4);
        }
        lines.push(v.wrapping_sub(paeth(near(left, 4), near(above, row), near(left && above, row + 4))));
    }
    // (deflate never makes data longer than this: zlib's compressBound.)
    let mut packed = vec![0u8; lines.len() + (lines.len() >> 10) + 64];
    let mut len = packed.len() as _;
    // SAFETY: both buffers are live and as long as said.
    let code = unsafe { libz_rs_sys::compress2(packed.as_mut_ptr(), &mut len, lines.as_ptr(), lines.len() as _, 9) };
    if code != libz_rs_sys::Z_OK {
        return Err(Refusal::Words(Error::internal("the icon could not be packed")));
    }
    out.extend_from_slice(HEAD);
    out.extend_from_slice(&(len as u32).to_be_bytes());
    let from = out.len();
    out.extend_from_slice(b"IDAT");
    out.extend_from_slice(&packed[..len as usize]);
    // SAFETY: a live slice.
    let sum = unsafe { libz_rs_sys::crc32(0, out[from..].as_ptr(), (out.len() - from) as _) };
    out.extend_from_slice(&(sum as u32).to_be_bytes());
    out.extend_from_slice(TAIL);
    Ok(())
}

/// Of left, above and above left the one nearest to left + above - above left.
fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let p = a as i32 + b as i32 - c as i32;
    let far = |v: u8| (p - v as i32).abs();
    if far(a) <= far(b) && far(a) <= far(c) {
        a
    } else if far(b) <= far(c) {
        b
    } else {
        c
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::sync::atomic::AtomicI32;

    use super::super::quant::tests::{holes, photo, plain};
    use super::super::save;
    use super::*;
    use crate::budget::Budget;
    use crate::rare::{icon, Values};

    fn made(page: &Page) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        write(page, &mut out).unwrap();
        out.into_inner()
    }

    /// Each icon's size and its bytes.
    fn icons(file: &[u8]) -> Vec<(u32, &[u8])> {
        let le = |at: usize| u32::from_le_bytes(file[at..at + 4].try_into().unwrap()) as usize;
        assert_eq!(file[..4], [0, 0, 1, 0]);
        (0..file[4] as usize)
            .map(|i| {
                let e = 6 + 16 * i;
                assert_eq!(file[e], file[e + 1]);
                (if file[e] == 0 { 256 } else { file[e] as u32 }, &file[le(e + 12)..][..le(e + 8)])
            })
            .collect()
    }

    /// A file with one icon of it, as our reader and Windows' read it: RGBA, or
    /// RGB on white for a PNG in ours.
    fn read(size: u32, icon: &[u8]) -> Vec<(usize, Vec<u8>)> {
        let mut file = vec![0, 0, 1, 0, 1, 0, size as u8, size as u8, 0, 0, 1, 0, 32, 0];
        file.extend((icon.len() as u32).to_le_bytes());
        file.extend(22u32.to_le_bytes());
        file.extend(icon);
        let got = [
            icon::read(&file, Budget::now()),
            #[cfg(windows)]
            icon::read_wic(&file, Budget::now()),
        ];
        got.into_iter()
            .map(|got| {
                let got = got.ok().unwrap();
                assert_eq!((got.array.width, got.array.height), (size as usize, size as usize));
                let Values::U8(v) = got.array.values else { panic!("8 bits") };
                (got.array.channels, v)
            })
            .collect()
    }

    #[test]
    fn the_sizes_a_picture_gets() {
        for (w, h, want) in [
            (1, 1, &[1][..]),
            (9, 15, &[15]),
            (16, 3, &[16]),
            (100, 40, &[100, 64, 48, 32, 24, 16]),
            (255, 255, &[255, 128, 64, 48, 32, 24, 16]),
            (30, 256, &[256, 128, 64, 48, 32, 24, 16]),
            (1500, 2, &[256, 128, 64, 48, 32, 24, 16]),
        ] {
            let data = photo(w, h);
            let file = made(&Page { threads: 3, ..Page::new(plain(&data, w)) });
            assert!(file == made(&Page::new(plain(&data, w))));
            let icons = icons(&file);
            assert_eq!(icons.iter().map(|i| i.0).collect::<Vec<_>>(), want, "{w} x {h}");
            for (size, icon) in icons {
                assert_eq!(icon.starts_with(b"\x89PNG"), size == 256);
                // The picture is in the middle, whole, and see-through beside it.
                let long = w.max(h);
                let part = |n: usize| ((n * size as usize) as f64 / long as f64).round().max(1.0) as usize;
                let (pw, ph, side) = (part(w), part(h), size as usize);
                let (x0, y0) = ((side - pw) / 2, (side - ph) / 2);
                for (channels, v) in read(size, icon) {
                    for (i, p) in v.chunks_exact(channels).enumerate() {
                        let inside = (x0..x0 + pw).contains(&(i % side)) && (y0..y0 + ph).contains(&(i / side));
                        if channels == 4 {
                            assert_eq!(p[3], if inside { 255 } else { 0 }, "{w} x {h} at {size}, pixel {i}");
                        }
                    }
                }
            }
        }
    }

    /// A picture of an icon's size is in it to the bit, with all its opacity.
    #[test]
    fn its_own_size_is_exact() {
        for side in [13u32, 256] {
            let mut p = holes(side as usize, side as usize, false);
            let Samples::U8(samples) = &mut p.samples else { unreachable!() };
            for (i, p) in samples.chunks_exact_mut(4).enumerate() {
                p[3] = (i * 7) as u8 | 1;
            }
            let square = squared(&Image::of(Pixels::Rich(&p)).unwrap(), side as usize).unwrap();
            let Samples::U8(samples) = &p.samples else { unreachable!() };
            assert!(square == *samples);
            let mut icon = Vec::new();
            if side == 256 { png(&square, &mut icon).unwrap() } else { bitmap(&square, side as usize, &mut icon) };
            for (channels, v) in read(side, &icon) {
                if channels == 4 {
                    assert!(v == *samples, "{side}");
                }
            }
        }
        // Whole files: RGB at both sizes, and RGBA at the smaller (one size, nothing resized).
        let data = photo(256, 256);
        let file = made(&Page::new(plain(&data, 256)));
        for (channels, v) in read(256, icons(&file)[0].1) {
            assert!(v.chunks_exact(channels).flat_map(|p| &p[..3]).eq(&data));
        }
        let p = holes(13, 13, false);
        let Samples::U8(samples) = &p.samples else { unreachable!() };
        let file = made(&Page::new(Pixels::Rich(&p)));
        assert!(read(13, icons(&file)[0].1).iter().all(|(_, v)| v == samples));
    }

    /// With opacity the sizes come from the rich road's resizer: the white of
    /// the empty pixels around an orange disc is in none of them.
    #[test]
    fn opacity_is_in_every_size() {
        let (w, h) = (300u32, 200u32);
        let pixel = |i: u32| match ((i % w) as f64 - 150.0).hypot((i / w) as f64 - 100.0) < 80.0 {
            true => [255, 128, 0, 255],
            false => [255, 255, 255, 0],
        };
        let p = Picture { width: w, height: h, alpha: true, samples: Samples::U8((0..w * h).flat_map(pixel).collect()) };
        let file = made(&Page::new(Pixels::Rich(&p)));
        let icons = icons(&file);
        assert_eq!(icons.len(), 7);
        for (size, icon) in icons {
            for (_, v) in read(size, icon).into_iter().filter(|(channels, _)| *channels == 4) {
                let count = |some: fn(u8) -> bool| v.chunks_exact(4).filter(|p| some(p[3])).count();
                let (whole, edge, empty) = (count(|a| a == 255), count(|a| a > 0 && a < 255), count(|a| a == 0));
                assert!(whole > 10 && edge > 10 && empty > whole, "{size}: {whole}, {edge}, {empty}");
                for p in v.chunks_exact(4).filter(|p| p[3] > 0) {
                    assert!(p[0] >= 254 && p[1].abs_diff(128) <= 1 && p[2] <= 1, "{size}: {p:?}");
                }
            }
        }
    }

    /// A pointer has the same sizes, all bitmaps, and its hot spot in the corner.
    #[test]
    fn a_pointer() {
        for (w, h, count) in [(1, 1, 1), (48, 48, 4), (300, 200, 7)] {
            let data = photo(w, h);
            let mut out = Cursor::new(Vec::new());
            pointer(&Page { threads: 2, ..Page::new(plain(&data, w)) }, &mut out).unwrap();
            let mut file = out.into_inner();
            assert_eq!(file[..6], [0, 0, 2, 0, count, 0]);
            for i in 0..count as usize {
                assert_eq!(file[6 + 16 * i + 2..][..6], [0; 6]);
            }
            let got = icon::read(&file, Budget::now()).ok().unwrap();
            assert_eq!((got.array.width, got.kind.as_deref()), (w.max(h).min(256), Some("CUR")));
            // As an icon it is the same picture.
            file[2] = 1;
            let icons = icons(&file);
            assert!(icons.iter().all(|i| i.1.starts_with(&[40, 0, 0, 0])));
            for (_, v) in read(icons[0].0, icons[0].1) {
                assert!(w != h || v.chunks_exact(4).flat_map(|p| &p[..3]).eq(&data));
            }
        }
    }

    /// It points where the pointer did that it was made from.
    #[test]
    fn a_pointer_keeps_its_hot_spot() {
        let place = std::env::temp_dir().join(format!("dfv-f16-{}-spot.cur", std::process::id()));
        let made = |w: usize, h: usize| {
            let data = photo(w, h);
            save(&place, "cur", &Page::new(plain(&data, w))).unwrap();
        };
        let spots = || {
            let file = std::fs::read(&place).unwrap();
            Vec::from_iter((0..file[4] as usize).map(|i| [file[10 + 16 * i], file[12 + 16 * i]]))
        };
        made(64, 64);
        point(&place, [5.5 / 64.0, 33.5 / 64.0], [64, 64]).unwrap();
        assert_eq!(spots(), [[5, 33], [4, 25], [2, 16], [2, 12], [1, 8]]);
        let store = crate::store::Store::open(&place, Budget::now()).unwrap();
        let opened = store.header();
        assert_eq!((opened.width, opened.height), (64, 64));
        let near = |got: Option<[f64; 2]>, want: [f64; 2]| {
            let got = got.unwrap();
            assert!((got[0] - want[0]).abs() < 1e-9 && (got[1] - want[1]).abs() < 1e-9, "{got:?}, not {want:?}");
        };
        // All of it, a part of it, and turned: by a quarter what was to the left is at the bottom.
        near(hot_spot(opened, [32.0, 32.0, 64.0, 64.0], 0.0), [5.5 / 64.0, 33.5 / 64.0]);
        near(hot_spot(opened, [8.0, 32.0, 16.0, 32.0], 0.0), [5.5 / 16.0, 17.5 / 32.0]);
        near(hot_spot(opened, [32.0, 32.0, 64.0, 64.0], 90.0), [33.5 / 64.0, 58.5 / 64.0]);
        let icon = Header::new(&place, crate::sniff::Kind::Ico);
        assert_eq!(hot_spot(&icon, [32.0, 32.0, 64.0, 64.0], 0.0), None);
        // On the square of a picture that isn't one; and cut away.
        made(64, 32);
        point(&place, [0.5, 0.5], [64, 32]).unwrap();
        assert_eq!(spots()[0], [32, 32]);
        point(&place, [-0.5, 1.5], [64, 32]).unwrap();
        assert_eq!(spots()[0], [0, 47]);
        std::fs::remove_file(&place).unwrap();
    }

    /// Also where its file is gone, or can't be read, by the time of the save (P6-L10).
    #[test]
    fn a_pointer_keeps_its_hot_spot_without_its_file() {
        let place = |name: &str| std::env::temp_dir().join(format!("dfv-l10-{}-{name}.cur", std::process::id()));
        let (from, to) = (place("from"), place("to"));
        save(&from, "cur", &Page::new(plain(&photo(48, 48), 48))).unwrap();
        point(&from, [40.5 / 48.0, 7.5 / 48.0], [48, 48]).unwrap();
        let store = std::sync::Arc::new(crate::store::Store::open(&from, Budget::now()).unwrap());
        std::fs::remove_file(&from).unwrap();
        let req = crate::export::Request::new(crate::export::formats::save("cur").unwrap());
        crate::export::save(&store, &req, &to, &AtomicI32::new(0)).unwrap();
        let file = std::fs::read(&to).unwrap();
        std::fs::remove_file(&to).unwrap();
        assert_eq!((file[6], file[10], file[12]), (48, 40, 7));
    }

    #[test]
    fn cancel_leaves_no_file() {
        let data = photo(1200, 900);
        let part = std::env::temp_dir().join(format!("dfv-w2-{}-cancel-ico.part", std::process::id()));
        let page = Page { cancel: &AtomicI32::new(1), ..Page::new(plain(&data, 1200)) };
        assert!(matches!(save(&part, "ico", &page), Err(Refusal::Cancelled)));
        assert!(!part.exists());
    }
}
