//! Text drawing (PHASE3_DESIGN §8): a `Font` measures words, a `Painter` draws
//! them into the back buffer. On Windows both are GDI's (`gdi` below), on the
//! other systems `os::text_linux`'s and `os::mac_text`'s, which have the same
//! names and choose the system's own font; what is shared is here.
//!
//! One face for everything, on Windows `Segoe UI`, 9 pt (`lfHeight =
//! -MulDiv(9, dpi, 72)`), ClearType, made after the first frame (§3.2: no font
//! before it) and made again when the DPI changes. GDI draws into the back
//! buffer's DIB section through a memory DC (`Painter`); measuring uses a memory
//! DC of the font's own. All of it is gdi32 and user32 (`DrawTextW`), which the
//! exe links already: no new DLL.
//!
//! Eliding: Qt's `ElideRight` in `StatusText.paintEvent`
//! (deep_field_viewer.py:1306-1311) ends a cut text with `…`; GDI's
//! `DT_END_ELLIPSIS` with three full stops. So `Font::elided` cuts the text
//! (the longest start that fits with `…`) and it is drawn with
//! `DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX`, the
//! ellipsis flag only a guard.
//!
//! Glyphs outside Segoe UI (`◀ ▶ ✕ ⚠`; `−` is its own): GDI's font linking
//! (Segoe UI's `SystemLink` list) supplies them, so no face is named for
//! them; the VERIFY of §8 is the test `glyphs_outside_segoe_ui_are_drawn`.

#[cfg(windows)]
pub use gdi::{Font, Painter};

#[cfg(target_os = "macos")]
pub use super::os::mac_text::{Font, Painter};
#[cfg(target_os = "linux")]
pub use super::os::text_linux::{Font, Painter};

/// The face (Windows') and the size, in points, of every text of the window.
pub const FACE: &str = "Segoe UI";
pub const POINTS: i32 = 9;

/// `MulDiv(a, b, c)`: a * b / c rounded half away from zero (kernel32's
/// rounding), without the call.
pub fn mul_div(a: i32, b: i32, c: i32) -> i32 {
    let p = a as i64 * b as i64;
    let c = c as i64;
    let q = if (p < 0) != (c < 0) { (p - c / 2) / c } else { (p + c / 2) / c };
    q as i32
}

/// The em height in pixels at `dpi`, negative as GDI's `LOGFONTW` wants it.
pub fn lf_height(dpi: u32) -> i32 {
    -mul_div(POINTS, dpi as i32, 72)
}

/// How a text sits in its rectangle.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Align {
    /// Left, vertically centred, cut with `…` at the right (`StatusText`, `QLabel`).
    Left,
    /// Centred both ways (the toolbar's buttons, the empty canvas).
    Centre,
}

impl Font {
    /// False when there is a better font to be had than when this was made
    /// (`os::text_linux`, whose answer may come late).
    #[cfg(not(target_os = "linux"))]
    pub fn is_current(&self) -> bool {
        true
    }

    /// `s` cut to `width` device px as Qt's `elidedText(ElideRight)` cuts
    /// it: `s` itself when it fits, else the longest start of it that fits
    /// with `…` (U+2026) after it (or `…` alone). GDI's own `DT_END_ELLIPSIS`
    /// puts three full stops (`...`) where Qt puts `…`, so the text is cut
    /// here and `DT_END_ELLIPSIS` only guards the drawing.
    pub fn elided(&self, s: &str, width: i32) -> String {
        if s.is_empty() || self.width(s) <= width {
            return s.to_string();
        }
        let ends: Vec<usize> = s.char_indices().map(|(i, _)| i).skip(1).collect();
        let fits = |n: usize| self.width(&format!("{}\u{2026}", &s[..ends[n]])) <= width;
        // The longest start (ends[n]: after n + 1 characters) that fits.
        let (mut lo, mut hi) = (0usize, ends.len());
        if ends.is_empty() || !fits(0) {
            return "\u{2026}".into();
        }
        while hi - lo > 1 {
            let mid = (lo + hi) / 2;
            if fits(mid) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        format!("{}\u{2026}", &s[..ends[lo]])
    }
}

/// The words by GDI.
#[cfg(windows)]
mod gdi {
    use windows::Win32::Foundation::{COLORREF, RECT, SIZE};
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateFontIndirectW, DeleteDC, DeleteObject, DrawTextW, GdiFlush, GetTextExtentPoint32W,
        SelectObject, SetBkMode, SetTextColor, CLEARTYPE_QUALITY, DEFAULT_CHARSET, DRAW_TEXT_FORMAT, DT_CALCRECT,
        DT_CENTER, DT_END_ELLIPSIS, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, FW_NORMAL, HDC, HFONT, HGDIOBJ, LOGFONTW,
        OUT_DEFAULT_PRECIS, TRANSPARENT,
    };

    use super::{lf_height, Align, FACE};
    use crate::viewer::render::{colorref, BackBuffer, Rect};

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    /// A GDI font and a memory DC to measure with.
    pub struct Font {
        pub dpi: u32,
        hfont: HFONT,
        pub(super) dc: HDC,
        old: HGDIOBJ,
    }

    impl Font {
        /// `face` at 9 pt for `dpi`. None when GDI could not make it.
        pub fn with_face(face: &str, dpi: u32) -> Option<Font> {
            let mut lf = LOGFONTW {
                lfHeight: lf_height(dpi),
                lfWeight: FW_NORMAL.0 as i32,
                lfCharSet: DEFAULT_CHARSET,
                lfOutPrecision: OUT_DEFAULT_PRECIS,
                lfQuality: CLEARTYPE_QUALITY,
                ..Default::default()
            };
            for (d, s) in lf.lfFaceName.iter_mut().zip(face.encode_utf16().take(31)) {
                *d = s;
            }
            // SAFETY: a filled-in LOGFONTW; a memory DC made and kept with the font.
            unsafe {
                let hfont = CreateFontIndirectW(&lf);
                if hfont.is_invalid() {
                    return None;
                }
                let dc = CreateCompatibleDC(None);
                if dc.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(hfont.0));
                    return None;
                }
                let old = SelectObject(dc, HGDIOBJ(hfont.0));
                Some(Font { dpi, hfont, dc, old })
            }
        }

        /// Segoe UI 9 pt at `dpi`.
        pub fn new(dpi: u32) -> Option<Font> {
            Font::with_face(FACE, dpi)
        }

        /// The advance width of `s` in device px (what `QFontMetrics.horizontalAdvance` gives).
        pub fn width(&self, s: &str) -> i32 {
            if s.is_empty() {
                return 0;
            }
            let w = wide(s);
            let mut size = SIZE::default();
            // SAFETY: our DC with the font selected; the text and a SIZE.
            unsafe {
                let _ = GetTextExtentPoint32W(self.dc, &w, &mut size);
            }
            size.cx
        }

        /// The line height (`DT_CALCRECT` of one line), device px.
        pub fn height(&self) -> i32 {
            let mut w = wide("Ag");
            let mut r = RECT::default();
            // SAFETY: our DC; DT_CALCRECT only measures.
            unsafe {
                DrawTextW(self.dc, &mut w, &mut r, DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX);
            }
            r.bottom - r.top
        }
    }

    impl Drop for Font {
        fn drop(&mut self) {
            // SAFETY: our DC and font; the font is deselected before it goes.
            unsafe {
                SelectObject(self.dc, self.old);
                let _ = DeleteDC(self.dc);
                let _ = DeleteObject(HGDIOBJ(self.hfont.0));
            }
        }
    }

    /// Drawing GDI text into a back buffer. Direct pixel writes to the buffer
    /// must not be made while a Painter is alive (GDI batches its drawing; the
    /// Painter flushes when it goes), so it holds the buffer for itself.
    pub struct Painter<'a> {
        dc: HDC,
        old_bitmap: HGDIOBJ,
        old_font: HGDIOBJ,
        /// The font stays selected while the Painter lives.
        _font: &'a Font,
    }

    impl<'a> Painter<'a> {
        pub fn new(buf: &'a mut BackBuffer, font: &'a Font) -> Option<Painter<'a>> {
            // SAFETY: a memory DC; the buffer's bitmap is selected into it only
            // while this Painter lives (it is never selected anywhere else).
            unsafe {
                let dc = CreateCompatibleDC(None);
                if dc.is_invalid() {
                    return None;
                }
                let old_bitmap = SelectObject(dc, HGDIOBJ(buf.bitmap().0));
                let old_font = SelectObject(dc, HGDIOBJ(font.hfont.0));
                SetBkMode(dc, TRANSPARENT);
                Some(Painter { dc, old_bitmap, old_font, _font: font })
            }
        }

        /// Draw `s` in `r` (client px) in `colour`.
        pub fn text(&mut self, r: Rect, s: &str, colour: [u8; 3], align: Align) {
            if s.is_empty() || r.w <= 0 || r.h <= 0 {
                return;
            }
            let mut w = wide(s);
            let mut rc = RECT { left: r.x, top: r.y, right: r.x + r.w, bottom: r.y + r.h };
            let flags: DRAW_TEXT_FORMAT = DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX;
            let flags = match align {
                Align::Left => flags | DT_END_ELLIPSIS,
                Align::Centre => flags | DT_CENTER,
            };
            // SAFETY: our DC with the buffer's bitmap and the font selected.
            unsafe {
                SetTextColor(self.dc, COLORREF(colorref(colour)));
                DrawTextW(self.dc, &mut w, &mut rc, flags);
            }
        }
    }

    impl Drop for Painter<'_> {
        fn drop(&mut self) {
            // SAFETY: our DC; what was selected goes back before it is deleted.
            unsafe {
                let _ = GdiFlush();
                SelectObject(self.dc, self.old_font);
                SelectObject(self.dc, self.old_bitmap);
                let _ = DeleteDC(self.dc);
            }
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::viewer::render::{BackBuffer, Rect};
    use windows::Win32::Graphics::Gdi::{GetGlyphIndicesW, GGI_MARK_NONEXISTING_GLYPHS};

    #[test]
    fn mul_div_rounds_like_kernel32() {
        assert_eq!(mul_div(9, 96, 72), 12);
        assert_eq!(mul_div(9, 120, 72), 15);
        assert_eq!(mul_div(9, 144, 72), 18);
        assert_eq!(mul_div(9, 168, 72), 21);
        assert_eq!(mul_div(9, 192, 72), 24);
        assert_eq!(mul_div(9, 100, 72), 13); // 12.5 -> 13 (half away from zero)
        assert_eq!(mul_div(-9, 100, 72), -13);
        assert_eq!(lf_height(96), -12);
    }

    #[test]
    fn widths_and_eliding() {
        let f = Font::new(96).expect("Segoe UI");
        assert_eq!(f.width(""), 0);
        let (a, b) = (f.width("Fit"), f.width("Crop / export"));
        assert!(a > 5 && b > a, "{a} {b}");
        assert!(f.height() >= 14 && f.height() <= 18, "{}", f.height());
        let long = "Scroll to zoom  ·  drag to pan  ·  double-click for 100% / fit";
        assert_eq!(f.elided(long, 10_000), long);
        let cut = f.elided(long, 120);
        assert!(cut.ends_with('\u{2026}') && cut.chars().count() < long.chars().count(), "{cut}");
        let start = cut.trim_end_matches('\u{2026}');
        assert!(long.starts_with(start), "{cut}");
        assert!(f.width(&cut) <= 120, "{cut}: {}", f.width(&cut));
        // One character more would not fit.
        let more: String = long.chars().take(start.chars().count() + 1).chain(Some('\u{2026}')).collect();
        assert!(f.width(&more) > 120, "{more}");
        // A bigger DPI: a bigger font.
        let g = Font::new(144).expect("Segoe UI at 144 dpi");
        assert!(g.width("Crop / export") > b);
    }

    /// Draw `s` white on black in a small DIB; the lit pixels' sum of
    /// green values and the pixels themselves.
    fn render(font: &Font, s: &str) -> (u64, Vec<u8>) {
        let mut b = BackBuffer::new(48, 32).expect("a DIB");
        {
            let mut p = Painter::new(&mut b, font).expect("a DC");
            p.text(Rect { x: 0, y: 0, w: 48, h: 32 }, s, [255, 255, 255], Align::Centre);
        }
        let px = b.pixels().to_vec();
        let lit = px.chunks_exact(4).map(|p| p[1] as u64).sum();
        (lit, px)
    }

    /// The VERIFY of PHASE3_DESIGN §8: each of `◀ ▶ ✕ ⚠ −` drawn in Segoe UI
    /// comes out as a glyph (not blank, not the "missing" box of an
    /// unassigned code point), and whether Segoe UI has it itself or font
    /// linking brought it. Prints the table (`--nocapture`). Recorded
    /// 2026-12-13 on this PC: − is Segoe UI's own; ◀ ▶ ✕ come by linking
    /// (MS UI Gothic is the first linked face that has them), ⚠ too (Yu
    /// Gothic UI); all drawn, none a box, so no face is named explicitly.
    #[test]
    fn glyphs_outside_segoe_ui_are_drawn() {
        let f = Font::new(96).expect("Segoe UI");
        // Segoe UI's font links (HKLM ...\\FontLink\\SystemLink, in order) and the emoji face.
        let linked: Vec<(&str, Font)> = ["Tahoma", "Meiryo UI", "MS UI Gothic", "Microsoft JhengHei UI", "Microsoft YaHei UI", "Malgun Gothic", "PMingLiU", "SimSun", "Gulim", "Yu Gothic UI", "Segoe UI Symbol", "Segoe UI Emoji"]
            .iter()
            .filter_map(|face| Font::with_face(face, 96).map(|f| (*face, f)))
            .collect();
        let (_, missing) = render(&f, "\u{0378}");
        let (_, missing2) = render(&f, "\u{E0FFF}");
        for (ch, name) in [('\u{25C0}', "U+25C0 \u{25C0}"), ('\u{25B6}', "U+25B6 \u{25B6}"), ('\u{2715}', "U+2715 \u{2715}"), ('\u{26A0}', "U+26A0 \u{26A0}"), ('\u{2212}', "U+2212 \u{2212}")] {
            let s = ch.to_string();
            let (lit, px) = render(&f, &s);
            let has = |font: &Font| {
                let mut gi = [0u16; 1];
                let w: Vec<u16> = s.encode_utf16().chain(Some(0)).collect();
                // SAFETY: the font's DC; one UTF-16 unit, one glyph index out.
                unsafe { GetGlyphIndicesW(font.dc, windows::core::PCWSTR(w.as_ptr()), 1, gi.as_mut_ptr(), GGI_MARK_NONEXISTING_GLYPHS) };
                gi[0] != 0xFFFF
            };
            let from = if has(&f) {
                "Segoe UI itself".to_string()
            } else {
                // The first linked face that has the glyph itself is where it comes from.
                match linked.iter().find(|(_, lf)| has(lf)) {
                    // (GDI scales a linked face to Segoe UI's metrics, so its
                    // pixels differ from the face drawn on its own.)
                    Some((face, _)) => format!("by font linking (the first linked face that has it: {face})"),
                    None => "linked: a font not in the list".to_string(),
                }
            };
            println!("glyph {name}: drawn ({lit} lit), {from}, width {} px", f.width(&s));
            assert!(lit > 0, "{name} drew nothing");
            assert!(px != missing && px != missing2, "{name} came out as the missing-glyph box");
        }
    }
}

