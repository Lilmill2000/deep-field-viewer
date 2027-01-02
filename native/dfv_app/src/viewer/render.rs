//! Drawing (PHASE3_DESIGN §4): the window's BGRX back buffer, the layout of
//! its strips, and the resampling of the picture into the canvas.
//!
//! - The back buffer is one 32-bpp top-down bitmap the size of the client
//!   area: on Windows a DIB section (GDI draws the words into it), which
//!   `WM_PAINT` hands over with `SetDIBitsToDevice`; elsewhere plain memory.
//! - The canvas is filled from one zoom level `k` (`level_for`, §4.2; the
//!   caller picks it and gives the level's rows) by scale `t = zoom * 2**k`:
//!   an area average (box filter, with whole and partial source pixels)
//!   below 1, nearest at exactly 1 (whole pixels, no blur), and above it
//!   smooth (Lanczos' filter), or nearest again (hard pixels) where the user
//!   has switched that off (`Source::sharp`).
//! - Device rows whose source rows are not loaded yet are left alone (the
//!   caller keeps them canvas colour), so the first frame can show the bands
//!   that are in (§3.3).
//! - A pan moves the canvas's pixels inside the back buffer (`shift`) and
//!   only the strips it uncovers are resampled (§4.3).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use super::colour::Screen;
use super::view::View;
#[cfg(windows)]
use gdi::Memory;
#[cfg(windows)]
pub use gdi::{client_size, colorref, present_pixels};

/// Canvas colour (`Canvas.paintEvent`, deep_field_viewer.py:589).
pub const CANVAS: [u8; 3] = [16, 16, 18];
/// Window colour of the toolbar and status bar (`dark_palette`, 2954).
pub const WINDOW: [u8; 3] = [37, 37, 40];
/// Toolbar and status bar heights in logical px (PHASE3_DESIGN §6.5).
pub const TOOLBAR_H: f64 = 31.0;
pub const STATUS_H: f64 = 29.0;
/// Beside a panel (1.1.0's window, probed 2026-12-21): the gap between it and
/// the canvas, what the canvas keeps when the window is too narrow for both,
/// and what the panel keeps when there is not even room for that.
const PANEL_GAP: f64 = 6.0;
const CANVAS_LEAST: f64 = 320.0;
const PANEL_LEAST: f64 = 68.0;

/// A rectangle in client pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// Where the strips and the canvas are in a `w` x `h` client area at `dpi`.
/// The strips have their final heights from the first paint on, so the
/// first frame is fitted to the canvas the picture keeps (§3.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    pub toolbar: Rect,
    pub canvas: Rect,
    pub status: Rect,
    /// A tool's panel at the right of the canvas; empty while none is open.
    pub panel: Rect,
}

/// A logical length at `dpi`, rounded to whole device px.
pub fn scaled(logical: f64, dpi: u32) -> i32 {
    (logical * dpi as f64 / 96.0).round() as i32
}

impl Layout {
    pub fn new(w: i32, h: i32, dpi: u32) -> Layout {
        let (w, h) = (w.max(0), h.max(0));
        let tb = scaled(TOOLBAR_H, dpi).min(h);
        let sb = scaled(STATUS_H, dpi).min(h - tb);
        Layout {
            toolbar: Rect { x: 0, y: 0, w, h: tb },
            canvas: Rect { x: 0, y: tb, w, h: h - tb - sb },
            status: Rect { x: 0, y: h - sb, w, h: sb },
            panel: Rect::default(),
        }
    }

    /// Full screen (§6.8): no toolbar, no status bar; the canvas is the
    /// whole client area (the slide-down bar is drawn over it).
    pub fn full(w: i32, h: i32) -> Layout {
        let (w, h) = (w.max(0), h.max(0));
        let (toolbar, status) = (Rect { x: 0, y: 0, w, h: 0 }, Rect { x: 0, y: h, w, h: 0 });
        Layout { toolbar, canvas: Rect { x: 0, y: 0, w, h }, status, panel: Rect::default() }
    }

    /// The same with a panel `width` logical px wide at the right, as high as
    /// the canvas, which gives it the room. In a window too narrow for that it
    /// is the panel that gets narrower, until the canvas has 320 px: as in
    /// 1.1.0, whose window can't be made narrower than 394 then. This one can,
    /// and there the canvas gives way after all.
    pub fn with_panel(self, width: f64, dpi: u32) -> Layout {
        let c = self.canvas;
        let room = (c.w - scaled(PANEL_GAP, dpi)).max(0);
        let least = scaled(PANEL_LEAST.min(width), dpi);
        let w = scaled(width, dpi).min(room - scaled(CANVAS_LEAST, dpi)).max(least).min(room);
        Layout { canvas: Rect { w: room - w, ..c }, panel: Rect { x: c.x + c.w - w, w, ..c }, ..self }
    }
}

/// The window's back buffer: `w` x `h` BGRX pixels.
pub struct BackBuffer {
    pub w: i32,
    pub h: i32,
    bits: *mut u8,
    /// Holds the pixels, and frees them with the buffer.
    memory: Memory,
}

// SAFETY: a DIB section's memory and handle belong to the process, not to a
// thread (GDI objects are per process; only a DC must not be shared between
// threads at once), and plain memory to nobody else. The first frame
// (first.rs, P4-5) is drawn into a buffer on the `dfv-first` thread and then
// moved, whole, to the window's thread; no two threads use one buffer at the
// same time.
unsafe impl Send for BackBuffer {}

impl BackBuffer {
    /// A new buffer (its pages come zeroed from the OS on first write).
    pub fn new(w: i32, h: i32) -> Option<BackBuffer> {
        if w <= 0 || h <= 0 {
            return None;
        }
        let (memory, bits) = Memory::new(w, h)?;
        Some(BackBuffer { w, h, bits, memory })
    }

    pub fn stride(&self) -> usize {
        self.w as usize * 4
    }

    /// Every pixel, row after row.
    pub fn pixels(&mut self) -> &mut [u8] {
        // SAFETY: the memory holds w * h * 4 bytes for as long as `self` lives.
        unsafe { std::slice::from_raw_parts_mut(self.bits, self.stride() * self.h as usize) }
    }

    /// The same, only to read.
    #[cfg(not(windows))]
    pub fn bytes(&self) -> &[u8] {
        // SAFETY: as in `pixels`; nobody writes while this is borrowed.
        unsafe { std::slice::from_raw_parts(self.bits, self.stride() * self.h as usize) }
    }

    /// Fill a rectangle (clipped to the buffer) with one colour.
    pub fn fill(&mut self, r: Rect, c: [u8; 3]) {
        let (x0, y0) = (r.x.max(0), r.y.max(0));
        let (x1, y1) = ((r.x + r.w).min(self.w), (r.y + r.h).min(self.h));
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let px = [c[2], c[1], c[0], 0];
        let stride = self.stride();
        let all = self.pixels();
        for y in y0..y1 {
            let row = &mut all[y as usize * stride + x0 as usize * 4..y as usize * stride + x1 as usize * 4];
            for p in row.chunks_exact_mut(4) {
                p.copy_from_slice(&px);
            }
        }
    }

    /// `part` (inside the buffer) as it is in `from`, a buffer of the same size.
    pub fn copy_from(&mut self, from: &BackBuffer, part: Rect, workers: usize) {
        assert!(self.w == from.w && self.h == from.h, "buffers of one size");
        let (stride, n) = (self.stride(), part.w.max(0) as usize * 4);
        // SAFETY: the memory holds w * h * 4 bytes, and is another's than ours.
        let all = unsafe { std::slice::from_raw_parts(from.bits, from.stride() * from.h as usize) };
        let base = self.pixels().as_mut_ptr() as usize;
        in_rows(part.h.max(0) as usize, workers, &|y| {
            let at = (part.y as usize + y) * stride + part.x as usize * 4;
            let row = &all[at..at + n];
            // SAFETY: as much as was read, at the same place; each row is one task's only.
            unsafe { std::slice::from_raw_parts_mut((base + at) as *mut u8, n) }.copy_from_slice(row);
        });
    }

    /// The pixels of `r` (inside the buffer), rows packed (`r.w * 4` bytes each);
    /// none when there is no memory for them.
    pub fn copy_rect(&self, r: Rect) -> Vec<u8> {
        let (x0, y0) = (r.x.clamp(0, self.w), r.y.clamp(0, self.h));
        let (x1, y1) = ((r.x + r.w).clamp(x0, self.w), (r.y + r.h).clamp(y0, self.h));
        let (mut out, size) = (Vec::new(), r.w.max(0) as usize * r.h.max(0) as usize * 4);
        if out.try_reserve_exact(size).is_err() {
            return out;
        }
        out.resize(size, 0);
        let stride = self.stride();
        // SAFETY: the memory holds w * h * 4 bytes; only rows and columns inside it are read.
        let all = unsafe { std::slice::from_raw_parts(self.bits, stride * self.h as usize) };
        for y in y0..y1 {
            let src = &all[y as usize * stride + x0 as usize * 4..y as usize * stride + x1 as usize * 4];
            let at = ((y - r.y) * r.w + (x0 - r.x)) as usize * 4;
            out[at..at + src.len()].copy_from_slice(src);
        }
        out
    }
}

/// A back buffer's pixels where no library of the system draws into them:
/// plain memory, which comes zeroed at the first touch.
#[cfg(not(windows))]
struct Memory(*mut u8, std::alloc::Layout);

#[cfg(not(windows))]
impl Memory {
    fn new(w: i32, h: i32) -> Option<(Memory, *mut u8)> {
        let layout = std::alloc::Layout::array::<[u8; 4]>(w as usize * h as usize).ok()?.align_to(64).ok()?;
        // SAFETY: `BackBuffer::new` gives no size of 0.
        let bits = unsafe { std::alloc::alloc_zeroed(layout) };
        (!bits.is_null()).then_some((Memory(bits, layout), bits))
    }
}

#[cfg(not(windows))]
impl Drop for Memory {
    fn drop(&mut self) {
        // SAFETY: from `new`, with the layout it was made with.
        unsafe { std::alloc::dealloc(self.0, self.1) };
    }
}

/// The back buffer's side of GDI.
#[cfg(windows)]
mod gdi {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::Graphics::Gdi::{
        CreateDIBSection, DeleteObject, SetDIBitsToDevice, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
        HBITMAP, HDC, HGDIOBJ,
    };
    use windows::Win32::UI::WindowsAndMessaging::GetClientRect;

    use super::{BackBuffer, Rect};

    /// The DIB section with a back buffer's pixels.
    pub(super) struct Memory(HBITMAP);

    impl Memory {
        pub(super) fn new(w: i32, h: i32) -> Option<(Memory, *mut u8)> {
            let bmi = bitmap_info(w, h);
            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            // SAFETY: a valid BITMAPINFO; `bits` receives the section's memory.
            let bitmap = unsafe { CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) }.ok()?;
            let memory = Memory(bitmap);
            (!bits.is_null()).then_some((memory, bits.cast()))
        }
    }

    impl Drop for Memory {
        fn drop(&mut self) {
            // SAFETY: the bitmap is ours; a Painter (text.rs) borrows the buffer, so
            // it is never selected into a DC when the buffer goes.
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.0 .0));
            }
        }
    }

    impl BackBuffer {
        /// The DIB section, for GDI text drawing (`text::Painter` selects it
        /// into a memory DC of its own while it draws, and out again).
        pub fn bitmap(&self) -> HBITMAP {
            self.memory.0
        }

        /// Hand the rectangle `x0..x1` x `y0..y1` of the buffer to the window's
        /// DC at the same place.
        pub fn present(&self, hdc: HDC, x0: i32, y0: i32, x1: i32, y1: i32) {
            let (x0, x1) = (x0.max(0), x1.min(self.w));
            let (y0, y1) = (y0.max(0), y1.min(self.h));
            if y1 <= y0 || x1 <= x0 {
                return;
            }
            let n = y1 - y0;
            // The rows are described as a bitmap of their own (n rows, top-down,
            // starting at row y0): no scan-line arithmetic.
            let bmi = bitmap_info(self.w, n);
            // SAFETY: `bits` holds the whole w x h buffer; rows y0..y1 are inside it.
            unsafe {
                SetDIBitsToDevice(
                    hdc,
                    x0,
                    y0,
                    (x1 - x0) as u32,
                    n as u32,
                    x0,
                    0,
                    0,
                    n as u32,
                    self.bits.add(y0 as usize * self.stride()).cast(),
                    &bmi,
                    DIB_RGB_COLORS,
                );
            }
        }
    }

    /// Hand `pix` (BGRX, `r.w` x `r.h`, rows packed) to the window's DC at `r`.
    pub fn present_pixels(hdc: HDC, r: Rect, pix: &[u8]) {
        if r.w <= 0 || r.h <= 0 || pix.len() < r.w as usize * r.h as usize * 4 {
            return;
        }
        let bmi = bitmap_info(r.w, r.h);
        // SAFETY: `pix` holds r.w x r.h BGRX pixels, top-down.
        unsafe {
            SetDIBitsToDevice(hdc, r.x, r.y, r.w as u32, r.h as u32, 0, 0, 0, r.h as u32, pix.as_ptr().cast(), &bmi, DIB_RGB_COLORS);
        }
    }

    fn bitmap_info(w: i32, h: i32) -> BITMAPINFO {
        BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    /// The client size of a window.
    pub fn client_size(hwnd: HWND) -> (i32, i32) {
        let mut r = RECT::default();
        // SAFETY: a RECT to write into.
        unsafe {
            let _ = GetClientRect(hwnd, &mut r);
        }
        ((r.right - r.left).max(0), (r.bottom - r.top).max(0))
    }

    /// COLORREF (0x00BBGGRR) of an RGB colour.
    pub fn colorref(c: [u8; 3]) -> u32 {
        c[0] as u32 | (c[1] as u32) << 8 | (c[2] as u32) << 16
    }
}

/// Move the canvas's pixels by (`sx`, `sy`) device px inside the back buffer
/// (`out`, `stride` bytes a row): what was at (x, y) goes to (x + sx, y + sy).
/// What is uncovered is filled with the canvas colour. Rows are moved in the
/// order that never reads a row already written.
pub fn shift(out: &mut [u8], stride: usize, canvas: Rect, sx: i32, sy: i32) {
    let (cw, ch) = (canvas.w.max(0), canvas.h.max(0));
    if cw == 0 || ch == 0 {
        return;
    }
    let px = [CANVAS[2], CANVAS[1], CANVAS[0], 0];
    let fill = |row: &mut [u8]| {
        for p in row.chunks_exact_mut(4) {
            p.copy_from_slice(&px);
        }
    };
    let at = |x: i32, y: i32| (canvas.y + y) as usize * stride + (canvas.x + x) as usize * 4;
    if sx.abs() >= cw || sy.abs() >= ch {
        for y in 0..ch {
            fill(&mut out[at(0, y)..at(cw, y)]);
        }
        return;
    }
    // The columns kept: x in [dx0, dx1) comes from x - sx.
    let (dx0, dx1) = (sx.max(0), cw + sx.min(0));
    if sx == 0 && canvas.x == 0 && cw as usize * 4 == stride {
        // Whole rows: one move.
        let n = (ch - sy.abs()) as usize * stride;
        let (from, to) = if sy >= 0 { (at(0, 0), at(0, sy)) } else { (at(0, -sy), at(0, 0)) };
        out.copy_within(from..from + n, to);
    } else {
        let rows: Box<dyn Iterator<Item = i32>> = if sy > 0 { Box::new((sy..ch).rev()) } else { Box::new(0..ch + sy) };
        for y in rows {
            let from = at(dx0 - sx, y - sy);
            out.copy_within(from..from + (dx1 - dx0) as usize * 4, at(dx0, y));
        }
    }
    // The uncovered rows, then the uncovered columns of the moved rows.
    let (ry0, ry1) = if sy >= 0 { (0, sy) } else { (ch + sy, ch) };
    for y in ry0..ry1 {
        fill(&mut out[at(0, y)..at(cw, y)]);
    }
    if sx != 0 {
        let (cx0, cx1) = if sx > 0 { (0, sx) } else { (cw + sx, cw) };
        for y in (0..ch).filter(|y| !(ry0..ry1).contains(y)) {
            fill(&mut out[at(cx0, y)..at(cx1, y)]);
        }
    }
}

/// `shift` from one buffer into another of the same size, rows on the pool:
/// `dst` gets the whole of `src` with its canvas moved by (`sx`, `sy`) and
/// the uncovered parts in the canvas colour. Every destination row is
/// written by one task and nothing is written that is read, so unlike the
/// in-place move it runs on every worker.
pub fn shift_into(src: &[u8], dst: &mut [u8], stride: usize, canvas: Rect, sx: i32, sy: i32, workers: usize) {
    assert_eq!(src.len(), dst.len(), "buffers of one size");
    let rows_total = src.len() / stride.max(1);
    let (cw, ch) = (canvas.w.max(0), canvas.h.max(0));
    let px = [CANVAS[2], CANVAS[1], CANVAS[0], 0];
    let (cx0, cx1) = (canvas.x.max(0) as usize * 4, (canvas.x + cw).max(0) as usize * 4);
    let gone = sx.abs() >= cw || sy.abs() >= ch;
    let (dx0, dx1) = (sx.max(0), cw + sx.min(0));
    let base = dst.as_mut_ptr() as usize;
    in_rows(rows_total, workers, &|r| {
        // SAFETY: row r of `dst`, written by this task only.
        let out = unsafe { std::slice::from_raw_parts_mut((base + r * stride) as *mut u8, stride) };
        let inp = &src[r * stride..(r + 1) * stride];
        let y = r as i32 - canvas.y;
        if y < 0 || y >= ch {
            out.copy_from_slice(inp);
            return;
        }
        out[..cx0].copy_from_slice(&inp[..cx0]);
        out[cx1..].copy_from_slice(&inp[cx1..]);
        let from = y - sy;
        let fill = |o: &mut [u8]| {
            for p in o.chunks_exact_mut(4) {
                p.copy_from_slice(&px);
            }
        };
        if gone || from < 0 || from >= ch {
            fill(&mut out[cx0..cx1]);
            return;
        }
        let fr = &src[(canvas.y + from) as usize * stride..][..stride];
        let (a, b) = (cx0 + dx0 as usize * 4, cx0 + dx1 as usize * 4);
        // Destination x comes from x - sx.
        let at = (a as isize - sx as isize * 4) as usize;
        out[a..b].copy_from_slice(&fr[at..at + (b - a)]);
        fill(&mut out[cx0..a]);
        fill(&mut out[b..cx1]);
    });
}

/// Above 0: drawings have no helpers (`alone`).
static ALONE: AtomicUsize = AtomicUsize::new(0);

/// Until this is told `false` as often as `true`, whoever draws does it alone.
/// While something long keeps every CPU of a small PC busy, a helper gets one
/// only when that is interrupted, up to 33 ms later, and the drawing waits for
/// it: longer than it takes alone. (P6-V9: a file being saved.)
pub fn alone(on: bool) {
    match on {
        true => ALONE.fetch_add(1, Ordering::Relaxed),
        false => ALONE.fetch_sub(1, Ordering::Relaxed),
    };
}

/// How many have it so now.
#[cfg(test)]
pub fn is_alone() -> usize {
    ALONE.load(Ordering::Relaxed)
}

/// How many threads draw what is in so many pieces, of those there may be.
fn drawing(workers: usize, pieces: usize) -> usize {
    match ALONE.load(Ordering::Relaxed) {
        0 => workers.clamp(1, pieces.max(1)),
        _ => 1,
    }
}

/// `row(y)` for each y below `rows`, once, on up to `workers` threads.
pub fn in_rows(rows: usize, workers: usize, row: &(dyn Fn(usize) + Sync)) {
    let next = AtomicUsize::new(0);
    const ROWS: usize = 16;
    let chunks = rows.div_ceil(ROWS);
    let work = || loop {
        let c = next.fetch_add(1, Ordering::Relaxed);
        if c >= chunks {
            break;
        }
        (c * ROWS..((c + 1) * ROWS).min(rows)).for_each(row);
    };
    let workers = drawing(workers, chunks);
    if workers == 1 {
        work();
    } else {
        let lease = dfv_core::api::pool_for(workers - 1);
        // Helpers only on pool threads no other call holds (`Lease::free`):
        // one spawned beyond them waits for that call's tasks to end.
        let helpers = lease.free();
        lease.in_place_scope(|s| {
            for _ in 0..helpers {
                s.spawn(|_| work());
            }
            work();
        });
    }
}

// ------------------------------------------------------------------ resampling

/// The picture to draw from: `w` x `h` RGB8, rows `stride` apart, read
/// through `rows(y0, y1)` (None while those rows are still loading).
///
/// A halved source (`Source::halved`, PHASE4_DESIGN 4.3) is zoom level `k`
/// made on the fly from level 0: `rows` gives level-0 rows, and each run of
/// level-`k` rows a device row needs is halved `k` times from them as it is
/// drawn (dfv_core's `half_rgb8`, the arithmetic `bands.rs` builds the
/// stored levels with, so the pixels are the stored level's exactly). The
/// view then needs no stored level: none is built until it is wanted.
pub struct Source<'a> {
    pub w: u32,
    pub h: u32,
    pub stride: usize,
    pub rows: &'a (dyn Fn(u32, u32) -> Option<&'a [u8]> + Sync),
    /// Halvings from what `rows` gives to the level drawn (0: as given).
    halve: u32,
    /// Level rows a halved source makes at once beyond those asked for
    /// (`AHEAD`; `draw_from_level0` makes none for a view of a file).
    ahead: u32,
    /// Level 0's row stride (for a halved source).
    base_stride: usize,
    /// Above 100%, hard pixels instead of a smooth picture (`sharp`).
    sharp: bool,
}

impl<'a> Source<'a> {
    /// The rows as `rows` gives them.
    pub fn new(w: u32, h: u32, stride: usize, rows: &'a (dyn Fn(u32, u32) -> Option<&'a [u8]> + Sync)) -> Source<'a> {
        Source { w, h, stride, rows, halve: 0, ahead: AHEAD, base_stride: stride, sharp: false }
    }

    /// Level `k` of a `w` x `h` level 0 whose rows (`stride` apart) `rows`
    /// gives: `w >> k` x `h >> k`, made on the fly.
    pub fn halved(w: u32, h: u32, stride: usize, rows: &'a (dyn Fn(u32, u32) -> Option<&'a [u8]> + Sync), k: u32) -> Source<'a> {
        let (lw, lh) = (w >> k, h >> k);
        Source { w: lw, h: lh, stride: lw as usize * 3, rows, halve: k, ahead: AHEAD, base_stride: stride, sharp: false }
    }

    /// The same, above 100% with its pixels as squares if `sharp`; else it is smooth.
    pub fn sharp(self, sharp: bool) -> Source<'a> {
        Source { sharp, ..self }
    }
}

/// Level-0 bytes a drawing from a picture shown straight from its file's
/// mapping (`Frame::is_view`, PHASE4_DESIGN 6.1) keeps behind the rows its
/// workers are reading; a drawing that reads less in all keeps what it read.
pub const LEAN_BYTES: usize = 64 << 20;

/// Draw `todo`'s canvas rows of level `k` made from level 0 as it is drawn
/// (`Source::halved`; `v` is the view at level `k`), from `frame`, whose
/// rows `status` says are in: what `draw_canvas_with` does with such a
/// source, `sharp` as it is there.
///
/// For a frame that is a view of a file, a drawing that reads more than
/// `LEAN_BYTES` of level 0 lets go of the rows it has gone past as it goes
/// (`Frame::release_rows`), so a fitted look at a 2 GB picture never holds
/// it all: each task is one canvas row and reads no rows ahead (so the rows
/// in use are those of about one canvas row a worker, near the furthest
/// row read), what lies further back than those and `LEAN_BYTES` goes, and
/// at the end every row read goes (rows a slow worker read again behind the
/// line included). A smaller drawing (100 % and near it) keeps its rows, so
/// a pan does not fault them in again; they go once a drawing no longer
/// reads them (`Frame::keep_only`).
#[allow(clippy::too_many_arguments)]
pub fn draw_from_level0(
    frame: &dfv_engine::Frame,
    status: &dfv_engine::Status,
    k: u32,
    sharp: bool,
    v: &View,
    out: &mut [u8],
    out_stride: usize,
    canvas: Rect,
    cols: (usize, usize),
    todo: &[AtomicBool],
    drawn: &[AtomicBool],
    workers: usize,
    colour: Option<&Screen>,
) {
    use std::sync::atomic::AtomicU32;
    let (w, h) = (frame.width(), frame.height());
    let stride = w as usize * 3;
    let ch = canvas.h.max(0) as usize;
    if !frame.is_view() || ch == 0 {
        let rows = |y0: u32, y1: u32| frame.ready_rows(status, y0, y1);
        let src = Source::halved(w, h, stride, &rows, k).sharp(sharp);
        draw_canvas_with(&src, v, out, out_stride, canvas, cols, todo, drawn, workers, colour);
        return;
    }
    // Level-0 rows a canvas row covers: 1 / the level-0 zoom.
    let zoom0 = (v.zoom / (1u64 << k) as f64).max(1e-9);
    let per_row = (1.0 / zoom0).max(1.0);
    let rows_left = todo.iter().take(ch).filter(|t| t.load(Ordering::Relaxed)).count();
    let budget = (LEAN_BYTES / stride.max(1)).max(1) as f64;
    // The level-0 rows read (lo..hi).
    let (lo, hi) = (AtomicU32::new(u32::MAX), AtomicU32::new(0));
    if rows_left as f64 * per_row <= budget {
        let rows = |y0: u32, y1: u32| {
            let r = frame.ready_rows(status, y0, y1);
            if r.is_some() {
                lo.fetch_min(y0, Ordering::Relaxed);
                hi.fetch_max(y1, Ordering::Relaxed);
            }
            r
        };
        let src = Source::halved(w, h, stride, &rows, k).sharp(sharp);
        draw_canvas_with(&src, v, out, out_stride, canvas, cols, todo, drawn, workers, colour);
        let (a, b) = (lo.load(Ordering::Relaxed), hi.load(Ordering::Relaxed));
        if a < b {
            frame.keep_only(a, b);
        }
        return;
    }
    frame.keep_only(0, 0);
    // The rows in use: about two canvas rows' level-0 rows (a row and the
    // level row it shares with the next) a worker, behind the furthest read.
    let in_use = workers.max(1) as f64 * 2.0 * (per_row + (1u64 << k) as f64);
    let lag = (budget + in_use) as u32;
    let step = (budget / 4.0).max(1.0) as u32;
    let released = AtomicU32::new(0);
    let rows = |y0: u32, y1: u32| {
        let r = frame.ready_rows(status, y0, y1);
        if r.is_some() {
            lo.fetch_min(y0, Ordering::Relaxed);
            let front = hi.fetch_max(y1, Ordering::Relaxed).max(y1);
            let upto = front.saturating_sub(lag);
            let from = released.load(Ordering::Relaxed);
            if upto >= from.saturating_add(step)
                && released.compare_exchange(from, upto, Ordering::AcqRel, Ordering::Relaxed).is_ok()
            {
                frame.release_rows(from, upto);
            }
        }
        r
    };
    let src = Source { sharp, ahead: 0, ..Source::halved(w, h, stride, &rows, k) };
    draw_canvas_tasks(&src, v, out, out_stride, canvas, cols, todo, drawn, workers, colour, 1);
    let (a, b) = (lo.load(Ordering::Relaxed), hi.load(Ordering::Relaxed));
    if a < b {
        frame.release_rows(a, b);
    }
}

/// A worker's halved rows: level rows `lo..hi` in `buf` (packed), of the
/// columns the drawing reads (`Columns::from..to`), and a second buffer for the
/// halvings in between.
#[derive(Default)]
struct Halved {
    lo: u32,
    hi: u32,
    buf: Vec<u8>,
    tmp: Vec<u8>,
}

/// Level rows a halved source makes at once beyond those asked for, so that
/// the next device rows (which read the rows just below) find them made.
const AHEAD: u32 = 16;

/// Rows `y0..y1` of `src` from the column `cols.from` on, and their stride: for
/// a halved source made from level 0 into `scratch` (kept for the next call),
/// no more columns than `cols` reads and no rows below `below`.
fn fetch<'s>(src: &'s Source<'_>, cols: &Columns, below: u32, y0: u32, y1: u32, scratch: &'s mut Halved) -> Option<(&'s [u8], usize)> {
    let k = src.halve;
    if k == 0 {
        return Some(((src.rows)(y0, y1)?.get(cols.from as usize * 3..)?, src.stride));
    }
    let n = cols.to - cols.from;
    if !(scratch.lo <= y0 && y1 <= scratch.hi) {
        // Make y0..end, a few rows more when level 0 has them already.
        let end = y1.max(y0.saturating_add(src.ahead).min(below)).min(src.h);
        let (end, base) = match (src.rows)(y0 << k, end << k) {
            Some(b) => (end, b),
            None if end > y1 => (y1, (src.rows)(y0 << k, y1 << k)?),
            None => return None,
        };
        let base = base.get((cols.from as usize * 3) << k..)?;
        scratch.lo = y0;
        scratch.hi = y0;
        // Halve k times, from level 0 by way of tmp into buf: a few rows at a
        // time, so that tmp stays small enough to be had when the memory has
        // run out (P6-W5; the picture's whole width is 2 MB for 16 rows).
        let (all, s) = ((end - y0) as usize, n as usize * 3);
        let each = ((128 << 10) / (s << (2 * (k - 1))).max(1)).clamp(1, all);
        let between = (1..k).map(|j| (s * each) << (2 * (k - j))).sum();
        for (v, len) in [(&mut scratch.buf, s * all), (&mut scratch.tmp, between)] {
            v.try_reserve(len.saturating_sub(v.len())).ok()?;
            v.resize(len, 0);
        }
        for at in (0..all).step_by(each) {
            let (mut from, mut stride) = (base.get((at << k) * src.base_stride..)?, src.base_stride);
            let (mut tmp, mut buf) = (&mut scratch.tmp[..], &mut scratch.buf[at * s..]);
            for j in 1..=k {
                let (row, rows) = (s << (k - j), each.min(all - at) << (k - j));
                let left = if j == k { &mut buf } else { &mut tmp };
                let (to, rest) = std::mem::take(left).split_at_mut(row * rows);
                *left = rest;
                dfv_core::api::half_rgb8(from, stride, n << (k - j), rows as u32, to, row).ok()?;
                (from, stride) = (to, row);
            }
        }
        scratch.hi = end;
    }
    let s = n as usize * 3;
    Some((scratch.buf.get((y0 - scratch.lo) as usize * s..(y1 - scratch.lo) as usize * s)?, s))
}

/// Where a run of device pixels takes its source pixels from, for the box
/// filter: pixels `first..=last`, the first and last weighted (a whole pixel
/// is 1), divided by `area`.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Span {
    first: u32,
    last: u32,
    w_first: f32,
    w_last: f32,
    inv: f32,
}

/// The source interval of device pixel `i` along one axis: image coordinates
/// `[o + i / t, o + (i + 1) / t)` clipped to `[0, n)`; None when the pixel's
/// centre is outside the picture.
fn span(i: i64, o: f64, t: f64, n: u32) -> Option<Span> {
    let centre = o + (i as f64 + 0.5) / t;
    if !(centre >= 0.0 && centre < n as f64) {
        return None;
    }
    let a = (o + i as f64 / t).max(0.0);
    let b = (o + (i + 1) as f64 / t).min(n as f64);
    if b <= a {
        return None;
    }
    let first = (a.floor() as u32).min(n - 1);
    let last = ((b.ceil() as u32).max(first + 1) - 1).min(n - 1);
    let (w_first, w_last) = if first == last {
        ((b - a) as f32, 0.0)
    } else {
        ((first as f64 + 1.0 - a) as f32, (b - last as f64) as f32)
    };
    Some(Span { first, last, w_first, w_last, inv: (1.0 / (b - a)) as f32 })
}

/// The filter for a scale of `t` device px per source px.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filter {
    Box,
    /// Lanczos with three lobes (`weights`).
    Smooth,
    Nearest,
}

pub fn filter_for(t: f64, sharp: bool) -> Filter {
    if t < 1.0 {
        Filter::Box
    } else if sharp || !super::view::enlarged(t) {
        Filter::Nearest
    } else {
        Filter::Smooth
    }
}

/// The canvas rows to draw: device rows `y` of the canvas with `todo[y]`.
/// Fills `out` (the back buffer: `out_stride` bytes a row, the canvas at
/// `canvas`) from `src` for the view `v`, and gives back which rows it drew
/// (`drawn[y]`). Rows of the canvas outside the picture are filled with the
/// canvas colour; rows whose source is not loaded are left untouched.
/// Runs on the calling thread and up to `workers - 1` threads of dfv_core's
/// pool, in bands of rows.
#[allow(clippy::too_many_arguments)]
pub fn draw_canvas(
    src: &Source<'_>,
    v: &View,
    out: &mut [u8],
    out_stride: usize,
    canvas: Rect,
    cols: (usize, usize),
    todo: &[AtomicBool],
    drawn: &[AtomicBool],
    workers: usize,
) {
    draw_canvas_with(src, v, out, out_stride, canvas, cols, todo, drawn, workers, None);
}

/// `draw_canvas`, each drawn row's picture pixels then converted by
/// `colour` (screen colour, §11) on the same worker: after scaling, in
/// place, so no pixel moves; the canvas colour around the picture is left
/// as it is. (Above 100% a smooth picture's own pixels are converted before:
/// they are fewer.)
#[allow(clippy::too_many_arguments)]
pub fn draw_canvas_with(
    src: &Source<'_>,
    v: &View,
    out: &mut [u8],
    out_stride: usize,
    canvas: Rect,
    cols: (usize, usize),
    todo: &[AtomicBool],
    drawn: &[AtomicBool],
    workers: usize,
    colour: Option<&Screen>,
) {
    // (More of a smooth one: where one task ends and another begins, both make the
    // same source rows wide.)
    let rows = if filter_for(v.zoom, src.sharp) == Filter::Smooth { 64 } else { 8 };
    draw_canvas_tasks(src, v, out, out_stride, canvas, cols, todo, drawn, workers, colour, rows);
}

/// `draw_canvas_with`, with `rows_per_task` canvas rows a task.
#[allow(clippy::too_many_arguments)]
fn draw_canvas_tasks(
    src: &Source<'_>,
    v: &View,
    out: &mut [u8],
    out_stride: usize,
    canvas: Rect,
    cols: (usize, usize),
    todo: &[AtomicBool],
    drawn: &[AtomicBool],
    workers: usize,
    colour: Option<&Screen>,
    rows_per_task: usize) {
    let (cw, ch) = (canvas.w.max(0) as usize, canvas.h.max(0) as usize);
    let (x0, x1) = (cols.0.min(cw), cols.1.min(cw));
    if x1 <= x0 || ch == 0 || todo.len() < ch || drawn.len() < ch {
        return;
    }
    let t = v.zoom;
    // The image coordinate of the canvas's left / top edge.
    let (ox, oy) = v.to_image(0.0, 0.0, cw as f64, ch as f64);
    let n = x1 - x0;
    let filter = filter_for(t, src.sharp);
    // Hard pixels: a row is often the one above again.
    let hard = filter == Filter::Nearest && t > 1.0;
    let cols = Columns::new(filter, ox, t, x0, x1, src.w);
    // The source row below the last one that is read.
    let wanted = (0..ch).rev().filter(|&y| todo[y].load(Ordering::Relaxed));
    let below = wanted.filter_map(|y| made_of(filter, y as i64, oy, t, src.h)).map(|m| m.last + 1).next().unwrap_or(0);
    let base = out.as_mut_ptr() as usize;
    let len = out.len();
    let next = AtomicUsize::new(0);
    let rows_per_task = rows_per_task.max(1);
    let chunks = ch.div_ceil(rows_per_task);
    let work = || {
        let mut kept = Kept::default();
        loop {
        let c = next.fetch_add(1, Ordering::Relaxed);
        if c >= chunks {
            break;
        }
        for y in c * rows_per_task..((c + 1) * rows_per_task).min(ch) {
            if !todo[y].load(Ordering::Relaxed) {
                continue;
            }
            let start = (canvas.y as usize + y) * out_stride + (canvas.x as usize + x0) * 4;
            assert!(start + n * 4 <= len, "the canvas lies inside the back buffer");
            // SAFETY: each device row is written by one task only (chunks are
            // handed out once), inside the buffer (checked just above).
            let row = unsafe { std::slice::from_raw_parts_mut((base + start) as *mut u8, n * 4) };
            match draw_row(src, filter, &cols, below, oy, t, y, colour, row, &mut kept) {
                Row::Missing => continue,
                Row::Blank => {}
                Row::Picture => {
                    if let Some(c) = colour.filter(|_| filter != Filter::Smooth) {
                        c.bgrx(&mut row[cols.a * 4..cols.b * 4]);
                    }
                    if hard {
                        kept.above = Some((nearest(y as i64, oy, t, src.h), start));
                    }
                }
                Row::AsAbove => {
                    let above = kept.above.map_or(start, |a| a.1);
                    // SAFETY: a row of the buffer (`start` was checked) that this
                    // task's worker drew before this one, so it is another.
                    let above = unsafe { std::slice::from_raw_parts((base + above) as *const u8, n * 4) };
                    row.copy_from_slice(above);
                }
            }
            drawn[y].store(true, Ordering::Relaxed);
        }
        }
    };
    let workers = drawing(workers, chunks);
    if workers == 1 {
        work();
    } else {
        let lease = dfv_core::api::pool_for(workers - 1);
        // Helpers only on pool threads no other call holds (`Lease::free`):
        // one spawned beyond them waits for that call's tasks to end.
        let helpers = lease.free();
        lease.in_place_scope(|s| {
            for _ in 0..helpers {
                s.spawn(|_| work());
            }
            work();
        });
    }
}

/// The part of a `cw` x `ch` canvas whose pixels are made of those in `part`,
/// which is in level-0 pixels; `v` is the view at level `k`.
pub fn shows(v: &View, part: Rect, k: u32, (cw, ch): (i32, i32)) -> Rect {
    // (With smoothing on.)
    let reach = if filter_for(v.zoom, false) == Filter::Smooth { 3 } else { 0 };
    // (One device pixel more, for the rounding.)
    let along = |at: i32, len: i32, c: f64, n: i32| {
        let to_device = |p: i64| (p as f64 - c) * v.zoom + n as f64 / 2.0;
        let (a, b) = (at as i64 >> k, (at as i64 + len as i64 - 1 >> k) + 1);
        let a = (to_device(a - reach).floor() - 1.0).clamp(0.0, n as f64) as i32;
        (a, (to_device(b + reach).ceil() + 1.0).clamp(a as f64, n as f64) as i32)
    };
    let ((x0, x1), (y0, y1)) = (along(part.x, part.w, v.cx, cw), along(part.y, part.h, v.cy, ch));
    if part.w <= 0 || part.h <= 0 {
        return Rect::default();
    }
    Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 }
}

/// What device pixel (or row) `i` is made of along one axis: source pixels
/// `x..=last`. Up to three of them have the weights `w` (none beyond them; the
/// first and the last of more: `w[0]` and `w[2]`), and the sum is multiplied by `inv`.
#[derive(Clone, Copy)]
struct Made {
    x: u32,
    last: u32,
    w: [f32; 3],
    inv: f32,
}

#[inline(never)]
fn made_of(filter: Filter, i: i64, o: f64, t: f64, n: u32) -> Option<Made> {
    match filter {
        Filter::Nearest => nearest(i, o, t, n).map(|x| Made { x, last: x, w: [1.0, 0.0, 0.0], inv: 1.0 }),
        // (Its weights are `taps`'.)
        Filter::Smooth => between(i, o, t, n).map(|(x, _)| {
            let held = |x: i64| x.clamp(0, n as i64 - 1) as u32;
            Made { x: held(x - 2), last: held(x + 3), w: [0.0; 3], inv: 1.0 }
        }),
        Filter::Box => span(i, o, t, n).map(|s| {
            let w = match s.last - s.first {
                0 => [s.w_first, 0.0, 0.0],
                1 if t > MANY => [s.w_first, s.w_last, 0.0],
                _ => [s.w_first, 1.0, s.w_last],
            };
            Made { x: s.first, last: s.last, w, inv: s.inv }
        }),
    }
}

/// Up to this scale the box filter may take more than three pixels.
const MANY: f64 = 0.5 + 1e-9;

/// Per-column sampling, computed once per draw.
struct Columns {
    /// The columns (of those drawn, from 0) that the picture covers.
    a: usize,
    b: usize,
    /// The source's columns they read. `at` counts from the first.
    from: u32,
    to: u32,
    at: At,
    /// What the sum of `Three` is multiplied by.
    inv: Vec<f32>,
}

enum At {
    Smooth(Vec<Taps>),
    /// The box filter at more than half the level's size.
    Three(Vec<Few>),
    /// The box filter out of any number.
    Many(Vec<Made>),
    Nearest(Vec<u32>),
    /// One after the other (100%).
    Each,
}

/// Pixels side by side from `x` on, and how much of each. (Beyond the
/// picture's edge the last one again.)
struct Few {
    x: u32,
    w: [f32; 3],
}

impl Columns {
    /// Device columns `x0..x1` of the canvas.
    fn new(filter: Filter, ox: f64, t: f64, x0: usize, x1: usize, n: u32) -> Columns {
        // (Those that have one are side by side.)
        let (mut a, mut all) = (0, Vec::with_capacity(x1 - x0));
        for i in x0..x1 {
            match made_of(filter, i as i64, ox, t, n) {
                Some(m) => all.push(m),
                None if all.is_empty() => a += 1,
                None => break,
            }
        }
        let (from, to) = (all.first().map_or(0, |m| m.x), all.last().map_or(0, |m| m.last + 1));
        all.iter_mut().for_each(|m| (m.x, m.last) = (m.x - from, m.last - from));
        let inv = all.iter().map(|m| m.inv).collect();
        let b = a + all.len();
        let at = match filter {
            Filter::Box if t <= MANY => At::Many(all),
            Filter::Box => At::Three(all.iter().map(|m| Few { x: m.x, w: m.w }).collect()),
            Filter::Smooth => At::Smooth((a..b).filter_map(|i| taps((x0 + i) as i64, ox, t, n, from)).collect()),
            Filter::Nearest if all.iter().zip(0..).all(|(m, i)| m.x == i) => At::Each,
            Filter::Nearest => At::Nearest(all.iter().map(|m| m.x).collect()),
        };
        Columns { a, b, from, to, at, inv }
    }
}

/// Draw the canvas rows `todo` (whole rows) from a coarse look at the
/// picture (`dfv_engine::Coarse`, PHASE4_DESIGN 6.7) laid where the picture
/// is in the view `v` (level 0's), converted for the screen as the picture
/// is; `drawn[y]` set for each row drawn. The rows stay the picture's to
/// draw when theirs come in (the caller keeps them apart: `App::preview_rows`).
#[allow(clippy::too_many_arguments)]
pub fn draw_coarse(
    look: &dfv_engine::Coarse,
    v: &View,
    out: &mut [u8],
    out_stride: usize,
    canvas: Rect,
    todo: &[AtomicBool],
    drawn: &[AtomicBool],
    colour: Option<&Screen>,
) {
    let stride = look.width as usize * 3;
    let rgb = &look.rgb;
    let rows = move |y0: u32, y1: u32| rgb.get(y0 as usize * stride..y1 as usize * stride);
    let src = Source::new(look.width, look.height, stride, &rows);
    // A look's pixel is SCALE of the picture's each way.
    let s = dfv_engine::Coarse::SCALE as f64;
    let lv = View { zoom: v.zoom * s, cx: v.cx / s, cy: v.cy / s, fitted: false };
    let n = todo.iter().filter(|t| t.load(Ordering::Relaxed)).count();
    let cols = canvas.w.max(0) as usize;
    let workers = dfv_engine::work::draw_workers(n, cols, lv.zoom);
    draw_canvas_with(&src, &lv, out, out_stride, canvas, (0, cols), todo, drawn, workers, colour);
}

/// The canvas of `old` (its place, its view) as `now`, another place and view of the
/// same picture, has it, written into the canvas of `out`: each pixel from its four
/// neighbours, and the canvas's colour where the old one had nothing. It stands in for
/// what takes long to draw, for a moment. Gives the part of the canvas (from its own
/// corner) that the old one had.
pub fn stretch(old: (&mut BackBuffer, Rect, &View), out: &mut BackBuffer, now: (Rect, &View), workers: usize) -> Rect {
    let ((from, was, v0), (canvas, v)) = (old, now);
    let (stride0, stride) = (from.stride(), out.stride());
    let (was, canvas) = (inside(was, from), inside(canvas, out));
    let (w0, h0) = (was.w as usize, was.h as usize);
    // A pixel's two neighbours one way: the first, and the second's share of 256.
    let near = |at: i32, len: i32, c: f64, c0: f64, len0: usize| {
        let p = ((at as f64 + 0.5 - len as f64 / 2.0) / v.zoom + c - c0) * v0.zoom + len0 as f64 / 2.0 - 0.5;
        let first = p.clamp(0.0, len0.saturating_sub(2) as f64) as usize;
        let share = p - first as f64;
        ((-1.0..=2.0).contains(&share) && len0 > 1).then(|| (first, (share.clamp(0.0, 1.0) * 256.0).round() as u32))
    };
    let across: Vec<_> = (0..canvas.w).map(|x| near(x, canvas.w, v.cx, v0.cx, w0)).collect();
    let x0 = across.iter().position(|a| a.is_some()).unwrap_or(across.len());
    let across: Vec<(usize, u32)> = across.into_iter().flatten().collect();
    let down: Vec<_> = (0..canvas.h).map(|y| near(y, canvas.h, v.cy, v0.cy, h0).filter(|_| !across.is_empty())).collect();
    let empty = [CANVAS[2], CANVAS[1], CANVAS[0], 0];
    let pixels: &[u8] = from.pixels();
    let base = out.pixels().as_mut_ptr() as usize;
    in_rows(canvas.h as usize, workers, &|y| {
        let at = (canvas.y as usize + y) * stride + canvas.x as usize * 4;
        // SAFETY: this row's part of the canvas, which lies in the buffer (`inside`);
        // each row is one task's only.
        let row = unsafe { std::slice::from_raw_parts_mut((base + at) as *mut u8, canvas.w as usize * 4) };
        let (left, rest) = row.split_at_mut(if down[y].is_some() { x0 * 4 } else { 0 });
        let (to, right) = rest.split_at_mut(if down[y].is_some() { across.len() * 4 } else { 0 });
        for px in left.chunks_exact_mut(4).chain(right.chunks_exact_mut(4)) {
            px.copy_from_slice(&empty);
        }
        let Some((j, f)) = down[y] else { return };
        let line = |j: usize| &pixels[(was.y as usize + j) * stride0 + was.x as usize * 4..][..w0 * 4];
        let between: Vec<u8> = line(j).iter().zip(line(j + 1)).map(|(a, b)| ((*a as u32 * (256 - f) + *b as u32 * f + 128) >> 8) as u8).collect();
        for (to, &(i, f)) in to.chunks_exact_mut(4).zip(&across) {
            let two = u64::from_le_bytes(between[i * 4..i * 4 + 8].try_into().unwrap());
            // (Two of a pixel's four bytes at a time.)
            let mix = |shift: u32| {
                let (a, b) = ((two >> shift) as u32 & 0xff00ff, (two >> (shift + 32)) as u32 & 0xff00ff);
                ((a * (256 - f) + b * f + 0x800080) >> 8) & 0xff00ff
            };
            to.copy_from_slice(&(mix(0) | mix(8) << 8).to_le_bytes());
        }
    });
    let y0 = down.iter().position(|d| d.is_some()).unwrap_or(0);
    Rect { x: x0 as i32, y: y0 as i32, w: across.len() as i32, h: down.iter().flatten().count() as i32 }
}

/// `r` as far as it lies in `buf`.
fn inside(r: Rect, buf: &BackBuffer) -> Rect {
    let (x, y) = (r.x.clamp(0, buf.w), r.y.clamp(0, buf.h));
    Rect { x, y, w: (r.x + r.w).clamp(x, buf.w) - x, h: (r.y + r.h).clamp(y, buf.h) - y }
}

/// A canvas row not filled (`fill_rows`'s `from`).
pub const NOT_FILLED: u32 = u32::MAX;

/// Nearest-row fill (PHASE4_DESIGN 8.2): every canvas row `y` that is not
/// drawn (`drawn[y]` false: its picture rows are not in) and not covered
/// otherwise (`skip[y]`: the preview or a coarse look is there) is given the
/// pixels of the nearest drawn canvas row that lies wholly on the picture
/// (ties: the row above), as they are on the canvas (converted for the
/// screen already). `from[y]` says which row a filled row holds, so a row is
/// copied again only when a nearer one has come in; a row drawn since is
/// set back to `NOT_FILLED`. The picture's height `h` and the view `v` (level
/// 0's) tell which rows lie on it. Gives the rows copied.
///
/// Done on the canvas rather than in the picture's rows: a copy of one
/// device row each, nothing decoded or resampled again, and the same
/// stretched rows the harness's own check was shown (bench
/// `test_coarse_match.py`).
#[allow(clippy::too_many_arguments)]
pub fn fill_rows(
    out: &mut [u8],
    out_stride: usize,
    canvas: Rect,
    v: &View,
    h: u32,
    drawn: &[bool],
    skip: &[bool],
    from: &mut [u32],
) -> Vec<usize> {
    let (cw, ch) = (canvas.w.max(0) as usize, canvas.h.max(0) as usize);
    let n = ch.min(drawn.len()).min(from.len());
    let on_picture = |y: usize| {
        let (_, y0) = v.to_image(0.0, y as f64, cw as f64, ch as f64);
        let (_, y1) = v.to_image(0.0, y as f64 + 1.0, cw as f64, ch as f64);
        y0 >= 0.0 && y1 <= h as f64
    };
    let sources: Vec<usize> = (0..n).filter(|&y| drawn[y] && on_picture(y)).collect();
    let mut copied = Vec::new();
    let row_bytes = cw * 4;
    let at = |y: usize| (canvas.y as usize + y) * out_stride + canvas.x as usize * 4;
    for y in 0..n {
        if drawn[y] {
            from[y] = NOT_FILLED;
            continue;
        }
        if skip.get(y).copied().unwrap_or(false) || sources.is_empty() {
            continue;
        }
        let i = sources.partition_point(|&s| s < y);
        let above = i.checked_sub(1).map(|j| sources[j]);
        let below = sources.get(i).copied();
        let s = match (above, below) {
            (Some(a), Some(b)) => {
                if y - a <= b - y {
                    a
                } else {
                    b
                }
            }
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => continue,
        };
        if from[y] == s as u32 {
            continue;
        }
        let (src, dst) = (at(s), at(y));
        if src + row_bytes > out.len() || dst + row_bytes > out.len() {
            continue;
        }
        out.copy_within(src..src + row_bytes, dst);
        from[y] = s as u32;
        copied.push(y);
    }
    copied
}

/// The source pixel whose centre is before device pixel `i`'s (-1: none is), and how
/// far that is on the way to the next one's.
fn between(i: i64, o: f64, t: f64, n: u32) -> Option<(i64, f64)> {
    let centre = o + (i as f64 + 0.5) / t;
    if !(centre >= 0.0 && centre < n as f64) {
        return None;
    }
    let before = (centre - 0.5).floor();
    Some((before as i64, centre - 0.5 - before))
}

/// Source pixels side by side that a smooth picture's device pixel is made of, along
/// one axis.
const TAPS: usize = 6;

/// How much of each, of `ONE`. (16 bytes, which the processor takes at once.)
#[derive(Clone, Copy)]
#[repr(C)]
struct Taps {
    w: [i16; TAPS],
    /// The first one's place in a row that begins with `PAD` pixels before the source
    /// pixel `from`.
    x: u32,
}

/// Beyond its edge the picture's last pixel goes on, this far.
const PAD: usize = 3;
const ONE: i16 = 1 << 14;

fn taps(i: i64, o: f64, t: f64, n: u32, from: u32) -> Option<Taps> {
    between(i, o, t, n).map(|(x, f)| Taps { x: (x - 2 - from as i64 + PAD as i64) as u32, w: weights(f) })
}

/// How much of six pixels side by side is in a place `f` (0 to 1) after the third:
/// Lanczos' filter with three lobes, sinc(x) * sinc(x / 3) of the distance x, divided
/// by what the six are together. The user's choice of six filters, by looking at a
/// picture of their own (2027-01-02): it has the clearest edges. Beside a hard one it is
/// up to 12% of the step too light or too dark.
fn weights(f: f64) -> [i16; TAPS] {
    // (On a pixel, all but its own are 0.)
    if !(1e-7..=1.0 - 1e-7).contains(&f) {
        return if f < 0.5 { [0, 0, ONE, 0, 0, 0] } else { [0, 0, 0, ONE, 0, 0] };
    }
    // That is 3 / pi^2 * sin(pi x) * sin(pi x / 3) / x^2, and the distances are a whole
    // pixel apart: the first sine is the same for all six but for its sign, and goes
    // with the division. The second is that of six angles 60 degrees apart, so of the
    // sine and the cosine of one; from their series, to 1e-10. (The C library's take five
    // times as long, a fifth of a whole drawing's time, and differ from system to system.)
    let a = (f - 0.5) * std::f64::consts::FRAC_PI_3;
    let q = a * a;
    let sin = a * (1.0 + q * (-1.0 / 6.0 + q * (1.0 / 120.0 + q * (-1.0 / 5040.0 + q / 362_880.0))));
    let cos = 1.0 + q * (-0.5 + q * (1.0 / 24.0 + q * (-1.0 / 720.0 + q * (1.0 / 40_320.0 - q / 3_628_800.0))));
    let sin = sin * 1.732_050_807_568_877_2;
    let sines = [cos - sin, -2.0 * cos, cos + sin];
    let share: [f64; TAPS] = std::array::from_fn(|k| {
        let x = f + 2.0 - k as f64;
        sines[k % 3] / (x * x)
    });
    let one = ONE as f64 / share.iter().sum::<f64>();
    let mut w = share.map(|w| (w * one + 0.5f64.copysign(w)) as i32 as i16);
    // (Exactly `ONE` in all: one colour stays that colour.)
    w[if f < 0.5 { 2 } else { 3 }] += ONE - w.iter().sum::<i16>();
    w
}

/// Nudge for a device pixel's centre that falls exactly on an image pixel's
/// edge (zoom 3.375: every 27th device pixel): rounding in `cx` (pans add
/// `dx / zoom`) puts it a hair either side, so the moved canvas and a strip
/// drawn after it could take different pixels, a one-pixel jog in the hard
/// pixels. Nudged, it always takes the pixel to the right / below, as exact
/// arithmetic does. Far above the rounding (1e-11 px at 1e5 px), far below
/// anything visible.
const EDGE_NUDGE: f64 = 1e-7;

fn nearest(i: i64, o: f64, t: f64, n: u32) -> Option<u32> {
    let centre = o + (i as f64 + 0.5) / t + EDGE_NUDGE;
    if !(centre >= 0.0 && centre < n as f64) {
        return None;
    }
    Some((centre.floor() as u32).min(n - 1))
}

/// What `draw_row` did with a device row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Row {
    /// Its source rows are not loaded yet: left as it was.
    Missing,
    /// Above or below the picture: the canvas colour.
    Blank,
    /// Drawn from the picture (canvas colour left and right of it).
    Picture,
    /// The same as the row this worker drew last (`Kept::above`), which is to be
    /// copied, its colours converted already.
    AsAbove,
}

/// What a worker keeps from one device row to the next.
#[derive(Default)]
struct Kept {
    halved: Halved,
    /// Source rows brought to the columns drawn, source row `y` at `y % 3`: the
    /// device rows beside each other read the same ones.
    lines: [(Option<u32>, Vec<F4>); 3],
    /// A source row's pixels, before that; or (`At::Many`) the sums of the columns.
    row: Vec<F4>,
    /// The same of a smooth picture: source row `y` at `y % TAPS`.
    wide: [(Option<u32>, Vec<Px>); TAPS],
    near: Vec<Px>,
    bytes: Vec<[u8; 4]>,
    /// What the row drawn last shows (hard pixels), and where it is in the buffer.
    above: Option<(Option<u32>, usize)>,
}

impl Kept {
    /// Have source row `y` in `lines`: what `across` makes of its `n` pixels
    /// (`row`: from the first that is read) for `len` columns.
    fn line(&mut self, y: u32, row: &[u8], n: usize, len: usize, across: &dyn Fn(&[F4], &mut [F4])) {
        let (have, line) = &mut self.lines[y as usize % 3];
        if *have != Some(y) {
            *have = Some(y);
            self.row.resize(n + 2, F4::all(0.0));
            widen(row[..n * 3].as_chunks::<3>().0, &mut self.row);
            // (`Few`: side by side beyond the edge too.)
            self.row[n] = self.row[n - 1];
            line.resize(len, F4::all(0.0));
            across(&self.row, line);
        }
    }

    /// Have source row `y` in `wide`, its pixels (`row`: from the first that is read)
    /// converted by `colour`.
    fn smooth_line(&mut self, y: u32, row: &[[u8; 3]], xs: &[Taps], colour: Option<&Screen>) {
        let (have, line) = &mut self.wide[y as usize % TAPS];
        if *have == Some(y) {
            return;
        }
        *have = Some(y);
        let n = row.len();
        self.bytes.resize(n, [0; 4]);
        swapped(row, &mut self.bytes);
        if let Some(c) = colour {
            c.bgrx(self.bytes.as_flattened_mut());
        }
        self.near.resize(n + 2 * PAD, [0; 4]);
        raise(&self.bytes, &mut self.near[PAD..]);
        let (first, last) = (self.near[PAD], self.near[PAD + n - 1]);
        self.near[..PAD].fill(first);
        self.near[PAD + n..].fill(last);
        line.resize(xs.len(), [0; 4]);
        smooth::across(&self.near, xs, line);
    }
}

/// A pixel of a smooth picture on its way: blue, green, red and nothing, as whole
/// numbers with a part behind the point, 128 less than they are (so that they fit,
/// `part`).
type Px = [i16; 4];

/// A smooth picture's two steps, across a source row and down six of them. Each
/// product is `part`, which AVX2, SSSE3 and NEON have an instruction for: all ways
/// give the same to the last bit.
///
/// What is the most: a weight is 1 at most, and six of them without their signs are
/// 1.55 together (`weights`). So of 128 * 256 at first no more than 25 400 is left
/// across, and 19 700 down: neither a sum nor a part of one leaves 16 bits.
mod smooth {
    use super::{Px, Taps, TAPS};

    #[inline(always)]
    pub fn part(a: i16, w: i16) -> i16 {
        (((a as i32 * w as i32 >> 14) + 1) >> 1) as i16
    }

    /// Source pixels (times 256, `row`) brought to the columns `xs` (times 128).
    pub fn across(row: &[Px], xs: &[Taps], to: &mut [Px]) {
        #[cfg(target_arch = "aarch64")]
        let done = neon::across(row, xs, to);
        #[cfg(not(target_arch = "aarch64"))]
        let mut done = 0;
        #[cfg(target_arch = "x86_64")]
        if is_x86_feature_detected!("avx2") {
            // SAFETY: the processor has it.
            done = unsafe { avx2::across(row, xs, to) };
        } else if is_x86_feature_detected!("ssse3") {
            // SAFETY: the processor has it.
            done = unsafe { ssse3::across(row, xs, to) };
        }
        plain_across(row, &xs[done..], &mut to[done..]);
    }

    /// Six such rows, each with its weight, as a device row.
    pub fn down(lines: [&[Px]; TAPS], w: [i16; TAPS], out: &mut [[u8; 4]]) {
        #[cfg(target_arch = "aarch64")]
        let done = neon::down(lines, w, out);
        #[cfg(not(target_arch = "aarch64"))]
        let mut done = 0;
        #[cfg(target_arch = "x86_64")]
        if is_x86_feature_detected!("avx2") {
            // SAFETY: the processor has it.
            done = unsafe { avx2::down(lines, w, out) };
        } else if is_x86_feature_detected!("ssse3") {
            // SAFETY: the processor has it.
            done = unsafe { ssse3::down(lines, w, out) };
        }
        plain_down(lines.map(|l| &l[done..]), w, &mut out[done..]);
    }

    pub fn plain_across(row: &[Px], xs: &[Taps], to: &mut [Px]) {
        for (to, c) in to.iter_mut().zip(xs) {
            let at: &[Px; TAPS] = row[c.x as usize..].first_chunk().unwrap();
            *to = std::array::from_fn(|i| (0..TAPS).map(|k| part(at[k][i], c.w[k])).sum());
        }
    }

    pub fn plain_down(lines: [&[Px]; TAPS], w: [i16; TAPS], out: &mut [[u8; 4]]) {
        let n = out.len();
        let lines = lines.map(|l| &l[..n]);
        for (i, o) in out.iter_mut().enumerate() {
            *o = std::array::from_fn(|c| {
                let sum: i16 = (0..TAPS).map(|k| part(lines[k][i][c], w[k])).sum();
                (((sum + 32) >> 6) + 128).clamp(0, 255) as u8
            });
        }
    }

    /// Where in `Taps` the weights of its pixels are, two pixels after the other, each
    /// for a pixel's four numbers.
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    const EACH: [[u8; 16]; 3] = {
        let (mut all, mut i) = ([[0; 16]; 3], 0);
        while i < 48 {
            all[i / 16][i % 16] = (i / 8 * 2 + i % 2) as u8;
            i += 1;
        }
        all
    };

    /// Each gives how many pixels it has done.
    #[cfg(target_arch = "x86_64")]
    mod avx2 {
        use std::arch::x86_64::*;

        use super::{Px, Taps, EACH, TAPS};

        #[target_feature(enable = "avx2")]
        pub fn across(row: &[Px], xs: &[Taps], to: &mut [Px]) -> usize {
            // SAFETY: 32 and 16 of the 48 bytes.
            let (four, two) = unsafe { (_mm256_loadu_si256(EACH.as_ptr().cast()), _mm256_broadcastsi128_si256(_mm_loadu_si128(EACH[2].as_ptr().cast()))) };
            let (twos, two_xs) = (to.as_chunks_mut::<2>().0, xs.as_chunks::<2>().0);
            for (to, [a, b]) in twos.iter_mut().zip(two_xs) {
                let of = |c: &Taps| -> &[Px; TAPS] { row[c.x as usize..].first_chunk().unwrap() };
                let (pa, pb) = (of(a), of(b));
                // SAFETY: a `Taps` is 16 bytes, six pixels of four numbers are 48.
                let (wa, wb, a4, b4, a2, b2) = unsafe {
                    (
                        _mm_loadu_si128(std::ptr::from_ref(a).cast()),
                        _mm_loadu_si128(std::ptr::from_ref(b).cast()),
                        _mm256_loadu_si256(pa.as_ptr().cast()),
                        _mm256_loadu_si256(pb.as_ptr().cast()),
                        _mm_loadu_si128(pa[4..].as_ptr().cast()),
                        _mm_loadu_si128(pb[4..].as_ptr().cast()),
                    )
                };
                // The first four of each, then the last two of both.
                let a4 = _mm256_mulhrs_epi16(a4, _mm256_shuffle_epi8(_mm256_broadcastsi128_si256(wa), four));
                let b4 = _mm256_mulhrs_epi16(b4, _mm256_shuffle_epi8(_mm256_broadcastsi128_si256(wb), four));
                let both = |a, b| _mm256_inserti128_si256::<1>(_mm256_castsi128_si256(a), b);
                let last = _mm256_mulhrs_epi16(both(a2, b2), _mm256_shuffle_epi8(both(wa, wb), two));
                let sum = _mm256_add_epi16(_mm256_unpacklo_epi64(a4, b4), _mm256_unpackhi_epi64(a4, b4));
                let sum = _mm256_add_epi16(sum, _mm256_permute4x64_epi64::<0b11_01_10_00>(last));
                let sum = _mm_add_epi16(_mm256_castsi256_si128(sum), _mm256_extracti128_si256::<1>(sum));
                // SAFETY: two pixels of four numbers.
                unsafe { _mm_storeu_si128(to.as_mut_ptr().cast(), sum) };
            }
            to.len().min(xs.len()) / 2 * 2
        }

        #[target_feature(enable = "avx2")]
        pub fn down(lines: [&[Px]; TAPS], w: [i16; TAPS], out: &mut [[u8; 4]]) -> usize {
            let n = lines.iter().fold(out.len(), |n, l| n.min(l.len())) / 8 * 8;
            let w = w.map(|w| _mm256_set1_epi16(w));
            let (half, middle) = (_mm256_set1_epi16(32), _mm256_set1_epi8(-128));
            for (i, o) in out.as_chunks_mut::<8>().0[..n / 8].iter_mut().enumerate() {
                let four = |at: usize| {
                    // SAFETY: four pixels of four numbers; `at + 4` is `n` at most, and
                    // each line has as many.
                    let of = |k: usize| _mm256_mulhrs_epi16(unsafe { _mm256_loadu_si256(lines[k].as_ptr().add(at).cast()) }, w[k]);
                    let (a, b, c) = (_mm256_add_epi16(of(0), of(1)), _mm256_add_epi16(of(2), of(3)), _mm256_add_epi16(of(4), of(5)));
                    _mm256_srai_epi16::<6>(_mm256_add_epi16(_mm256_add_epi16(a, b), _mm256_add_epi16(c, half)))
                };
                let v = _mm256_packs_epi16(four(i * 8), four(i * 8 + 4));
                let v = _mm256_xor_si256(_mm256_permute4x64_epi64::<0b11_01_10_00>(v), middle);
                // SAFETY: eight pixels of four bytes.
                unsafe { _mm256_storeu_si256(o.as_mut_ptr().cast(), v) };
            }
            n
        }
    }

    /// The small processors without AVX2.
    #[cfg(target_arch = "x86_64")]
    mod ssse3 {
        use std::arch::x86_64::*;

        use super::{Px, Taps, EACH, TAPS};

        #[target_feature(enable = "ssse3")]
        pub fn across(row: &[Px], xs: &[Taps], to: &mut [Px]) -> usize {
            // SAFETY: 16 bytes each.
            let each = EACH.map(|e| unsafe { _mm_loadu_si128(e.as_ptr().cast()) });
            for (to, c) in to.iter_mut().zip(xs) {
                let at: &[Px; TAPS] = row[c.x as usize..].first_chunk().unwrap();
                // SAFETY: a `Taps` is 16 bytes.
                let w = unsafe { _mm_loadu_si128(std::ptr::from_ref(c).cast()) };
                // SAFETY: two of the six pixels.
                let two = |k: usize| _mm_mulhrs_epi16(unsafe { _mm_loadu_si128(at[k * 2..k * 2 + 2].as_ptr().cast()) }, _mm_shuffle_epi8(w, each[k]));
                let sum = _mm_add_epi16(_mm_add_epi16(two(0), two(1)), two(2));
                // SAFETY: a pixel of four numbers.
                unsafe { _mm_storel_epi64(to.as_mut_ptr().cast(), _mm_add_epi16(sum, _mm_srli_si128::<8>(sum))) };
            }
            to.len().min(xs.len())
        }

        #[target_feature(enable = "ssse3")]
        pub fn down(lines: [&[Px]; TAPS], w: [i16; TAPS], out: &mut [[u8; 4]]) -> usize {
            let n = lines.iter().fold(out.len(), |n, l| n.min(l.len())) / 4 * 4;
            let w = w.map(|w| _mm_set1_epi16(w));
            let (half, middle) = (_mm_set1_epi16(32), _mm_set1_epi8(-128));
            for (i, o) in out.as_chunks_mut::<4>().0[..n / 4].iter_mut().enumerate() {
                let two = |at: usize| {
                    // SAFETY: two pixels of four numbers; `at + 2` is `n` at most, and each
                    // line has as many.
                    let of = |k: usize| _mm_mulhrs_epi16(unsafe { _mm_loadu_si128(lines[k].as_ptr().add(at).cast()) }, w[k]);
                    let (a, b, c) = (_mm_add_epi16(of(0), of(1)), _mm_add_epi16(of(2), of(3)), _mm_add_epi16(of(4), of(5)));
                    _mm_srai_epi16::<6>(_mm_add_epi16(_mm_add_epi16(a, b), _mm_add_epi16(c, half)))
                };
                let v = _mm_xor_si128(_mm_packs_epi16(two(i * 4), two(i * 4 + 2)), middle);
                // SAFETY: four pixels of four bytes.
                unsafe { _mm_storeu_si128(o.as_mut_ptr().cast(), v) };
            }
            n
        }
    }

    #[cfg(target_arch = "aarch64")]
    mod neon {
        use std::arch::aarch64::*;

        use super::{Px, Taps, EACH, TAPS};

        // (Every 64-bit Arm has NEON.)
        pub fn across(row: &[Px], xs: &[Taps], to: &mut [Px]) -> usize {
            // SAFETY: 16 bytes each.
            let each = EACH.map(|e| unsafe { vld1q_u8(e.as_ptr()) });
            for (to, c) in to.iter_mut().zip(xs) {
                let at: &[Px; TAPS] = row[c.x as usize..].first_chunk().unwrap();
                // SAFETY: a `Taps` is 16 bytes; two of the six pixels at a time, and a pixel
                // of four numbers.
                unsafe {
                    let w = vld1q_u8(std::ptr::from_ref(c).cast());
                    let two = |k: usize| vqrdmulhq_s16(vld1q_s16(at[k * 2..k * 2 + 2].as_ptr().cast()), vreinterpretq_s16_u8(vqtbl1q_u8(w, each[k])));
                    let sum = vaddq_s16(vaddq_s16(two(0), two(1)), two(2));
                    vst1_s16(to.as_mut_ptr(), vadd_s16(vget_low_s16(sum), vget_high_s16(sum)));
                }
            }
            to.len().min(xs.len())
        }

        pub fn down(lines: [&[Px]; TAPS], w: [i16; TAPS], out: &mut [[u8; 4]]) -> usize {
            let n = lines.iter().fold(out.len(), |n, l| n.min(l.len())) / 4 * 4;
            for (i, o) in out.as_chunks_mut::<4>().0[..n / 4].iter_mut().enumerate() {
                // SAFETY: two pixels of four numbers at a time; `at + 2` is `n` at most, and
                // each line has as many. And four pixels of four bytes.
                unsafe {
                    let two = |at: usize| {
                        let of = |k: usize| vqrdmulhq_n_s16(vld1q_s16(lines[k].as_ptr().add(at).cast()), w[k]);
                        let (a, b, c) = (vaddq_s16(of(0), of(1)), vaddq_s16(of(2), of(3)), vaddq_s16(of(4), of(5)));
                        vqrshrn_n_s16::<6>(vaddq_s16(vaddq_s16(a, b), c))
                    };
                    let v = vreinterpretq_u8_s8(vcombine_s8(two(i * 4), two(i * 4 + 2)));
                    vst1q_u8(o.as_mut_ptr().cast(), veorq_u8(v, vdupq_n_u8(128)));
                }
            }
            n
        }
    }

    #[cfg(test)]
    pub fn ways() -> Vec<(&'static str, Across, Down)> {
        let mut all: Vec<(&'static str, Across, Down)> = Vec::new();
        #[cfg(target_arch = "x86_64")]
        {
            // SAFETY: the processor has it.
            if is_x86_feature_detected!("avx2") {
                all.push(("AVX2", |r, x, t| unsafe { avx2::across(r, x, t) }, |l, w, o| unsafe { avx2::down(l, w, o) }));
            }
            if is_x86_feature_detected!("ssse3") {
                all.push(("SSSE3", |r, x, t| unsafe { ssse3::across(r, x, t) }, |l, w, o| unsafe { ssse3::down(l, w, o) }));
            }
        }
        #[cfg(target_arch = "aarch64")]
        all.push(("NEON", neon::across, neon::down));
        all
    }
    #[cfg(test)]
    type Across = fn(&[Px], &[Taps], &mut [Px]) -> usize;
    #[cfg(test)]
    type Down = fn([&[Px]; TAPS], [i16; TAPS], &mut [[u8; 4]]) -> usize;
}

/// These loops are compiled twice, the second time for AVX2: the compiler makes
/// the plain ones five times faster with it, the others by a tenth.
macro_rules! with_avx2 {
    ($($(#[$about:meta])* $vis:vis fn $name:ident($($arg:ident: $t:ty),*) $body:block)*) => {$(
        $(#[$about])*
        $vis fn $name($($arg: $t),*) {
            #[inline(always)]
            fn plain($($arg: $t),*) $body
            #[cfg(target_arch = "x86_64")]
            #[target_feature(enable = "avx2")]
            fn avx2($($arg: $t),*) {
                plain($($arg),*)
            }
            #[cfg(target_arch = "x86_64")]
            if is_x86_feature_detected!("avx2") {
                // SAFETY: the processor has it.
                return unsafe { avx2($($arg),*) };
            }
            plain($($arg),*)
        }
    )*};
}

with_avx2! {
    /// RGBA without its opacities.
    pub fn opaque(from: &[[u8; 4]], to: &mut [[u8; 3]]) {
        to.iter_mut().zip(from).for_each(|(t, p)| *t = [p[0], p[1], p[2]]);
    }

    /// RGB as BGRX.
    fn swapped(from: &[[u8; 3]], to: &mut [[u8; 4]]) {
        to.iter_mut().zip(from).for_each(|(t, p)| *t = bgrx(*p));
    }

    /// A smooth picture's source pixels as `Px`, times 256.
    fn raise(from: &[[u8; 4]], to: &mut [Px]) {
        to.as_flattened_mut().iter_mut().zip(from.as_flattened()).for_each(|(t, v)| *t = raised(*v));
    }

    /// Each column's share of a row.
    fn across(row: &[F4], xs: &[Few], to: &mut [F4]) {
        for (t, c) in to.iter_mut().zip(xs) {
            let at: &[F4; 3] = row[c.x as usize..].first_chunk().unwrap();
            let px = |i: usize| at[i].times(F4::all(c.w[i]));
            *t = px(0).plus(px(1).plus(px(2)));
        }
    }
}

#[inline(always)]
fn raised(v: u8) -> i16 {
    (v as i16 - 128) << 8
}

/// RGB as numbers.
fn widen(from: &[[u8; 3]], to: &mut [F4]) {
    /// Four at a time; how many it has done.
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    fn fours(from: &[[u8; 3]], to: &mut [F4]) -> usize {
        use std::arch::x86_64::*;
        let apart = _mm_setr_epi8(0, 1, 2, -1, 3, 4, 5, -1, 6, 7, 8, -1, 9, 10, 11, -1);
        let mut n = 0;
        // (16 bytes are read for 12.)
        for (to, from) in to.as_chunks_mut::<4>().0.iter_mut().zip(from.windows(6).step_by(4)) {
            // SAFETY: 16 of 18 bytes; four pixels of four numbers each.
            unsafe {
                let v = _mm_shuffle_epi8(_mm_loadu_si128(from.as_ptr().cast()), apart);
                let two = |v| _mm256_cvtepi32_ps(_mm256_cvtepu8_epi32(v));
                _mm256_storeu_ps(to.as_mut_ptr().cast(), two(v));
                _mm256_storeu_ps(to[2..].as_mut_ptr().cast(), two(_mm_srli_si128::<8>(v)));
            }
            n += 4;
        }
        n
    }
    #[cfg(target_arch = "x86_64")]
    // SAFETY: the processor has it.
    let n = if is_x86_feature_detected!("avx2") { unsafe { fours(from, to) } } else { 0 };
    #[cfg(not(target_arch = "x86_64"))]
    let n = 0;
    for (t, p) in to[n..].iter_mut().zip(&from[n..]) {
        *t = F4::of(u32::from_le_bytes(with_0(*p)));
    }
}

fn with_0(p: [u8; 3]) -> [u8; 4] {
    [p[0], p[1], p[2], 0]
}

/// `out` from three rows (`lines`), each with its weight `w`: the sum is
/// multiplied by `by` and by the column's `inv`.
fn mix(lines: [&[F4]; 3], w: [f32; 3], inv: &[f32], by: f32, out: &mut [[u8; 4]]) {
    let mut i = 0;
    #[cfg(target_arch = "x86_64")]
    if is_x86_feature_detected!("avx2") {
        // SAFETY: the processor has it.
        i = unsafe { mix_eights(lines, w, inv, by, out) };
    }
    let n = out.len();
    let (inv, a, b, c) = (&inv[..n], &lines[0][..n], &lines[1][..n], &lines[2][..n]);
    let [wa, wb, wc] = w.map(F4::all);
    let px = |i: usize| {
        let sum = a[i].times(wa).plus(b[i].times(wb)).plus(c[i].times(wc));
        sum.times(F4::all(inv[i] * by)).plus(F4::all(0.5))
    };
    // (Four at once: to pack one takes as long.)
    while i + 4 <= n {
        out[i..i + 4].copy_from_slice(&F4::bgrx([px(i), px(i + 1), px(i + 2), px(i + 3)]));
        i += 4;
    }
    for i in i..n {
        out[i] = F4::bgrx([px(i); 4])[0];
    }
}

/// `mix`, eight pixels at a time; how many it has done. (It takes 40% of the time.)
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
fn mix_eights(lines: [&[F4]; 3], w: [f32; 3], inv: &[f32], by: f32, out: &mut [[u8; 4]]) -> usize {
    use std::arch::x86_64::*;
    let [a, b, c] = lines.map(|l| l.as_chunks::<8>().0);
    let (wa, wb, wc) = (_mm256_set1_ps(w[0]), _mm256_set1_ps(w[1]), _mm256_set1_ps(w[2]));
    let (by, half) = (_mm256_set1_ps(by), _mm256_set1_ps(0.5));
    let turn = _mm256_broadcastsi128_si256(_mm_setr_epi8(2, 1, 0, -1, 6, 5, 4, -1, 10, 9, 8, -1, 14, 13, 12, -1));
    let outs = out.as_chunks_mut::<8>().0;
    let n = outs.len() * 8;
    for ((((o, a), b), c), inv) in outs.iter_mut().zip(a).zip(b).zip(c).zip(inv.as_chunks::<8>().0) {
        // SAFETY: eight numbers.
        let inv = _mm256_mul_ps(unsafe { _mm256_loadu_ps(inv.as_ptr()) }, by);
        // Pixels `i` and `i + 1`.
        let two = |i: usize| {
            // SAFETY: two of the eight pixels, of four numbers each.
            let of = |l: &[F4; 8]| unsafe { _mm256_loadu_ps(l[i..i + 2].as_ptr().cast()) };
            let sum = _mm256_add_ps(_mm256_mul_ps(of(a), wa), _mm256_mul_ps(of(b), wb));
            let sum = _mm256_add_ps(sum, _mm256_mul_ps(of(c), wc));
            let (l, r) = (i as i32, i as i32 + 1);
            let inv = _mm256_permutevar8x32_ps(inv, _mm256_setr_epi32(l, l, l, l, r, r, r, r));
            _mm256_cvttps_epi32(_mm256_add_ps(_mm256_mul_ps(sum, inv), half))
        };
        // (Each half packed for itself: 0, 2, 4, 6 and 1, 3, 5, 7.)
        let v = _mm256_packus_epi16(_mm256_packs_epi32(two(0), two(2)), _mm256_packs_epi32(two(4), two(6)));
        let v = _mm256_permutevar8x32_epi32(_mm256_shuffle_epi8(v, turn), _mm256_setr_epi32(0, 4, 1, 5, 2, 6, 3, 7));
        // SAFETY: eight pixels of four bytes.
        unsafe { _mm256_storeu_si256(o.as_mut_ptr().cast(), v) };
    }
    n
}

/// Four numbers worked on at once/// Four numbers worked on at once: a pixel's three. SSE2 is there on every
/// x86-64; elsewhere the compiler finds the like (NEON).
#[cfg(target_arch = "x86_64")]
#[derive(Clone, Copy)]
struct F4(std::arch::x86_64::__m128);

// SAFETY (all of it): SSE2, which every x86-64 has; no pointers.
#[cfg(target_arch = "x86_64")]
impl F4 {
    /// The bytes of `v`, the lowest first.
    #[inline(always)]
    fn of(v: u32) -> F4 {
        use std::arch::x86_64::*;
        unsafe {
            let z = _mm_setzero_si128();
            F4(_mm_cvtepi32_ps(_mm_unpacklo_epi16(_mm_unpacklo_epi8(_mm_cvtsi32_si128(v as i32), z), z)))
        }
    }

    #[inline(always)]
    fn all(v: f32) -> F4 {
        F4(unsafe { std::arch::x86_64::_mm_set1_ps(v) })
    }

    #[inline(always)]
    fn plus(self, o: F4) -> F4 {
        F4(unsafe { std::arch::x86_64::_mm_add_ps(self.0, o.0) })
    }

    #[inline(always)]
    fn times(self, k: F4) -> F4 {
        F4(unsafe { std::arch::x86_64::_mm_mul_ps(self.0, k.0) })
    }

    /// Four pixels' red, green and blue, none below 0, as BGRX: cut to whole
    /// numbers, at most 255.
    #[inline(always)]
    fn bgrx(px: [F4; 4]) -> [[u8; 4]; 4] {
        use std::arch::x86_64::*;
        unsafe {
            let two = |a: F4, b: F4| {
                let v = _mm_packs_epi32(_mm_cvttps_epi32(a.0), _mm_cvttps_epi32(b.0));
                _mm_shufflehi_epi16::<0b11_00_01_10>(_mm_shufflelo_epi16::<0b11_00_01_10>(v))
            };
            let v = _mm_packus_epi16(two(px[0], px[1]), two(px[2], px[3]));
            std::mem::transmute(_mm_and_si128(v, _mm_set1_epi32(0xFF_FFFF)))
        }
    }
}

#[cfg(not(target_arch = "x86_64"))]
#[derive(Clone, Copy)]
struct F4([f32; 4]);

#[cfg(not(target_arch = "x86_64"))]
impl F4 {
    #[inline(always)]
    fn of(v: u32) -> F4 {
        F4(v.to_le_bytes().map(|b| b as f32))
    }

    #[inline(always)]
    fn all(v: f32) -> F4 {
        F4([v; 4])
    }

    #[inline(always)]
    fn plus(self, o: F4) -> F4 {
        F4(std::array::from_fn(|i| self.0[i] + o.0[i]))
    }

    #[inline(always)]
    fn times(self, k: F4) -> F4 {
        F4(std::array::from_fn(|i| self.0[i] * k.0[i]))
    }

    #[inline(always)]
    fn bgrx(px: [F4; 4]) -> [[u8; 4]; 4] {
        px.map(|p| [p.0[2] as u8, p.0[1] as u8, p.0[0] as u8, 0])
    }
}

/// RGB as BGRX.
fn bgrx(p: [u8; 3]) -> [u8; 4] {
    [p[2], p[1], p[0], 0]
}

/// One device row. (Its colours are the picture's own, a smooth one's `colour`'s.)
#[allow(clippy::too_many_arguments)]
fn draw_row(src: &Source<'_>, filter: Filter, cols: &Columns, below: u32, oy: f64, t: f64, y: usize, colour: Option<&Screen>, row: &mut [u8], kept: &mut Kept) -> Row {
    let Some(of) = made_of(filter, y as i64, oy, t, src.h).filter(|_| cols.a < cols.b) else {
        blank(row);
        return Row::Blank;
    };
    if filter == Filter::Nearest && kept.above.is_some_and(|a| a.0 == Some(of.x)) {
        return Row::AsAbove;
    }
    // (`halved` apart from the rest, which is written while its rows are read.)
    let mut halved = std::mem::take(&mut kept.halved);
    let drawn = match fetch(src, cols, below, of.x, of.last + 1, &mut halved) {
        Some((rows, stride)) => {
            blank(&mut row[..cols.a * 4]);
            blank(&mut row[cols.b * 4..]);
            let out = &mut row[cols.a * 4..cols.b * 4];
            match (&cols.at, between(y as i64, oy, t, src.h)) {
                (At::Smooth(xs), Some((before, f))) => {
                    let n = (cols.to - cols.from) as usize;
                    let ys = [-2, -1, 0, 1, 2, 3].map(|i| (before + i).clamp(0, src.h as i64 - 1) as u32);
                    for y in ys {
                        kept.smooth_line(y, rows[(y - of.x) as usize * stride..][..n * 3].as_chunks::<3>().0, xs, colour);
                    }
                    smooth::down(ys.map(|y| &kept.wide[y as usize % TAPS].1[..]), weights(f), out.as_chunks_mut::<4>().0);
                }
                _ => draw_pixels(cols, of, src.h, (rows, stride), out, kept),
            }
            Row::Picture
        }
        None => Row::Missing,
    };
    kept.halved = halved;
    drawn
}

/// The canvas colour.
fn blank(row: &mut [u8]) {
    row.as_chunks_mut::<4>().0.fill([CANVAS[2], CANVAS[1], CANVAS[0], 0]);
}

/// The part of a device row that the picture covers, made of the source rows
/// `of` (`rows`: from the column `cols.from` on, `stride` apart).
fn draw_pixels(cols: &Columns, of: Made, h: u32, (rows, stride): (&[u8], usize), out: &mut [u8], kept: &mut Kept) {
    let n = (cols.to - cols.from) as usize;
    let out = out.as_chunks_mut::<4>().0;
    match &cols.at {
        At::Three(xs) => {
            let ys = [0, 1, 2].map(|i| if of.w[i as usize] > 0.0 { (of.x + i).min(h - 1) } else { of.x });
            for y in ys {
                kept.line(y, &rows[(y - of.x) as usize * stride..], n, out.len(), &|row, to| across(row, xs, to));
            }
            mix(ys.map(|y| &kept.lines[y as usize % 3].1[..]), of.w, &cols.inv, of.inv, out);
        }
        At::Many(xs) => {
            kept.row.clear();
            kept.row.resize(xs.len(), F4::all(0.0));
            for y in of.x..=of.last {
                let row = rows[(y - of.x) as usize * stride..][..n * 3].as_chunks::<3>().0;
                let px = |i: u32| F4::of(u32::from_le_bytes(with_0(row[i as usize])));
                let wy = F4::all(of.w[if y == of.x { 0 } else if y == of.last { 2 } else { 1 }]);
                for (sum, m) in kept.row.iter_mut().zip(xs) {
                    let mut own = px(m.x).times(F4::all(m.w[0]));
                    if m.last > m.x {
                        let between = (m.x + 1..m.last).fold(F4::all(0.0), |s, i| s.plus(px(i)));
                        own = own.plus(between.plus(px(m.last).times(F4::all(m.w[2]))));
                    }
                    *sum = sum.plus(own.times(wy));
                }
            }
            mix([&kept.row; 3], [1.0, 0.0, 0.0], &cols.inv, of.inv, out);
        }
        At::Nearest(xs) => {
            let row = rows[..n * 3].as_chunks::<3>().0;
            for (o, &x) in out.iter_mut().zip(xs) {
                *o = bgrx(row[x as usize]);
            }
        }
        At::Each => swapped(rows[..n * 3].as_chunks::<3>().0, out),
        // (`draw_row`.)
        At::Smooth(_) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_canvas_is_stretched_to_another_place() {
        let none = [CANVAS[2], CANVAS[1], CANVAS[0], 0];
        let was = Rect { x: 0, y: 10, w: 260, h: 100 };
        // 800 x 300 pixels at a quarter, with the canvas around them: a ramp each way.
        let v0 = View { zoom: 0.25, cx: 400.0, cy: 150.0, fitted: true };
        let ramp = |v: &View, c: Rect, x: i32, y: i32| {
            let (ix, iy) = v.to_image((x - c.x) as f64 + 0.5, (y - c.y) as f64 + 0.5, c.w as f64, c.h as f64);
            let inside = (0.0..800.0).contains(&ix) && (0.0..300.0).contains(&iy);
            if inside { [(ix / 4.0) as u8, (iy / 2.0) as u8, 77, 0] } else { none }
        };
        let mut old = BackBuffer::new(260, 120).unwrap();
        for (i, px) in old.pixels().chunks_exact_mut(4).enumerate() {
            let (x, y) = ((i % 260) as i32, (i / 260) as i32);
            px.copy_from_slice(&if (10..110).contains(&y) { ramp(&v0, was, x, y) } else { [200; 4] });
        }
        // Beside a panel, fitted again; larger; only moved, at one size; and with
        // columns that the old canvas hadn't.
        for (c, zoom, cx) in [(180, 0.2, 400.0), (260, 0.3, 400.0), (180, 0.25, 400.0), (260, 0.25, 700.0)] {
            let (c, v) = (Rect { w: c, ..was }, View { zoom, cx, ..v0 });
            for workers in [1, 3] {
                let mut out = BackBuffer::new(260, 120).unwrap();
                out.pixels().fill(9);
                stretch((&mut old, was, &v0), &mut out, (c, &v), workers);
                let (mut same, mut far) = (0, 0);
                for (i, px) in out.pixels().chunks_exact(4).enumerate() {
                    let (x, y) = ((i % 260) as i32, (i / 260) as i32);
                    if !(10..110).contains(&y) || x >= c.w {
                        assert_eq!(px, [9; 4], "beside the canvas: {x} {y}");
                        continue;
                    }
                    let near = px.iter().zip(&ramp(&v, c, x, y)).all(|(a, b)| a.abs_diff(*b) <= 2);
                    (same, far) = (same + near as u32, far + !near as u32);
                }
                // (At the picture's edge, two pixels wide, the two mix.)
                let edge = 2.0 * 2.0 * (800.0 + 300.0) * zoom;
                assert!((far as f64) < edge && same > 15_000, "{zoom}: {same} {far}");
            }
        }
        // A place far off, and canvases of no use: the canvas's colour, nothing wrong.
        for (was, c, cx) in [(was, was, 9000.0), (Rect { w: 1, ..was }, was, 400.0), (Rect::default(), was, 400.0), (was, Rect { w: 900, h: 900, ..was }, 400.0)] {
            let mut out = BackBuffer::new(260, 120).unwrap();
            stretch((&mut old, was, &v0), &mut out, (c, &View { cx, ..v0 }), 1);
            assert!(c.w == 900 || out.copy_rect(c).chunks_exact(4).all(|px| px == none));
        }
    }

    #[test]
    fn nearest_row_fill() {
        // A 4 x 10 canvas at (0, 1) in a 4 x 12 buffer; the picture (9
        // rows) fills the canvas 1:1 except its top row (y 0 is off it).
        let (w, h) = (4usize, 12usize);
        let stride = w * 4;
        let mut out = vec![0u8; stride * h];
        let canvas = Rect { x: 0, y: 1, w: 4, h: 10 };
        let v = View { zoom: 1.0, cx: 2.0, cy: 4.0, fitted: false }; // canvas row y is picture row y - 1
        for y in 0..10 {
            out[(y + 1) * stride..(y + 2) * stride].fill(y as u8 * 10 + 1);
        }
        let mut drawn = vec![false; 10];
        for y in [0, 3, 8] {
            drawn[y] = true;
        }
        let skip = {
            let mut s = vec![false; 10];
            s[6] = true;
            s
        };
        let mut from = vec![NOT_FILLED; 10];
        let copied = fill_rows(&mut out, stride, canvas, &v, 9, &drawn, &skip, &mut from);
        // Row 0 is off the picture (not a source); 6 is skipped; ties go up.
        assert_eq!(copied, vec![1, 2, 4, 5, 7, 9]);
        let px = |out: &[u8], y: usize| out[(y + 1) * stride];
        assert_eq!(
            (0..10).map(|y| px(&out, y)).collect::<Vec<_>>(),
            vec![1, 31, 31, 31, 31, 31, 61, 81, 81, 81]
        );
        assert_eq!(from, vec![NOT_FILLED, 3, 3, NOT_FILLED, 3, 3, NOT_FILLED, 8, NOT_FILLED, 8]);
        // Nothing nearer: nothing copied again. Row 5 comes in: 4 keeps 3, 6
        // stays skipped; a drawn row is no longer filled.
        assert!(fill_rows(&mut out, stride, canvas, &v, 9, &drawn, &skip, &mut from).is_empty());
        drawn[5] = true;
        out[6 * stride..7 * stride].fill(51);
        let copied = fill_rows(&mut out, stride, canvas, &v, 9, &drawn, &skip, &mut from);
        assert_eq!(copied, vec![]);
        assert_eq!(from[5], NOT_FILLED);
        drawn[3] = false;
        let copied = fill_rows(&mut out, stride, canvas, &v, 9, &drawn, &skip, &mut from);
        assert_eq!(copied, vec![1, 2, 3, 4], "row 5 is now the nearest on the picture");
        assert_eq!(px(&out, 1), 51);
        // No drawn row on the picture: nothing to copy.
        let mut from = vec![NOT_FILLED; 10];
        assert!(fill_rows(&mut out, stride, canvas, &v, 9, &[false; 10], &[false; 10], &mut from).is_empty());
    }

    /// A slow, plain area average of the picture over device pixel (i, j),
    /// in f64, straight from the definition (the reference of §15.3).
    fn reference(img: &[u8], w: u32, h: u32, v: &View, cw: usize, ch: usize, i: usize, j: usize) -> Option<[f64; 3]> {
        let t = v.zoom;
        let (ox, oy) = v.to_image(0.0, 0.0, cw as f64, ch as f64);
        let (cx, cy) = (ox + (i as f64 + 0.5) / t, oy + (j as f64 + 0.5) / t);
        if !(cx >= 0.0 && cx < w as f64 && cy >= 0.0 && cy < h as f64) {
            return None;
        }
        let (ax, bx) = ((ox + i as f64 / t).max(0.0), (ox + (i + 1) as f64 / t).min(w as f64));
        let (ay, by) = ((oy + j as f64 / t).max(0.0), (oy + (j + 1) as f64 / t).min(h as f64));
        let mut sum = [0f64; 3];
        for y in 0..h {
            let wy = ((y + 1) as f64).min(by) - (y as f64).max(ay);
            if wy <= 0.0 {
                continue;
            }
            for x in 0..w {
                let wx = ((x + 1) as f64).min(bx) - (x as f64).max(ax);
                if wx <= 0.0 {
                    continue;
                }
                for c in 0..3 {
                    sum[c] += img[(y * w + x) as usize * 3 + c] as f64 * wx * wy;
                }
            }
        }
        let area = (bx - ax) * (by - ay);
        Some([sum[0] / area, sum[1] / area, sum[2] / area])
    }

    fn picture(w: u32, h: u32) -> Vec<u8> {
        let mut img = vec![0u8; (w * h * 3) as usize];
        let mut s = 0x1234_5678u32;
        for (k, p) in img.iter_mut().enumerate() {
            s ^= s << 13;
            s ^= s >> 17;
            s ^= s << 5;
            // Smooth gradient plus noise: both matter for an average.
            *p = ((k as u32 / 3 % w * 255 / w + (s >> 24)) / 2) as u8;
        }
        img
    }

    fn draw(img: &[u8], w: u32, h: u32, v: &View, cw: i32, ch: i32, ready: &(dyn Fn(u32, u32) -> bool + Sync), workers: usize) -> (Vec<u8>, Vec<bool>) {
        draw_as(false, img, w, h, v, cw, ch, ready, workers)
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_as(sharp: bool, img: &[u8], w: u32, h: u32, v: &View, cw: i32, ch: i32, ready: &(dyn Fn(u32, u32) -> bool + Sync), workers: usize) -> (Vec<u8>, Vec<bool>) {
        let rows = move |y0: u32, y1: u32| -> Option<&[u8]> {
            ready(y0, y1).then(|| &img[(y0 * w * 3) as usize..(y1 * w * 3) as usize])
        };
        let src = Source::new(w, h, w as usize * 3, &rows).sharp(sharp);
        let mut out = vec![7u8; (cw * (ch + 5) * 4) as usize];
        let canvas = Rect { x: 0, y: 2, w: cw, h: ch };
        let todo: Vec<AtomicBool> = (0..ch).map(|_| AtomicBool::new(true)).collect();
        let drawn: Vec<AtomicBool> = (0..ch).map(|_| AtomicBool::new(false)).collect();
        draw_canvas(&src, v, &mut out, cw as usize * 4, canvas, (0, cw as usize), &todo, &drawn, workers);
        (out, drawn.iter().map(|d| d.load(Ordering::Relaxed)).collect())
    }

    /// Device pixel (x, y) as the first scaler made it, a pixel at a time, in
    /// f32 (a smooth one in whole numbers): what `draw_row` does with whole rows is that
    /// to the last bit.
    #[allow(clippy::too_many_arguments)]
    fn plain(img: &[u8], w: u32, h: u32, sharp: bool, v: &View, cw: usize, ch: usize, x: usize, y: usize) -> [u8; 4] {
        let t = v.zoom;
        let (ox, oy) = v.to_image(0.0, 0.0, cw as f64, ch as f64);
        let (i, j) = (x as i64, y as i64);
        let at = |x: u32, y: u32, c: usize| img[(y * w + x) as usize * 3 + c];
        let rgb = match filter_for(t, sharp) {
            Filter::Nearest => nearest(i, ox, t, w).zip(nearest(j, oy, t, h)).map(|(x, y)| [0, 1, 2].map(|c| at(x, y, c))),
            Filter::Smooth => between(i, ox, t, w).zip(between(j, oy, t, h)).map(|((a, fx), (b, fy))| {
                let (wx, wy) = (weights(fx), weights(fy));
                let held = |x: i64, n: u32| x.clamp(0, n as i64 - 1) as u32;
                [0, 1, 2].map(|c| {
                    let px = |x: i64, y: i64| raised(at(held(x, w), held(y, h), c));
                    let across = |y: i64| (0..6).map(|k| smooth::part(px(a - 2 + k, y), wx[k as usize])).sum::<i16>();
                    let sum: i16 = (0..6).map(|k| smooth::part(across(b - 2 + k), wy[k as usize])).sum();
                    (((sum + 32) >> 6) + 128).clamp(0, 255) as u8
                })
            }),
            Filter::Box => span(i, ox, t, w).zip(span(j, oy, t, h)).map(|(sx, sy)| {
                [0, 1, 2].map(|c| {
                    let mut sum = 0f32;
                    for y in sy.first..=sy.last {
                        let mut px = at(sx.first, y, c) as f32 * sx.w_first;
                        if sx.last > sx.first {
                            let between: u32 = (sx.first + 1..sx.last).map(|x| at(x, y, c) as u32).sum();
                            px += between as f32 + at(sx.last, y, c) as f32 * sx.w_last;
                        }
                        sum += px * if y == sy.first { sy.w_first } else if y == sy.last { sy.w_last } else { 1.0 };
                    }
                    (sum * (sx.inv * sy.inv) + 0.5).min(255.0) as u8
                })
            }),
        };
        rgb.map_or([CANVAS[2], CANVAS[1], CANVAS[0], 0], |c| [c[2], c[1], c[0], 0])
    }

    /// P6-V14: the rows' quick way gives each pixel as before, at every scale,
    /// and any part of the canvas drawn alone is as it is in the whole.
    #[test]
    fn rows_are_drawn_as_a_pixel_at_a_time() {
        let mut seed = 77u32;
        let mut next = |n: u32| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (seed >> 8) % n
        };
        for (w, h, k) in [(131u32, 97u32, 0u32), (3, 200, 0), (200, 1, 0), (1, 90, 0), (1, 1, 0), (2, 2, 0), (2, 64, 0), (5, 5, 0), (263, 195, 1), (526, 391, 2)] {
            // (`halved` makes the level on the way: from the file's picture.)
            let (file, base_w) = (picture(w, h), w);
            let (mut img, mut w, mut h) = (file.clone(), w, h);
            for _ in 0..k {
                (img, w, h) = half(&img, w, h);
            }
            let (cw, ch) = (113usize, 71usize);
            for (t, sharp) in [0.02, 0.21, 0.49, 0.5, 0.51, 0.77, 0.999, 1.0, 1.01, 1.5, 2.0, 2.99, 3.0, 3.375, 8.0, 64.0].into_iter().flat_map(|t| [(t, false), (t, true)]) {
                for i in 0..3 {
                    let v = View { zoom: t, cx: w as f64 / 2.0 + i as f64 * 7.37, cy: h as f64 / 2.0 - i as f64 * 3.1, fitted: false };
                    let rows = |y0: u32, y1: u32| file.get((y0 * base_w * 3) as usize..(y1 * base_w * 3) as usize);
                    let src = Source::halved(base_w, file.len() as u32 / base_w / 3, base_w as usize * 3, &rows, k).sharp(sharp);
                    let canvas = Rect { x: 2, y: 1, w: cw as i32, h: ch as i32 };
                    let stride = (cw + 3) * 4;
                    let mut all = vec![7u8; stride * (ch + 2)];
                    let on = |r: std::ops::Range<usize>| -> Vec<AtomicBool> { (0..ch).map(|y| AtomicBool::new(r.contains(&y))).collect() };
                    let done = on(0..0);
                    draw_canvas(&src, &v, &mut all, stride, canvas, (0, cw), &on(0..ch), &done, 1 + i);
                    for y in 0..ch {
                        assert!(done[y].load(Ordering::Relaxed));
                        for x in 0..cw {
                            let at = (y + 1) * stride + (x + 2) * 4;
                            assert_eq!(all[at..at + 4], plain(&img, w, h, sharp, &v, cw, ch, x, y), "{w} x {h} at {t}, sharp {sharp}, pixel ({x}, {y})");
                        }
                    }
                    // A part, over what isn't the picture.
                    let (x0, y0) = (next(cw as u32) as usize, next(ch as u32) as usize);
                    let (x1, y1) = (x0 + 1 + next((cw - x0) as u32) as usize, y0 + 1 + next((ch - y0) as u32) as usize);
                    let mut part = vec![9u8; all.len()];
                    draw_canvas(&src, &v, &mut part, stride, canvas, (x0, x1), &on(y0..y1), &on(0..0), 1);
                    for (i, (p, a)) in part.chunks_exact(4).zip(all.chunks_exact(4)).enumerate() {
                        let (x, y) = ((i % (stride / 4)) as i32 - 2, (i / (stride / 4)) as i32 - 1);
                        let inside = (x0 as i32..x1 as i32).contains(&x) && (y0 as i32..y1 as i32).contains(&y);
                        assert_eq!(p, if inside { a } else { &[9; 4] }, "{w} x {h} at {t}: ({x}, {y}) of {x0}..{x1}, {y0}..{y1}");
                    }
                }
            }
        }
    }

    /// Python's `_half`: (a + b + c + d + 2) >> 2 over 2x2 blocks, odd edges dropped.
    fn half(src: &[u8], w: u32, h: u32) -> (Vec<u8>, u32, u32) {
        let (ow, oh) = (w / 2, h / 2);
        let mut out = vec![0u8; (ow * oh * 3) as usize];
        for y in 0..oh {
            for x in 0..ow {
                for c in 0..3 {
                    let p = |yy: u32, xx: u32| src[((yy * w + xx) * 3 + c) as usize] as u32;
                    let v = (p(2 * y, 2 * x) + p(2 * y, 2 * x + 1) + p(2 * y + 1, 2 * x) + p(2 * y + 1, 2 * x + 1) + 2) >> 2;
                    out[((y * ow + x) * 3 + c) as usize] = v as u8;
                }
            }
        }
        (out, ow, oh)
    }

    /// P4-6: a halved source (level k made on the fly from level 0) draws
    /// exactly what the stored level k draws, at every filter, with the
    /// rows that are in only, on one worker or several.
    #[test]
    fn a_halved_source_draws_the_stored_level_exactly() {
        let (w, h) = (1031u32, 777u32);
        let img = picture(w, h);
        let (cw, ch) = (301i32, 203i32);
        let stride = cw as usize * 4;
        let canvas = Rect { x: 0, y: 1, w: cw, h: ch };
        let flags = |on: bool| -> Vec<AtomicBool> { (0..ch).map(|_| AtomicBool::new(on)).collect() };
        let (mut level, mut lw, mut lh) = (img.clone(), w, h);
        for k in 1..=3u32 {
            (level, lw, lh) = half(&level, lw, lh);
            assert_eq!((lw, lh), (w >> k, h >> k));
            let stored = |y0: u32, y1: u32| -> Option<&[u8]> { Some(&level[(y0 * lw * 3) as usize..(y1 * lw * 3) as usize]) };
            let st = Source::new(lw, lh, lw as usize * 3, &stored);
            for ready_to in [h, 400, 129] {
                let base = |y0: u32, y1: u32| -> Option<&[u8]> {
                    (y1 <= ready_to).then(|| &img[(y0 * w * 3) as usize..(y1 * w * 3) as usize])
                };
                let hv = Source::halved(w, h, w as usize * 3, &base, k);
                assert_eq!((hv.w, hv.h, hv.stride), (lw, lh, lw as usize * 3));
                for (zoom, cx, cy) in [(0.6, 500.3, 391.7), (0.31, 515.5, 388.5), (0.9, 100.0, 60.0), (1.0, 300.0, 200.0), (1.7, 211.1, 99.9), (3.5, 40.0, 70.0)] {
                    // The view of level k (as `View::at_level` gives it).
                    let v = View { zoom, cx: cx / (1u64 << k) as f64, cy: cy / (1u64 << k) as f64, fitted: false };
                    // The stored level, only the rows level 0 has (as `Levels::rows` gives them).
                    let have = ready_to >> k;
                    let stored_in = |y0: u32, y1: u32| -> Option<&[u8]> { if y1 <= have { (st.rows)(y0, y1) } else { None } };
                    let st_in = Source::new(lw, lh, lw as usize * 3, &stored_in);
                    for workers in [1, 3] {
                        let (mut a, mut b) = (vec![7u8; stride * (ch as usize + 2)], vec![7u8; stride * (ch as usize + 2)]);
                        let (da, db) = (flags(false), flags(false));
                        draw_canvas(&st_in, &v, &mut a, stride, canvas, (0, cw as usize), &flags(true), &da, workers);
                        draw_canvas(&hv, &v, &mut b, stride, canvas, (0, cw as usize), &flags(true), &db, workers);
                        let (da, db): (Vec<bool>, Vec<bool>) = (da.iter().map(|d| d.load(Ordering::Relaxed)).collect(), db.iter().map(|d| d.load(Ordering::Relaxed)).collect());
                        assert_eq!(da, db, "level {k}, rows to {ready_to}, zoom {zoom}: the rows drawn");
                        assert!(a == b, "level {k}, rows to {ready_to}, zoom {zoom}, {workers} workers: the pixels");
                        if ready_to == h {
                            assert!(da.iter().all(|d| *d));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn box_filter_equals_a_slow_area_average() {
        let (w, h) = (157u32, 101u32);
        let img = picture(w, h);
        for (cw, ch, s) in [(60, 40, 1.0), (61, 39, 1.0), (97, 77, 1.5), (300, 200, 1.0)] {
            let mut v = View::fit(w, h, cw as f64, ch as f64, s);
            if cw == 300 {
                // Fits at 1.0: force a shrink with an odd centre.
                v = View { zoom: 0.73, cx: 70.3, cy: 51.9, fitted: false };
            }
            assert!(v.zoom < 1.0);
            let (out, drawn) = draw(&img, w, h, &v, cw, ch, &|_, _| true, 4);
            assert!(drawn.iter().all(|d| *d));
            let mut worst = 0f64;
            for j in 0..ch as usize {
                for i in 0..cw as usize {
                    let o = &out[((j + 2) * cw as usize + i) * 4..][..4];
                    match reference(&img, w, h, &v, cw as usize, ch as usize, i, j) {
                        Some(r) => {
                            for c in 0..3 {
                                worst = worst.max((o[2 - c] as f64 - r[c]).abs());
                            }
                        }
                        None => assert_eq!(o[..3], [CANVAS[2], CANVAS[1], CANVAS[0]], "({i}, {j}) is outside"),
                    }
                }
            }
            // Rounding of the mean only (f32 sums): within half a level and a bit.
            assert!(worst <= 0.51, "{cw} x {ch}: worst {worst}");
        }
    }

    #[test]
    fn rows_not_loaded_are_left_alone() {
        let (w, h) = (90u32, 300u32);
        let img = picture(w, h);
        let v = View::fit(w, h, 50.0, 80.0, 1.0);
        // Rows 128..256 (band 1) are still loading.
        let ready = |y0: u32, y1: u32| y1 <= 128 || y0 >= 256;
        let (out, drawn) = draw(&img, w, h, &v, 50, 80, &ready, 3);
        let (_, oy) = v.to_image(0.0, 0.0, 50.0, 80.0);
        for (j, d) in drawn.iter().enumerate() {
            let a = oy + j as f64 / v.zoom;
            let b = oy + (j + 1) as f64 / v.zoom;
            let needs_band_1 = b > 128.0 && a < 256.0 && b > 0.0 && a < h as f64;
            let centre_in = (oy + (j as f64 + 0.5) / v.zoom) >= 0.0 && (oy + (j as f64 + 0.5) / v.zoom) < h as f64;
            if centre_in && needs_band_1 {
                assert!(!d, "row {j} reads band 1");
                assert!(out[(j + 2) * 50 * 4..(j + 3) * 50 * 4].iter().all(|&b| b == 7), "row {j} untouched");
            } else {
                assert!(d, "row {j}");
            }
        }
    }

    #[test]
    fn one_to_one_is_a_copy_and_above_it_smooth_or_hard() {
        for (t, smooth, sharp) in [
            (0.3, Filter::Box, Filter::Box),
            (0.999, Filter::Box, Filter::Box),
            (1.0, Filter::Nearest, Filter::Nearest),
            (1.0 + 1e-12, Filter::Nearest, Filter::Nearest),
            (1.01, Filter::Smooth, Filter::Nearest),
            (2.999, Filter::Smooth, Filter::Nearest),
            (3.0, Filter::Smooth, Filter::Nearest),
            (64.0, Filter::Smooth, Filter::Nearest),
        ] {
            assert_eq!((filter_for(t, false), filter_for(t, true)), (smooth, sharp), "{t}");
        }
        // A 41 x 23 picture in a 80 x 50 canvas at 100%: the pixels as they are.
        let (w, h) = (41u32, 23u32);
        let img = picture(w, h);
        let v = View::fit(w, h, 80.0, 50.0, 1.0);
        assert_eq!(v.zoom, 1.0);
        let (out, _) = draw(&img, w, h, &v, 80, 50, &|_, _| true, 2);
        let (ox, oy) = v.to_image(0.0, 0.0, 80.0, 50.0);
        // Device pixel i shows image pixel floor(ox + i + 0.5): whole pixels, the
        // picture moved by half a pixel when the centres do not line up, never blurred.
        let (x0, y0) = ((-ox - 0.5).ceil() as usize, (-oy - 0.5).ceil() as usize);
        for y in 0..h as usize {
            for x in 0..w as usize {
                let o = &out[((y0 + y + 2) * 80 + x0 + x) * 4..][..3];
                let p = &img[(y * w as usize + x) * 3..][..3];
                assert_eq!([o[2], o[1], o[0]], [p[0], p[1], p[2]], "({x}, {y})");
            }
        }
        // Nearest at 4x: hard pixels, each image pixel 4 device px wide.
        let v = View { zoom: 4.0, cx: 20.5, cy: 11.5, fitted: false };
        let (out, _) = draw_as(true, &img, w, h, &v, 80, 50, &|_, _| true, 2);
        let px = |out: &[u8], i: usize, j: usize| [out[((j + 2) * 80 + i) * 4 + 2], out[((j + 2) * 80 + i) * 4 + 1], out[((j + 2) * 80 + i) * 4]];
        let at = |x: usize, y: usize| [img[(y * 41 + x) * 3], img[(y * 41 + x) * 3 + 1], img[(y * 41 + x) * 3 + 2]];
        // Device (i, 0) shows image (floor((i + 0.5 - 40) / 4 + 20.5), 5): x 10 for i 0..=1, 11 for 2..=5.
        assert_eq!((px(&out, 0, 0), px(&out, 1, 0)), (at(10, 5), at(10, 5)));
        assert_eq!((px(&out, 2, 0), px(&out, 5, 0), px(&out, 6, 0)), (at(11, 5), at(11, 5), at(12, 5)));
    }

    /// The smooth filter as its definition has it, in f64, pixel for pixel; `img` goes
    /// on beyond its edges with its last pixels.
    fn lanczos3(img: &[u8], w: u32, h: u32, v: &View, cw: usize, ch: usize, i: usize, j: usize) -> Option<[f64; 3]> {
        let sinc = |x: f64| if x == 0.0 { 1.0 } else { (x * std::f64::consts::PI).sin() / (x * std::f64::consts::PI) };
        let k = |x: f64| if x.abs() < 3.0 { sinc(x) * sinc(x / 3.0) } else { 0.0 };
        let (x, y) = v.to_image(i as f64 + 0.5, j as f64 + 0.5, cw as f64, ch as f64);
        if !(x >= 0.0 && x < w as f64 && y >= 0.0 && y < h as f64) {
            return None;
        }
        let (mut sum, mut all) = ([0f64; 3], 0.0);
        for yy in y.floor() as i64 - 4..=y.floor() as i64 + 4 {
            for xx in x.floor() as i64 - 4..=x.floor() as i64 + 4 {
                let share = k(x - xx as f64 - 0.5) * k(y - yy as f64 - 0.5);
                let at = yy.clamp(0, h as i64 - 1) as usize * w as usize + xx.clamp(0, w as i64 - 1) as usize;
                all += share;
                for c in 0..3 {
                    sum[c] += share * img[at * 3 + c] as f64;
                }
            }
        }
        Some(sum.map(|s| (s / all).clamp(0.0, 255.0)))
    }

    /// Smooth is the filter's definition to within its rounding, up to the picture's
    /// edges, where nothing of the canvas comes in; also of pictures smaller than it, and
    /// of the hardest there are: black and white, which it takes furthest out of range.
    #[test]
    fn a_smooth_picture_is_lanczos_filter() {
        let zooms = [1.001, 1.02, 1.25, 1.5, 2.0, 2.37, 3.0, 3.375, 4.0, 5.0, 8.0, 8.59, 20.0, 64.0];
        for (w, h) in [(57u32, 41u32), (1, 1), (1, 37), (37, 1), (2, 2), (2, 3), (3, 1), (5, 6), (7, 4)] {
            let hard = picture(w, h).iter().map(|v| if v & 1 == 0 { 0 } else { 255 }).collect();
            for (n, img) in [picture(w, h), hard].iter().enumerate() {
                let (cw, ch) = (130, 90);
                for (i, zoom) in zooms.into_iter().enumerate() {
                    // (The middle, and a corner.)
                    for (cx, cy) in [(w as f64 / 2.0 + 0.3, h as f64 / 2.0), (0.4, h as f64 - 0.2)] {
                        let v = View { zoom, cx, cy, fitted: false };
                        let (out, _) = draw(img, w, h, &v, cw, ch, &|_, _| true, 1 + i % 3);
                        let (mut worst, mut seen) = (0f64, 0);
                        for y in 0..ch as usize {
                            for x in 0..cw as usize {
                                let o = &out[((y + 2) * cw as usize + x) * 4..][..4];
                                let Some(r) = lanczos3(img, w, h, &v, cw as usize, ch as usize, x, y) else {
                                    assert_eq!(o, [CANVAS[2], CANVAS[1], CANVAS[0], 0], "({x}, {y}) is outside");
                                    continue;
                                };
                                seen += 1;
                                worst = (0..3).fold(worst, |m, c| m.max((o[2 - c] as f64 - r[c]).abs()));
                            }
                        }
                        assert!(seen > 0 && worst <= 0.58, "{w} x {h} ({n}) at {zoom}: worst {worst}, {seen} pixels");
                    }
                }
            }
        }
    }

    /// What of a picture too big for memory is read again for a view (`region::wanted`)
    /// is enough: drawn from that alone the view is as from the whole picture, also where
    /// it begins or ends at the canvas's edge. A pixel less all round and it isn't.
    #[test]
    fn a_part_read_for_a_view_is_enough() {
        let (w, h) = (120u32, 90u32);
        let img = picture(w, h);
        let (cw, ch) = (61, 47);
        let mut less = 0;
        for (i, zoom) in [1.01, 1.3, 2.0, 2.37, 3.1, 5.0, 8.59, 30.0].into_iter().enumerate() {
            for n in 0..40 {
                let v = View { zoom, cx: (i * 17 + n * 29) as f64 * 0.7137 % 120.0, cy: (i * 11 + n * 31) as f64 * 0.5219 % 90.0, fitted: false };
                let Some((need, _)) = crate::viewer::region::wanted(&v, Rect { x: 0, y: 2, w: cw, h: ch }, w, h, 0) else { continue };
                let (all, _) = draw(&img, w, h, &v, cw, ch, &|_, _| true, 1);
                let of = |x0: u32, y0: u32, x1: u32, y1: u32| {
                    let part: Vec<u8> = (y0..y1).flat_map(|y| img[((y * w + x0) * 3) as usize..((y * w + x1) * 3) as usize].iter().copied()).collect();
                    let v = View { cx: v.cx - x0 as f64, cy: v.cy - y0 as f64, ..v };
                    draw(&part, x1 - x0, y1 - y0, &v, cw, ch, &|_, _| true, 1).0
                };
                assert!(of(need.x0, need.y0, need.x1, need.y1) == all, "{zoom}, {v:?}: {need:?}");
                let inner = need.x0 > 0 && need.y0 > 0 && need.x1 < w && need.y1 < h;
                less += (inner && of(need.x0 + 1, need.y0 + 1, need.x1 - 1, need.y1 - 1) != all) as u32;
            }
        }
        assert!(less > 20, "{less}");
    }

    /// One colour stays exactly that; beside a hard edge it is at most 12% of the step
    /// too light or too dark (and never out of range), and that in the next three pixels
    /// only; a picture that gets lighter from left to right does so everywhere.
    #[test]
    fn smooth_makes_no_colours_up() {
        let (w, h) = (40u32, 30u32);
        let of = |px: &dyn Fn(u32) -> [u8; 3]| -> Vec<u8> { (0..w * h).flat_map(|i| px(i % w)).collect() };
        let row = |img: &[u8], zoom: f64| -> Vec<[u8; 3]> {
            let v = View { zoom, cx: 20.0, cy: 15.0, fitted: false };
            let (out, _) = draw(img, w, h, &v, 400, 50, &|_, _| true, 1);
            let rows: Vec<Vec<[u8; 3]>> = out[2 * 1600..52 * 1600].chunks_exact(1600).map(|r| r.chunks_exact(4).map(|p| [p[2], p[1], p[0]]).collect()).collect();
            let inside: Vec<&Vec<[u8; 3]>> = rows.iter().filter(|r| r[200] != CANVAS).collect();
            // (But for the rounding of what lies halfway between two colours.)
            let same = |r: &[[u8; 3]]| r.as_flattened().iter().zip(inside[0].as_flattened()).all(|(a, b)| a.abs_diff(*b) <= 1);
            assert!(inside.len() > 29 && inside.iter().all(|r| same(r)), "no row is another");
            inside[0].iter().copied().filter(|p| *p != CANVAS).collect()
        };
        for zoom in [1.1, 1.5, 2.9, 3.0, 4.7, 9.0] {
            for c in [[0, 0, 0], [255, 255, 255], [1, 254, 127], [200, 3, 90]] {
                assert!(row(&of(&|_| c), zoom).iter().all(|p| *p == c), "{c:?} at {zoom}");
            }
            let edge = row(&of(&|x| if x < 20 { [50, 0, 200] } else { [200, 255, 50] }), zoom);
            let most = (150.0f64 * 0.12 + 1.0) as u8;
            let (red, blue) = (edge.iter().map(|p| p[0]), edge.iter().map(|p| p[2]));
            assert!(red.clone().min() >= Some(50 - most) && red.max() <= Some(200 + most), "{edge:?}");
            assert!(blue.clone().min() >= Some(50 - most) && blue.max() <= Some(200 + most));
            let far = (3.5 * zoom).ceil() as usize;
            let middle = edge.iter().position(|p| p[0] > 125).unwrap();
            assert!(edge[..middle - far].iter().all(|p| *p == [50, 0, 200]) && edge[middle + far..].iter().all(|p| *p == [200, 255, 50]), "{zoom}");
            let ramp = row(&of(&|x| [x as u8 * 6, 255 - x as u8 * 6, 9]), zoom);
            assert!(ramp.windows(2).all(|p| p[0][0] <= p[1][0] && p[0][1] >= p[1][1] && p[0][2] == 9), "{zoom}");
        }
        for i in 0..=1000 {
            let w = weights(i as f64 / 1000.0);
            // The definition's: three of `ONE` may have been moved to the nearest pixel.
            let sinc = |x: f64| if x == 0.0 { 1.0 } else { (x * std::f64::consts::PI).sin() / (x * std::f64::consts::PI) };
            let own: [f64; TAPS] = std::array::from_fn(|k| i as f64 / 1000.0 + 2.0 - k as f64).map(|x: f64| sinc(x) * sinc(x / 3.0));
            let all: f64 = own.iter().sum();
            for k in 0..TAPS {
                let most = if k == 2 || k == 3 { 3.5 } else { 0.51 };
                assert!((w[k] as f64 - own[k] / all * ONE as f64).abs() < most, "{i}: {w:?}");
            }
            assert_eq!(w.iter().map(|w| *w as i32).sum::<i32>(), ONE as i32);
            let back = weights(1.0 - i as f64 / 1000.0);
            assert!((0..TAPS).all(|k| w[k].abs_diff(back[TAPS - 1 - k]) <= 3), "{w:?} {back:?}");
            // (As `smooth` says.)
            assert!(w.iter().all(|w| *w <= ONE) && w.iter().map(|w| w.unsigned_abs() as u32).sum::<u32>() <= ONE as u32 * 155 / 100, "{w:?}");
        }
    }

    /// Hard pixels: each device pixel has the exact colour of the file's pixel under it,
    /// the same at every zoom above 100%.
    #[test]
    fn hard_pixels_are_the_files_own() {
        let (w, h) = (57u32, 41u32);
        let img = picture(w, h);
        for zoom in [1.01, 1.3, 1.5, 2.0, 2.9, 3.0, 8.59, 20.0] {
            let v = View { zoom, cx: 30.1, cy: 20.2, fitted: false };
            let (out, _) = draw_as(true, &img, w, h, &v, 200, 120, &|_, _| true, 2);
            for (i, o) in out[2 * 800..122 * 800].chunks_exact(4).enumerate() {
                let (x, y) = v.to_image((i % 200) as f64 + 0.5, (i / 200) as f64 + 0.5, 200.0, 120.0);
                let inside = x >= 0.0 && y >= 0.0 && x < w as f64 && y < h as f64;
                let p = if inside { &img[(y as usize * w as usize + x as usize) * 3..][..3] } else { &CANVAS[..] };
                assert_eq!([o[2], o[1], o[0]], p, "{zoom}: ({}, {})", i % 200, i / 200);
            }
        }
    }

    /// The processor's own ways to the last bit as the plain one.
    #[test]
    fn a_smooth_row_is_the_same_on_every_processor() {
        let mut seed = 99u32;
        let mut next = || {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            seed >> 8
        };
        let ways = smooth::ways();
        assert!(ways.len() >= cfg!(any(target_arch = "x86_64", target_arch = "aarch64")) as usize);
        for n in [1usize, 2, 7, 8, 9, 31, 200] {
            // (The lightest and the darkest too, side by side.)
            let row: Vec<Px> = (0..n + 6).map(|_| [0; 4].map(|_| raised(if n % 2 == 0 { next() % 256 } else { next() % 2 * 255 } as u8))).collect();
            let xs: Vec<Taps> = (0..n).map(|i| Taps { x: i as u32, w: weights((next() % 1000) as f64 / 1000.0) }).collect();
            let lines: [Vec<Px>; TAPS] = [0; TAPS].map(|_| (0..n).map(|_| [0; 4].map(|_| if n % 2 == 0 { (next() % 50_800) as i32 - 25_400 } else { (next() % 2) as i32 * 50_800 - 25_400 } as i16)).collect());
            let w = weights((next() % 1000) as f64 / 1000.0);
            let (mut line, mut out) = (vec![[0; 4]; n], vec![[0; 4]; n]);
            smooth::plain_across(&row, &xs, &mut line);
            let lines = lines.each_ref().map(|l| &l[..]);
            smooth::plain_down(lines, w, &mut out);
            for (name, across, down) in &ways {
                let (mut l, mut o) = (vec![[0; 4]; n], vec![[0; 4]; n]);
                let done = across(&row, &xs, &mut l);
                assert!(done + 2 > n && l[..done] == line[..done], "{name}, {n}");
                let done = down(lines, w, &mut o);
                assert!(done + 8 > n && o[..done] == out[..done], "{name}, {n}");
            }
        }
    }

    /// What a smooth picture is made of, as a tool asks for it, is three pixels further.
    #[test]
    fn what_shows_a_part() {
        let (w, h) = (60u32, 40u32);
        let mut img = vec![90u8; (w * h * 3) as usize];
        let part = Rect { x: 20, y: 10, w: 5, h: 7 };
        for zoom in [1.0, 1.5, 3.0, 7.3] {
            let v = View { zoom, cx: 24.3, cy: 15.1, fitted: false };
            let (before, _) = draw(&img, w, h, &v, 300, 200, &|_, _| true, 1);
            for y in part.y..part.y + part.h {
                img[((y * 60 + part.x) * 3) as usize..((y * 60 + part.x + part.w) * 3) as usize].fill(250);
            }
            let (after, _) = draw(&img, w, h, &v, 300, 200, &|_, _| true, 1);
            img.fill(90);
            let r = shows(&v, part, 0, (300, 200));
            let changed = before.chunks_exact(4).zip(after.chunks_exact(4)).enumerate().filter(|(_, (a, b))| a != b).map(|(i, _)| ((i % 300) as i32, (i / 300) as i32 - 2));
            let mut n = 0;
            for (x, y) in changed {
                n += 1;
                assert!((r.x..r.x + r.w).contains(&x) && (r.y..r.y + r.h).contains(&y), "{zoom}: ({x}, {y}) is not in {r:?}");
            }
            assert!(n > 30 && (r.w as f64) < 12.0 * zoom + 6.0, "{zoom}: {n}, {r:?}");
        }
    }

    #[test]
    fn a_shift_and_its_strips_equal_a_full_draw() {
        let (w, h) = (157u32, 101u32);
        let img = picture(w, h);
        let (cw, ch) = (60i32, 40i32);
        let rows = |y0: u32, y1: u32| -> Option<&[u8]> { Some(&img[(y0 * w * 3) as usize..(y1 * w * 3) as usize]) };
        let src = Source::new(w, h, w as usize * 3, &rows);
        let canvas = Rect { x: 0, y: 2, w: cw, h: ch };
        let stride = cw as usize * 4;
        let flags = |on: bool| -> Vec<AtomicBool> { (0..ch).map(|_| AtomicBool::new(on)).collect() };
        for (zoom, sx, sy) in [(0.73, 7, -5), (0.73, -13, 0), (2.0, 0, 9), (4.0, -3, -31), (8.59, 11, 5), (1.0, 59, 1), (0.5, 0, 0), (0.6, -60, 3)] {
            let v1 = View { zoom, cx: 70.3, cy: 51.9, fitted: false };
            let mut out = vec![7u8; stride * (ch as usize + 5)];
            draw_canvas(&src, &v1, &mut out, stride, canvas, (0, cw as usize), &flags(true), &flags(false), 3);
            // The view after a pan that moves the picture by (sx, sy) device px.
            let v2 = View { cx: v1.cx - sx as f64 / zoom, cy: v1.cy - sy as f64 / zoom, ..v1 };
            shift(&mut out, stride, canvas, sx, sy);
            // Uncovered rows whole, then the uncovered columns of the others.
            let exposed = |y: i32| if sy >= 0 { y < sy } else { y >= ch + sy };
            let whole: Vec<AtomicBool> = (0..ch).map(|y| AtomicBool::new(exposed(y))).collect();
            draw_canvas(&src, &v2, &mut out, stride, canvas, (0, cw as usize), &whole, &flags(false), 2);
            if sx != 0 {
                let cols = if sx > 0 { (0, sx as usize) } else { ((cw + sx).max(0) as usize, cw as usize) };
                let rest: Vec<AtomicBool> = (0..ch).map(|y| AtomicBool::new(!exposed(y))).collect();
                draw_canvas(&src, &v2, &mut out, stride, canvas, cols, &rest, &flags(false), 2);
            }
            let mut want = vec![7u8; stride * (ch as usize + 5)];
            draw_canvas(&src, &v2, &mut want, stride, canvas, (0, cw as usize), &flags(true), &flags(false), 1);
            let worst = out.iter().zip(&want).map(|(a, b)| (*a as i32 - *b as i32).abs()).max().unwrap();
            assert!(worst <= 1, "zoom {zoom}, shift ({sx}, {sy}): worst {worst}");
            // Outside the canvas, nothing was touched.
            assert!(out[..2 * stride].iter().all(|&b| b == 7) && out[(ch as usize + 2) * stride..].iter().all(|&b| b == 7));
        }
    }

    /// Hard pixels at a zoom whose device-pixel centres fall exactly on image
    /// pixel edges (3.375 = 27 / 8: every 27th row and column): after many
    /// pans made as `View::pan_by` makes them (cx += dx / zoom, rounding and
    /// all), the moved canvas plus its strips is exactly a full draw, with no
    /// one-pixel jog where a strip meets the moved part.
    #[test]
    fn hard_pixels_on_pixel_edges_stay_put_over_many_pans() {
        let (w, h) = (400u32, 300u32);
        let img = picture(w, h);
        let (cw, ch) = (180i32, 120i32);
        let rows = |y0: u32, y1: u32| -> Option<&[u8]> { Some(&img[(y0 * w * 3) as usize..(y1 * w * 3) as usize]) };
        let src = Source::new(w, h, w as usize * 3, &rows).sharp(true);
        let canvas = Rect { x: 0, y: 0, w: cw, h: ch };
        let stride = cw as usize * 4;
        let flags = |on: bool| -> Vec<AtomicBool> { (0..ch).map(|_| AtomicBool::new(on)).collect() };
        let zoom = 3.375;
        let mut v = View { zoom, cx: 200.0 + 8.0 / 27.0, cy: 150.0 - 16.0 / 27.0, fitted: false };
        let mut out = vec![0u8; stride * ch as usize];
        draw_canvas(&src, &v, &mut out, stride, canvas, (0, cw as usize), &flags(true), &flags(false), 1);
        let mut seed = 12345u32;
        for step in 0..200 {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            let (dx, dy) = (((seed >> 8) % 31) as i32 - 15, ((seed >> 16) % 31) as i32 - 15);
            let old = v;
            v.cx += dx as f64 / zoom;
            v.cy += dy as f64 / zoom;
            let (sx, sy) = (((old.cx - v.cx) * zoom).round() as i32, ((old.cy - v.cy) * zoom).round() as i32);
            shift(&mut out, stride, canvas, sx, sy);
            let exposed = |y: i32| if sy >= 0 { y < sy } else { y >= ch + sy };
            let whole: Vec<AtomicBool> = (0..ch).map(|y| AtomicBool::new(exposed(y))).collect();
            draw_canvas(&src, &v, &mut out, stride, canvas, (0, cw as usize), &whole, &flags(false), 1);
            if sx != 0 {
                let cols = if sx > 0 { (0, sx as usize) } else { ((cw + sx) as usize, cw as usize) };
                let rest: Vec<AtomicBool> = (0..ch).map(|y| AtomicBool::new(!exposed(y))).collect();
                draw_canvas(&src, &v, &mut out, stride, canvas, cols, &rest, &flags(false), 1);
            }
            let mut want = vec![0u8; stride * ch as usize];
            draw_canvas(&src, &v, &mut want, stride, canvas, (0, cw as usize), &flags(true), &flags(false), 1);
            let bad = out.chunks_exact(4).zip(want.chunks_exact(4)).filter(|(a, b)| a != b).count();
            assert_eq!(bad, 0, "step {step}: pan ({dx}, {dy}), view {v:?}: {bad} px differ from a full draw");
        }
    }

    #[test]
    fn shift_into_another_buffer_equals_the_move_in_place() {
        let (bw, bh) = (53i32, 47i32);
        let stride = bw as usize * 4;
        let mut s = 0x1357_9bdfu32;
        let src: Vec<u8> = (0..stride * bh as usize)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 17;
                s ^= s << 5;
                (s >> 24) as u8
            })
            .collect();
        for canvas in [Rect { x: 0, y: 5, w: 53, h: 30 }, Rect { x: 3, y: 0, w: 40, h: 47 }] {
            for (sx, sy) in [(0, 0), (5, 0), (-5, 0), (0, 7), (0, -7), (4, -3), (-9, 11), (53, 0), (0, -30), (-2, 29)] {
                let mut a = src.clone();
                shift(&mut a, stride, canvas, sx, sy);
                for workers in [1, 4] {
                    let mut b = vec![0u8; src.len()];
                    shift_into(&src, &mut b, stride, canvas, sx, sy, workers);
                    assert!(a == b, "canvas {canvas:?}, shift ({sx}, {sy}), {workers} workers");
                }
            }
        }
    }

    #[test]
    fn a_strip_is_the_same_columns_as_a_full_draw() {
        let (w, h) = (157u32, 101u32);
        let img = picture(w, h);
        let v = View { zoom: 0.61, cx: 80.1, cy: 40.7, fitted: false };
        let (full, _) = draw(&img, w, h, &v, 60, 40, &|_, _| true, 2);
        let rows = |y0: u32, y1: u32| -> Option<&[u8]> { Some(&img[(y0 * w * 3) as usize..(y1 * w * 3) as usize]) };
        let src = Source::new(w, h, w as usize * 3, &rows);
        let mut out = vec![7u8; 60 * 45 * 4];
        let todo: Vec<AtomicBool> = (0..40).map(|_| AtomicBool::new(true)).collect();
        let drawn: Vec<AtomicBool> = (0..40).map(|_| AtomicBool::new(false)).collect();
        draw_canvas(&src, &v, &mut out, 240, Rect { x: 0, y: 2, w: 60, h: 40 }, (13, 29), &todo, &drawn, 2);
        for y in 0..40usize {
            for x in 0..60usize {
                let i = ((y + 2) * 60 + x) * 4;
                if (13..29).contains(&x) {
                    assert_eq!(out[i..i + 4], full[i..i + 4], "({x}, {y})");
                } else {
                    assert_eq!(out[i..i + 4], [7, 7, 7, 7], "({x}, {y}) is outside the strip");
                }
            }
        }
    }

    #[test]
    fn layout_heights_by_dpi() {
        for (dpi, tb, sb) in [(96, 31, 29), (120, 39, 36), (144, 47, 44), (192, 62, 58)] {
            let l = Layout::new(900, 700, dpi);
            assert_eq!((l.toolbar.h, l.status.h), (tb, sb), "dpi {dpi}");
            assert_eq!(l.canvas, Rect { x: 0, y: tb, w: 900, h: 700 - tb - sb });
            assert_eq!(l.status.y, 700 - sb);
        }
        // 900 x 700 at 100%: the canvas of the Python probe (§6.5).
        assert_eq!(Layout::new(900, 700, 96).canvas, Rect { x: 0, y: 31, w: 900, h: 640 });
        // A window too small for the strips.
        let l = Layout::new(100, 40, 96);
        assert_eq!((l.toolbar.h, l.canvas.h, l.status.h), (31, 0, 9));
    }

    /// MEASURE: a whole redraw above 100%, alone, on two threads and on all:
    ///     cargo test -p dfv_app --release -- --ignored --nocapture measure_zoomed_in
    #[test]
    #[ignore = "a measurement"]
    fn measure_zoomed_in() {
        use std::time::Instant;
        let (w, h) = (4000u32, 3000u32);
        let img = picture(w, h);
        let rows = |y0: u32, y1: u32| img.get((y0 * w * 3) as usize..(y1 * w * 3) as usize);
        let src = Source::new(w, h, w as usize * 3, &rows);
        for (cw, ch) in [(1920i32, 1080i32), (3840, 2160)] {
            let mut out = vec![0u8; (cw * ch * 4) as usize];
            let flags = |on: bool| -> Vec<AtomicBool> { (0..ch).map(|_| AtomicBool::new(on)).collect() };
            let (todo, drawn) = (flags(true), flags(false));
            for zoom in [1.0, 1.5, 3.0, 8.59] {
                let v = View { zoom, cx: 2000.3, cy: 1500.7, fitted: false };
                // (The third: as many as the window takes for it.)
                let of_window = dfv_engine::work::draw_workers(ch as usize, cw as usize, zoom);
                let times = [1, 2, of_window, dfv_engine::worker_count()].map(|workers| {
                    let mut all: Vec<f64> = (0..25)
                        .map(|_| {
                            let t = Instant::now();
                            draw_canvas(&src, &v, &mut out, cw as usize * 4, Rect { x: 0, y: 0, w: cw, h: ch }, (0, cw as usize), &todo, &drawn, workers);
                            t.elapsed().as_secs_f64() * 1e3
                        })
                        .collect();
                    all.sort_by(f64::total_cmp);
                    format!("{workers}: {:.2} (best {:.2})", all[12], all[0])
                });
                println!("MEASURE {cw} x {ch} at {zoom}: ms on threads {}", times.join(", "));
            }
        }
    }

    /// MEASURE (PHASE3_DESIGN §4.2): this box filter against dfv_core's
    /// resizer (box kernel, RGB8 out, then a pass to BGRX), photo.jpg and
    /// carina.png fitted into a 1920 x 1018 canvas. Needs the corpus:
    ///     cargo test -p dfv_app --release -- --ignored --nocapture measure_resamplers
    #[test]
    #[ignore = "a measurement"]
    fn measure_resamplers() {
        use std::time::Instant;
        let corpus = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../dfv-bench-data/corpus");
        for name in ["photo.jpg", "carina.png"] {
            let path = corpus.join(name);
            let store = dfv_engine::Store::open(&path, dfv_engine::Budget::now()).expect("the corpus picture");
            let (mut frame, _) = store.load_frame().unwrap();
            let (w, h) = (frame.width(), frame.height());
            let img = frame.rows().to_vec();
            let (cw, ch) = (1920i32, 1018i32);
            let v = View::fit(w, h, cw as f64, ch as f64, 1.0);
            let workers = dfv_engine::worker_count();
            let mut best_box = f64::MAX;
            let mut out = vec![0u8; (cw * ch * 4) as usize];
            let todo: Vec<AtomicBool> = (0..ch).map(|_| AtomicBool::new(true)).collect();
            let drawn: Vec<AtomicBool> = (0..ch).map(|_| AtomicBool::new(false)).collect();
            let rows = |y0: u32, y1: u32| -> Option<&[u8]> { Some(&img[(y0 * w * 3) as usize..(y1 * w * 3) as usize]) };
            let src = Source::new(w, h, w as usize * 3, &rows);
            for _ in 0..12 {
                let t = Instant::now();
                draw_canvas(&src, &v, &mut out, cw as usize * 4, Rect { x: 0, y: 0, w: cw, h: ch }, (0, cw as usize), &todo, &drawn, workers);
                best_box = best_box.min(t.elapsed().as_secs_f64() * 1e3);
            }
            // dfv_core: the same picture area into the same device rectangle.
            let dw = (w as f64 * v.zoom).round() as u32;
            let dh = (h as f64 * v.zoom).round() as u32;
            let mut rgb = vec![0u8; (dw * dh * 3) as usize];
            let cancel = std::sync::atomic::AtomicI32::new(0);
            let mut best_core = f64::MAX;
            let mut best_core_pass = f64::MAX;
            for _ in 0..12 {
                let t = Instant::now();
                dfv_core::api::resize_rgb8(&img, w as usize * 3, w, h, [0.0, 0.0, w as f64, h as f64], &mut rgb, dw as usize * 3, dw, dh, 4, 0, workers as i32, &cancel).unwrap();
                let resized = t.elapsed().as_secs_f64() * 1e3;
                // The second pass to BGRX into the back buffer, rows on the pool.
                let base = out.as_mut_ptr() as usize;
                let stride = cw as usize * 4;
                dfv_core::api::pool().install(|| {
                    dfv_core::api::pool().scope(|s| {
                        for band in 0..workers {
                            let rgb = &rgb;
                            s.spawn(move |_| {
                                let per = (dh as usize).div_ceil(workers);
                                for y in band * per..((band + 1) * per).min(dh as usize) {
                                    // SAFETY: rows are disjoint per band, inside `out`.
                                    let o = unsafe { std::slice::from_raw_parts_mut((base + y * stride) as *mut u8, dw as usize * 4) };
                                    for (q, p) in o.chunks_exact_mut(4).zip(rgb[y * dw as usize * 3..].chunks_exact(3)) {
                                        q.copy_from_slice(&[p[2], p[1], p[0], 0]);
                                    }
                                }
                            });
                        }
                    })
                });
                best_core = best_core.min(resized);
                best_core_pass = best_core_pass.min(t.elapsed().as_secs_f64() * 1e3);
            }
            println!(
                "MEASURE {name} {w}x{h} -> {dw}x{dh} (zoom {:.4}), {workers} workers: box filter {best_box:.2} ms; dfv_core box {best_core:.2} ms, + BGRX pass {best_core_pass:.2} ms (best of 12)",
                v.zoom
            );
        }
    }
}
