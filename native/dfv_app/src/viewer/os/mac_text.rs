//! Words on macOS by CoreText, with the names of `text.rs`: the system's own
//! font (San Francisco), another one of its for the letters that lacks, right
//! to left where a script runs so. Grey at the edges, never coloured: a Mac's
//! screen has no order of colours to go by since macOS 10.14.
//!
//! - **One size, drawn larger.** The font is made at 9 points of 1/72 inch, 12
//!   units, whatever the scaling is, and drawn `dpi / 96` times as large, as
//!   every Mac program's words are. San Francisco has other shapes and gaps for
//!   other sizes, so only then a line is at 200% twice as wide as at 100%.
//! - **Lines are kept** (`LINES` of them): to find the letters, their fonts and
//!   their places takes far longer than to draw them, and the bars show the same
//!   words again and again. A kept line has no colour: that is the context's.
//! - **A line runs from left to right**, as on Windows; Hebrew or Arabic in it
//!   runs its own way. By the system's rule a name in Hebrew would turn the whole
//!   line round, the picture's size and all.
//! - Fonts belong to the thread they were made on (CoreText's lines may not be
//!   used by two at once); each has its own.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::marker::PhantomData;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicU64, Ordering};

use super::mac_sys::{dictionary, string, CgRect, Id, Owned, Pool};
use crate::viewer::render::{BackBuffer, Rect};
use crate::viewer::text::{Align, POINTS};

#[link(name = "CoreText", kind = "framework")]
extern "C" {
    static kCTFontAttributeName: Id;
    static kCTForegroundColorFromContextAttributeName: Id;
    static kCTParagraphStyleAttributeName: Id;
    fn CTFontCreateUIFontForLanguage(kind: u32, size: f64, language: Id) -> Id;
    fn CTFontGetAscent(font: Id) -> f64;
    fn CTFontGetDescent(font: Id) -> f64;
    fn CTParagraphStyleCreate(settings: *const Setting, count: usize) -> Id;
    fn CTLineCreateWithAttributedString(text: Id) -> Id;
    fn CTLineGetTypographicBounds(line: Id, ascent: *mut f64, descent: *mut f64, leading: *mut f64) -> f64;
    fn CTLineDraw(line: Id, context: Id);
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFBooleanTrue: Id;
    fn CFAttributedStringCreate(allocator: Id, text: Id, attributes: Id) -> Id;
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    static kCGColorSpaceSRGB: Id;
    fn CGColorSpaceCreateWithName(name: Id) -> Id;
    fn CGBitmapContextCreate(data: *mut c_void, w: usize, h: usize, bits: usize, stride: usize, space: Id, layout: u32) -> Id;
    fn CGContextSetTextMatrix(context: Id, matrix: Matrix);
    fn CGContextSetShouldSmoothFonts(context: Id, on: bool);
    fn CGContextSetFillColorSpace(context: Id, space: Id);
    fn CGContextSetFillColor(context: Id, parts: *const f64);
    fn CGContextSaveGState(context: Id);
    fn CGContextRestoreGState(context: Id);
    fn CGContextClipToRect(context: Id, r: CgRect);
    fn CGContextScaleCTM(context: Id, x: f64, y: f64);
    fn CGContextSetTextPosition(context: Id, x: f64, y: f64);
}

/// `CTParagraphStyleSetting`.
#[repr(C)]
struct Setting {
    what: u32,
    size: usize,
    value: *const i8,
}

/// `CGAffineTransform`.
#[repr(C)]
#[derive(Default)]
struct Matrix {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    x: f64,
    y: f64,
}

/// How a back buffer's pixels lie for CoreGraphics: 32 bits, blue lowest,
/// nothing in the highest eight (`kCGImageAlphaNoneSkipFirst`,
/// `kCGBitmapByteOrder32Little`).
pub const BGRX: u32 = 6 | 2 << 12;

/// The colours of every picture and word of the window.
pub fn srgb() -> Option<Owned> {
    // SAFETY: the system's own name for it; the new count is ours.
    unsafe { Owned::new(CGColorSpaceCreateWithName(kCGColorSpaceSRGB)) }
}

/// Ask for the font now, on a thread of its own: for the program's start, so that the
/// first words needn't wait. (A process's first ones take many times as long as all
/// others: the system looks for its fonts then.)
pub fn warm() {
    drop(warming());
}

/// When the window's thread asked for its first font, had it, had drawn its first words
/// and handed them to the screen: Unix time, 0 for not yet. (For the tests: a start
/// whose words waited for the font shows it here.)
static FIRSTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

pub(super) fn firsts() -> [f64; 4] {
    [0, 1, 2, 3].map(|i| f64::from_bits(FIRSTS[i].load(Ordering::Relaxed)))
}

/// `FIRSTS[i]` is now, if this is the first time, and this the window's thread.
pub(super) fn first(i: usize) {
    if FIRSTS[i].load(Ordering::Relaxed) != 0 || i > 0 && FIRSTS[i - 1].load(Ordering::Relaxed) == 0 {
        return;
    }
    // SAFETY: no arguments.
    if unsafe { libc::pthread_main_np() } == 0 {
        return;
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |t| t.as_secs_f64());
    FIRSTS[i].store(now.to_bits(), Ordering::Relaxed);
}

/// Makes a font, draws a word and lets go of both.
pub(super) fn warming() -> Option<std::thread::JoinHandle<()>> {
    let draw = || {
        let (Some(font), Some(mut buf)) = (Font::new(96), BackBuffer::new(64, 32)) else { return };
        if let Some(mut p) = Painter::new(&mut buf, &font) {
            p.text(Rect { x: 0, y: 0, w: 64, h: 32 }, "Open", [255; 3], Align::Left);
        }
    };
    std::thread::Builder::new().name("dfv-font".into()).spawn(draw).ok()
}

/// How many lines a font keeps: the bars, a panel and an open list have fewer.
pub(super) const LINES: usize = 128;

struct Line {
    line: Owned,
    /// Device pixels.
    width: i32,
    /// When it was last wanted (`Kept::now`).
    used: u64,
}

#[derive(Default)]
struct Kept {
    lines: HashMap<Box<str>, Line>,
    now: u64,
}

/// The window's font at one size.
pub struct Font {
    pub dpi: u32,
    /// What every line is made with: the font, the way it runs.
    attributes: Owned,
    space: Owned,
    scale: f64,
    /// Above and below the line the letters stand on, device pixels.
    ascent: i32,
    descent: i32,
    kept: RefCell<Kept>,
}

impl Font {
    /// 9 points at `dpi`; None when there is no font at all.
    pub fn new(dpi: u32) -> Option<Font> {
        const SYSTEM_FONT: u32 = 2; // kCTFontUIFontSystem
        const WRITING_DIRECTION: u32 = 13; // kCTParagraphStyleSpecifierBaseWritingDirection
        const LEFT_TO_RIGHT: i8 = 0;
        first(0);
        let _pool = Pool::new();
        let scale = dpi.max(1) as f64 / 96.0;
        // SAFETY: numbers, one setting with its value and its size, and objects
        // that live; what is made is ours.
        unsafe {
            let font = Owned::new(CTFontCreateUIFontForLanguage(SYSTEM_FONT, POINTS as f64 * 96.0 / 72.0, null_mut()))?;
            let setting = Setting { what: WRITING_DIRECTION, size: 1, value: &LEFT_TO_RIGHT };
            let style = Owned::new(CTParagraphStyleCreate(&setting, 1))?;
            let attributes = dictionary(&[
                (kCTFontAttributeName, font.id()),
                (kCTForegroundColorFromContextAttributeName, kCFBooleanTrue),
                (kCTParagraphStyleAttributeName, style.id()),
            ])?;
            let up = |v: f64| (v * scale).ceil() as i32;
            let (ascent, descent) = (up(CTFontGetAscent(font.id())), up(CTFontGetDescent(font.id())));
            let space = srgb()?;
            first(1);
            Some(Font { dpi, attributes, space, scale, ascent, descent, kept: RefCell::default() })
        }
    }

    /// `f` with the line `s` and its width. None: CoreText couldn't make it.
    fn with_line<T>(&self, s: &str, f: impl FnOnce(Id, i32) -> T) -> Option<T> {
        let mut kept = self.kept.borrow_mut();
        kept.now += 1;
        let now = kept.now;
        if !kept.lines.contains_key(s) {
            let line = self.shape(s)?;
            if kept.lines.len() >= LINES {
                let oldest = kept.lines.iter().min_by_key(|(_, l)| l.used).map(|(s, _)| s.clone());
                oldest.and_then(|s| kept.lines.remove(&s));
            }
            kept.lines.insert(s.into(), line);
        }
        let l = kept.lines.get_mut(s)?;
        l.used = now;
        Some(f(l.line.id(), l.width))
    }

    fn shape(&self, s: &str) -> Option<Line> {
        let _pool = Pool::new();
        let text = string(s)?;
        // SAFETY: objects that live; what is made is ours. The three numbers
        // that aren't wanted may be left out.
        unsafe {
            let text = Owned::new(CFAttributedStringCreate(null_mut(), text.id(), self.attributes.id()))?;
            let line = Owned::new(CTLineCreateWithAttributedString(text.id()))?;
            let width = CTLineGetTypographicBounds(line.id(), null_mut(), null_mut(), null_mut()) * self.scale;
            // (Less a hair: 24.000000001 is 24.)
            Some(Line { line, width: (width - 1e-3).ceil() as i32, used: 0 })
        }
    }

    /// The width of `s` in device pixels, spaces at its end too.
    pub fn width(&self, s: &str) -> i32 {
        if s.is_empty() {
            return 0;
        }
        self.with_line(s, |_, width| width).unwrap_or(0)
    }

    /// The height of a line.
    pub fn height(&self) -> i32 {
        self.ascent + self.descent
    }

    #[cfg(test)]
    pub(super) fn lines_kept(&self) -> usize {
        self.kept.borrow().lines.len()
    }
}

/// Words drawn into a back buffer, which it holds for itself.
pub struct Painter<'a> {
    font: &'a Font,
    context: Owned,
    /// The buffer's height: CoreGraphics counts rows from below.
    high: i32,
    _pool: Pool,
    _buf: PhantomData<&'a mut BackBuffer>,
}

impl<'a> Painter<'a> {
    pub fn new(buf: &'a mut BackBuffer, font: &'a Font) -> Option<Painter<'a>> {
        let pool = Pool::new();
        let (w, h, stride) = (buf.w as usize, buf.h as usize, buf.stride());
        let data = buf.pixels().as_mut_ptr().cast();
        // SAFETY: `data` has `h` rows of `stride` bytes, and nobody else touches
        // them while the context lives; the rest are numbers and our own objects.
        let context = unsafe {
            let c = Owned::new(CGBitmapContextCreate(data, w, h, 8, stride, font.space.id(), BGRX))?;
            CGContextSetTextMatrix(c.id(), Matrix { a: 1.0, d: 1.0, ..Matrix::default() });
            CGContextSetShouldSmoothFonts(c.id(), false);
            CGContextSetFillColorSpace(c.id(), font.space.id());
            c
        };
        Some(Painter { font, context, high: buf.h, _pool: pool, _buf: PhantomData })
    }

    /// Draw `s` in `r` (client pixels), as one line; what doesn't fit there is
    /// cut, at the left with `…`.
    pub fn text(&mut self, r: Rect, s: &str, colour: [u8; 3], align: Align) {
        if s.is_empty() || r.w <= 0 || r.h <= 0 {
            return;
        }
        let (font, context, high) = (self.font, self.context.id(), self.high);
        let cut;
        let s = if align == Align::Left && font.width(s) > r.w {
            cut = font.elided(s, r.w);
            &cut
        } else {
            s
        };
        let foot = r.y + (r.h - font.height()).div_euclid(2) + font.ascent;
        let parts = [colour[0], colour[1], colour[2], 255].map(|v| v as f64 / 255.0);
        font.with_line(s, |line, width| {
            let x = match align {
                Align::Left => r.x,
                Align::Centre => r.x + ((r.w - width) / 2).max(0),
            };
            // SAFETY: our own context and line; `parts` has the space's three and
            // how opaque it is.
            unsafe {
                CGContextSaveGState(context);
                CGContextSetFillColor(context, parts.as_ptr());
                CGContextClipToRect(context, CgRect { x: r.x as f64, y: (high - r.y - r.h) as f64, w: r.w as f64, h: r.h as f64 });
                CGContextScaleCTM(context, font.scale, font.scale);
                CGContextSetTextPosition(context, x as f64 / font.scale, (high - foot) as f64 / font.scale);
                CTLineDraw(line, context);
                CGContextRestoreGState(context);
            }
            first(2);
        });
    }
}
