//! A font whose letters are plain boxes of one size: for tests that compare
//! pixels, which come out the same on every system.

use super::style::Style;
use super::Letters;
use crate::viewer::chrome::clip;
use crate::viewer::render::{scaled, BackBuffer, Rect};
use crate::viewer::text::Align;

pub struct BoxFont {
    pub dpi: u32,
}

impl BoxFont {
    pub fn new(style: &Style) -> BoxFont {
        BoxFont { dpi: style.font_dpi() }
    }

    /// From one letter to the next: about Segoe UI's mean.
    fn step(&self) -> i32 {
        scaled(6.0, self.dpi).max(1)
    }
}

impl Letters for BoxFont {
    fn width(&self, s: &str) -> i32 {
        (s.chars().count() as i32).saturating_mul(self.step())
    }

    fn height(&self) -> i32 {
        scaled(15.0, self.dpi).max(1)
    }

    /// Each letter a filled box, a space nothing. Letters that don't fit are
    /// left out, and the last that does is a low one, for the `…`.
    fn draw(&mut self, buf: &mut BackBuffer, r: Rect, s: &str, colour: [u8; 3], align: Align) {
        let (step, h) = (self.step(), self.height());
        let n = s.chars().count();
        let fit = (r.w.max(0) / step) as usize;
        let x = match align {
            Align::Centre => r.x + (r.w - n.min(fit) as i32 * step) / 2,
            Align::Left => r.x,
        };
        let (tall, gap) = (scaled(8.0, self.dpi).max(1), scaled(1.0, self.dpi));
        let foot = r.y + (r.h - h) / 2 + scaled(12.0, self.dpi);
        for (k, c) in s.chars().take(fit).enumerate().filter(|(_, c)| *c != ' ') {
            let tall = if c == '\u{2026}' || n > fit && k + 1 == fit { (tall / 4).max(1) } else { tall };
            let letter = Rect { x: x + k as i32 * step, y: foot - tall, w: (step - gap).max(1), h: tall };
            buf.fill(clip(letter, r), colour);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_are_boxes() {
        let mut f = BoxFont::new(&Style::dark(96));
        assert_eq!((f.width("ab c"), f.height(), f.width("")), (24, 15, 0));
        let big = BoxFont::new(&Style { text: 1.5, ..Style::dark(192) });
        assert_eq!((big.width("ab c"), big.height()), (72, 45));
        let mut buf = BackBuffer::new(40, 20).unwrap();
        let mut row = |s: &str, r: Rect, align| {
            buf.fill(Rect { x: 0, y: 0, w: 40, h: 20 }, [0; 3]);
            f.draw(&mut buf, r, s, [255; 3], align);
            let px = buf.pixels();
            let line = |y: usize| (0..40).map(|x| if px[(y * 40 + x) * 4] > 0 { '#' } else { '.' }).collect::<String>();
            (line(7), line(13))
        };
        let all = Rect { x: 2, y: 2, w: 36, h: 15 };
        let (top, foot) = row("ab c", all, Align::Left);
        assert_eq!(top, "..#####.#####.......#####...............");
        assert_eq!(top, foot);
        assert_eq!(row("ab c", all, Align::Centre).0, "........#####.#####.......#####.........");
        // Cut: two letters and a low one.
        let (top, foot) = row("abcdef", Rect { w: 20, ..all }, Align::Left);
        assert_eq!(top, "..#####.#####...........................");
        assert_eq!(foot, "..#####.#####.#####.....................");
        assert_eq!(row("abc", Rect { w: 5, ..all }, Align::Centre).0, ".".repeat(40));
        assert_eq!(row("abc", Rect { h: 0, ..all }, Align::Left).0, ".".repeat(40));
    }
}
