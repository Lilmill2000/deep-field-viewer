//! XPM 3 (Arnaud Le Hors' "XPM Manual"): C source with a list of colours, each
//! with one or two letters, and the letters of every pixel. The colours are
//! chosen as GIF's are; "None" is what can be seen through.

use dfv_core::api::CoreError;

use super::pnm::{in_order, start, Cut};
use super::quant::{Counted, Image};
use super::{Out, Page};
use crate::export::jpeg::Stop;
use crate::export::Refusal;

/// The letters: those that mean nothing in C, nor to any reader.
const LETTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789.+";

/// The most threads that write the letters (`formats::working_memory` knows it).
const THREADS: usize = 8;

pub fn write(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let image = Image::of(page.pixels)?;
    let (w, h) = (image.w, image.h);
    // (Choosing and drawing the colours is most of the work.)
    let told = |share: f64| (page.rows_done)((h as f64 * 0.8 * share) as u32);
    let mut counted = Counted::default();
    counted.add(&image, page.threads, page.cancel)?;
    told(0.05);
    let palette = counted.choose(256, page.threads, page.cancel)?;
    drop(counted); // (8 MB that the drawing can use)
    told(0.1);
    let pixels = palette.draw(&image, page.threads, page.cancel, &|rows| told(0.1 + 0.9 * rows as f64 / h as f64))?;
    let palette = palette.drawn();
    let colours = palette.colours.len() + palette.clear.is_some() as usize;
    let letters = if colours > LETTERS.len() { 2 } else { 1 };
    let name = |n: usize| [LETTERS[n % 64], LETTERS[n / 64]];

    let mut head = format!("/* XPM */\nstatic char *image[] = {{\n\"{w} {h} {colours} {letters}\",\n");
    for (n, c) in palette.colours.iter().map(Some).chain(palette.clear.map(|_| None)).enumerate() {
        head.push('"');
        head.extend(name(n)[..letters].iter().map(|b| *b as char));
        match c {
            Some([r, g, b]) => head.push_str(&format!(" c #{r:02X}{g:02X}{b:02X}\",\n")),
            None => head.push_str(" c None\",\n"),
        }
    }
    start(out, head.as_bytes())?;
    let line = w * letters + 4;
    let cut = Cut::new(h as u32, line);
    // (To write the letters is quick: more threads would only hold more of them.)
    let page = Page { threads: page.threads.clamp(1, THREADS), ..*page };
    let make = |k: usize, buf: &mut Vec<u8>| {
        let band = cut.band(k);
        buf.clear();
        // (All of it at once: `push` would take twice as much. The last line is a byte longer.)
        buf.try_reserve_exact(band.len() * line + 1)
            .map_err(|_| CoreError { code: dfv_core::ERR_MEMORY, message: "no memory for the letters".into() })?;
        for y in band.start as usize..band.end as usize {
            buf.push(b'"');
            let row = &pixels[y * w..][..w];
            if letters == 1 {
                buf.extend(row.iter().map(|n| LETTERS[*n as usize]));
            } else {
                row.iter().for_each(|n| buf.extend_from_slice(&name(*n as usize)));
            }
            buf.extend_from_slice(if y + 1 == h { b"\"\n};\n" } else { b"\",\n" });
        }
        Ok(h as u32 - (h as u32 - band.end) / 5)
    };
    in_order(&page, cut.bands(), 2 * page.threads, &make, &mut |buf, rows| {
        out.write_all(buf).map_err(Stop::Io)?;
        (page.rows_done)(rows);
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::super::quant::tests::{holes, photo, plain};
    use super::super::quant::to_palette;
    use super::super::Pixels;
    use super::*;

    /// A small reader, by the manual: the colours of the pixels, None for "None".
    fn read(file: &[u8]) -> (usize, usize, Vec<Option<[u8; 3]>>) {
        let text = std::str::from_utf8(file).unwrap();
        assert!(text.starts_with("/* XPM */\nstatic char *image[] = {\n") && text.ends_with("\"\n};\n"));
        let strings: Vec<&str> = text.split('"').skip(1).step_by(2).collect();
        let [w, h, n, letters] = strings[0].split(' ').map(|v| v.parse().unwrap()).collect::<Vec<usize>>()[..] else { panic!() };
        assert_eq!(strings.len(), 1 + n + h);
        let colours: std::collections::HashMap<&str, Option<[u8; 3]>> = strings[1..=n]
            .iter()
            .map(|s| {
                let (name, colour) = s.split_at(letters);
                let colour = colour.strip_prefix(" c ").unwrap();
                let part = |i: usize| u8::from_str_radix(&colour[i..i + 2], 16).unwrap();
                (name, (colour != "None").then(|| [part(1), part(3), part(5)]))
            })
            .collect();
        assert_eq!(colours.len(), n);
        let pixels = strings[1 + n..].iter().flat_map(|row| {
            assert_eq!(row.len(), w * letters);
            (0..w).map(|x| colours[&row[x * letters..][..letters]])
        });
        (w, h, pixels.collect())
    }

    fn made(page: &Page) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        write(page, &mut out).unwrap();
        out.into_inner()
    }

    #[test]
    fn few_colours_are_exact_and_many_are_gif_s() {
        for (w, h, few) in [(1, 1, 1), (7, 5, 3), (64, 9, 64), (65, 9, 65), (256, 3, 256), (300, 211, 0)] {
            let data = match few {
                0 => photo(w, h),
                n => (0..w * h).flat_map(|i| [(i % n) as u8, 7, 255 - (i % n) as u8]).collect(),
            };
            let file = made(&Page { threads: 3, ..Page::new(plain(&data, w)) });
            assert!(file == made(&Page::new(plain(&data, w))), "other bytes on one thread");
            let (rw, rh, pixels) = read(&file);
            assert_eq!((rw, rh), (w, h));
            let image = Image::of(plain(&data, w)).unwrap();
            let gif = to_palette(&image, 256, 2, Page::new(plain(&data, w)).cancel).unwrap();
            let want: Vec<_> = gif.pixels.iter().map(|n| Some(gif.palette[*n as usize])).collect();
            assert!(pixels == want, "{w} x {h}");
            if few > 0 {
                assert!(pixels.iter().flat_map(|p| p.unwrap()).eq(data.iter().copied()), "{w} x {h}");
            }
        }
    }

    #[test]
    fn what_can_be_seen_through_is_none() {
        for photo in [false, true] {
            let p = holes(90, 40, photo);
            let crate::rich::Samples::U8(samples) = &p.samples else { unreachable!() };
            let (_, _, pixels) = read(&made(&Page::new(Pixels::Rich(&p))));
            for (got, s) in pixels.iter().zip(samples.chunks_exact(4)) {
                assert_eq!(got.is_none(), s[3] < 128);
            }
            assert!(pixels.contains(&None) && pixels.iter().any(Option::is_some));
        }
    }
}
