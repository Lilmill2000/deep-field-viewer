//! The coloured pictures of an emoji font (Noto Color Emoji on nearly every
//! system): PNG files in its tables `CBDT` and `CBLC`. swash reads them too,
//! but trusts what the tables say: a damaged one makes it loop for minutes or
//! take gigabytes, and an index of kind 4 that is sound makes it loop for good.

use std::sync::atomic::AtomicI32;

use dfv_core::api;
use swash::{tag_from_bytes, FontRef};

/// A picture is this wide and high at most; they are 136 x 128.
const MOST: u32 = 256;

/// The biggest pictures of a font, and where they are listed in `CBLC`.
#[derive(Clone, Copy)]
pub struct Strike {
    list: usize,
    parts: usize,
    /// The size they are drawn for, in pixels to the em.
    pub em: u8,
}

/// One picture, its colours multiplied by how much it covers.
pub struct Picture {
    pub w: usize,
    pub h: usize,
    /// BGRA.
    pub px: Vec<u8>,
    /// Where its left and its top are, from the letter's place on the line.
    pub left: i8,
    pub top: i8,
}

fn u16_at(d: &[u8], at: usize) -> Option<usize> {
    d.get(at..at.checked_add(2)?).map(|b| u16::from_be_bytes([b[0], b[1]]) as usize)
}

fn u32_at(d: &[u8], at: usize) -> Option<usize> {
    d.get(at..at.checked_add(4)?).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize)
}

impl Strike {
    pub fn of(font: &FontRef) -> Option<Strike> {
        font.table(tag_from_bytes(b"CBDT"))?;
        let list = font.table(tag_from_bytes(b"CBLC"))?;
        let sizes = u32_at(list, 4)?.min(16);
        let one = |i: usize| {
            let at = 8 + 48 * i;
            let strike = Strike { list: u32_at(list, at)?, parts: u32_at(list, at + 8)?.min(4096), em: *list.get(at + 45)? };
            (strike.em > 0).then_some(strike)
        };
        (0..sizes).filter_map(one).max_by_key(|s| s.em)
    }

    /// The PNG file of a letter, its left and its top.
    fn file<'a>(&self, font: &FontRef<'a>, id: u16) -> Option<(&'a [u8], i8, i8)> {
        let (list, data) = (font.table(tag_from_bytes(b"CBLC"))?, font.table(tag_from_bytes(b"CBDT"))?);
        let id = id as usize;
        let part = (0..self.parts).map(|i| self.list + 8 * i).find_map(|at| {
            let (from, to) = (u16_at(list, at)?, u16_at(list, at + 2)?);
            (from <= id && id <= to).then_some((from, self.list.checked_add(u32_at(list, at + 4)?)?))
        });
        let (from, head) = part?;
        let (kind, form, base) = (u16_at(list, head)?, u16_at(list, head + 2)?, u32_at(list, head + 4)?);
        let n = id - from;
        let at = match kind {
            1 => u32_at(list, head + 8 + 4 * n)?,
            3 => u16_at(list, head + 8 + 2 * n)?,
            _ => return None,
        };
        let one = data.get(base.checked_add(at)?..)?;
        // Height and width, left, top, and the advance once or three times over.
        let measures = match form {
            17 => 5,
            18 => 8,
            _ => return None,
        };
        let (left, top) = (*one.get(2)? as i8, *one.get(3)? as i8);
        let file = one.get(measures + 4..)?.get(..u32_at(one, measures)?)?;
        Some((file, left, top))
    }

    pub fn picture(&self, font: &FontRef, id: u16) -> Option<Picture> {
        let (file, left, top) = self.file(font, id)?;
        let size = api::png_probe(file).ok()?;
        let (w, h) = (size.width, size.height);
        if w == 0 || h == 0 || w > MOST || h > MOST {
            return None;
        }
        // On black it is its colours, multiplied; what is lighter on white is what it lets through.
        let on = |page: u8| {
            let mut out = vec![0u8; (w * h * 3) as usize];
            let go = AtomicI32::new(0);
            let done = api::png_decode(file, &mut out, w as usize * 3, w, h, [page; 3], 1, h as i32, &go, &mut |_, _| false);
            done.is_ok().then_some(out)
        };
        let (black, white) = (on(0)?, on(255)?);
        let px = black.chunks_exact(3).zip(white.chunks_exact(3));
        let px = px.flat_map(|(b, w)| [b[2], b[1], b[0], 255 - w[1].saturating_sub(b[1])]).collect();
        Some(Picture { w: w as usize, h: h as usize, px, left, top })
    }
}

impl Picture {
    /// Made `by` times as big (smaller, mostly): each pixel the mean of what it covers.
    pub fn scaled(&self, by: f32) -> (usize, usize, Vec<u8>) {
        let size = |n: usize| ((n as f32 * by).round() as usize).clamp(1, 4 * MOST as usize);
        let (w, h) = (size(self.w), size(self.h));
        let span = |i: usize, n: usize, of: usize| (i * of / n, ((i + 1) * of).div_ceil(n));
        let mut out = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            let (y0, y1) = span(y, h, self.h);
            for x in 0..w {
                let (x0, x1) = span(x, w, self.w);
                let mut sum = [0u32; 4];
                for row in y0..y1 {
                    for p in self.px[(row * self.w + x0) * 4..(row * self.w + x1) * 4].chunks_exact(4) {
                        sum.iter_mut().zip(p).for_each(|(s, v)| *s += *v as u32);
                    }
                }
                let n = ((y1 - y0) * (x1 - x0)) as u32;
                out.extend(sum.map(|s| ((s + n / 2) / n) as u8));
            }
        }
        (w, h, out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A font with two pictures of 3 x 2 pixels, for the glyphs 5 and 6, and its index of kind `kind`.
    fn font(kind: u16, form: u16) -> Vec<u8> {
        let mut png = Vec::new();
        let rgb: Vec<u8> = (0..18).map(|v| v * 14).collect();
        api::png_write(&mut png, &rgb, 9, 3, 2, None, 0.0, 0, 2, 6, 2, 1, &AtomicI32::new(0)).unwrap();
        let mut one = vec![2, 3, 0xff, 7, 4];
        one.resize(if form == 18 { 8 } else { 5 }, 0);
        one.extend((png.len() as u32).to_be_bytes());
        one.extend(&png);
        let data: Vec<u8> = [&[0, 3, 0, 0], &one[..], &one[..]].concat();

        let words = |v: &[u16]| v.iter().flat_map(|v| v.to_be_bytes()).collect::<Vec<u8>>();
        let mut list = vec![0, 3, 0, 0, 0, 0, 0, 1];
        list.extend([0, 0, 0, 56, 0, 0, 0, 24, 0, 0, 0, 1]);
        list.resize(56, 0);
        list[53] = 10; // Pixels to the em.
        list.extend(words(&[5, 6, 0, 8, kind, form, 0, 4]));
        for at in [0, one.len() as u32, 2 * one.len() as u32] {
            list.extend(&at.to_be_bytes()[if kind == 3 { 2 } else { 0 }..]);
        }

        let mut out = vec![0, 1, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0];
        let mut at = 12 + 32;
        for (tag, table) in [(b"CBDT", &data), (b"CBLC", &list)] {
            out.extend(tag);
            [0, at as u32, table.len() as u32].iter().for_each(|v| out.extend(v.to_be_bytes()));
            at += table.len();
        }
        [out, data, list].concat()
    }

    #[test]
    fn pictures_of_a_font() {
        for (kind, form) in [(1, 17), (3, 17), (1, 18)] {
            let data = font(kind, form);
            let font = FontRef::from_index(&data, 0).unwrap();
            let strike = Strike::of(&font).unwrap();
            assert_eq!(strike.em, 10);
            for id in [5, 6] {
                let p = strike.picture(&font, id).unwrap();
                assert_eq!((p.w, p.h, p.left, p.top), (3, 2, -1, 7));
                assert_eq!(p.px[..8], [28, 14, 0, 255, 70, 56, 42, 255]);
                assert_eq!(p.scaled(1.0), (3, 2, p.px.clone()));
                let (w, h, px) = p.scaled(0.1);
                assert_eq!((w, h, px), (1, 1, vec![133, 119, 105, 255]));
                assert_eq!(p.scaled(2.0).2.len(), 6 * 4 * 4);
            }
            assert!(strike.picture(&font, 4).is_none() && strike.picture(&font, 7).is_none());
        }
        let data = font(4, 17);
        let font = FontRef::from_index(&data, 0).unwrap();
        assert!(Strike::of(&font).unwrap().picture(&font, 5).is_none());
    }

    /// Whatever byte of it is wrong, and wherever it ends.
    #[test]
    fn damaged_pictures() {
        let data = font(1, 17);
        let ask = |data: &[u8]| {
            let Some(font) = FontRef::from_index(data, 0) else { return };
            let Some(strike) = Strike::of(&font) else { return };
            for id in [0, 5, 6, 0xffff] {
                strike.picture(&font, id);
            }
        };
        for at in 0..data.len() {
            ask(&data[..at]);
            for v in [0, 1, 0x7f, 0xff] {
                let mut bad = data.clone();
                bad[at] = v;
                ask(&bad);
            }
        }
    }
}
