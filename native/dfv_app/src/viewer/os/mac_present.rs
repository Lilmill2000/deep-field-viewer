//! The back buffer on a Mac's screen: a layer of our own in the window's view.
//!
//! - **The system gets only what has changed.** What the layer shows is an
//!   `IOSurface`, memory the window server reads too. It must not change while
//!   it is shown, so there are two, in turns (a third when the server still
//!   holds the other one), and each remembers what has changed since it was
//!   last written: only that is copied into it.
//! - **The colours are tagged sRGB,** as DFV makes them (`colour.rs`): the
//!   system turns them into the screen's own, so that a screen with stronger
//!   colours shows them as they are meant.
//! - **Nothing moves by itself:** Core Animation would fade each new picture in
//!   over a quarter of a second, and let the layer glide after its window.
//! - A layer goes with its `Layer`, and with it every surface.

use std::ptr::{null_mut, NonNull};

use super::mac_sys::{class, dictionary, number, rect_of, send, string, CgRect, Id, Owned, Pool};
use super::mac_text::srgb;
use crate::viewer::chrome::clip;
use crate::viewer::render::{in_rows, BackBuffer, Rect, CANVAS};

#[link(name = "IOSurface", kind = "framework")]
extern "C" {
    static kIOSurfaceWidth: Id;
    static kIOSurfaceHeight: Id;
    static kIOSurfaceBytesPerElement: Id;
    static kIOSurfacePixelFormat: Id;
    static kIOSurfaceColorSpace: Id;
    fn IOSurfaceCreate(properties: Id) -> Id;
    fn IOSurfaceSetValue(surface: Id, key: Id, value: Id);
    fn IOSurfaceLock(surface: Id, options: u32, seed: *mut u32) -> i32;
    fn IOSurfaceUnlock(surface: Id, options: u32, seed: *mut u32) -> i32;
    fn IOSurfaceGetBaseAddress(surface: Id) -> *mut u8;
    fn IOSurfaceGetBytesPerRow(surface: Id) -> usize;
    fn IOSurfaceIsInUse(surface: Id) -> u8;
}

#[link(name = "QuartzCore", kind = "framework")]
extern "C" {
    static kCAGravityTopLeft: Id;
    static kCAGravityBottomLeft: Id;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFNull: Id;
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    static kCGColorSpaceSRGB: Id;
    fn CGColorCreate(space: Id, parts: *const f64) -> Id;
}

/// How many surfaces there are at most, each as large as the window.
const SURFACES: usize = 3;
/// More parts than these are one, around them all.
const PARTS: usize = 8;

/// A picture of the window that the window server can read.
pub(super) struct Surface {
    surface: Owned,
    /// What of it is older than the window's back buffer.
    pub(super) stale: Vec<Rect>,
}

impl Surface {
    /// None when there is no memory for it.
    pub(super) fn new(w: i32, h: i32) -> Option<Surface> {
        const BGRA: i32 = i32::from_be_bytes(*b"BGRA");
        // SAFETY: the system's own names and our own numbers, which live until
        // the surface is made; it is ours.
        unsafe {
            let (w_is, h_is, four, bgra) = (number(w)?, number(h)?, number(4)?, number(BGRA)?);
            let properties = dictionary(&[
                (kIOSurfaceWidth, w_is.id()),
                (kIOSurfaceHeight, h_is.id()),
                (kIOSurfaceBytesPerElement, four.id()),
                (kIOSurfacePixelFormat, bgra.id()),
            ])?;
            let surface = Owned::new(IOSurfaceCreate(properties.id()))?;
            IOSurfaceSetValue(surface.id(), kIOSurfaceColorSpace, kCGColorSpaceSRGB);
            Some(Surface { surface, stale: vec![Rect { x: 0, y: 0, w, h }] })
        }
    }

    pub(super) fn id(&self) -> Id {
        self.surface.id()
    }

    fn in_use(&self) -> bool {
        // SAFETY: our own surface.
        unsafe { IOSurfaceIsInUse(self.id()) != 0 }
    }

    /// Bring what is stale up to date: `buf`, with `over` on top of it. False:
    /// the memory couldn't be had, and it is as stale as before.
    pub(super) fn write(&mut self, buf: &BackBuffer, over: &[(Rect, Vec<u8>)]) -> bool {
        // SAFETY: our own surface; unlocked below.
        let at = unsafe {
            if IOSurfaceLock(self.id(), 0, null_mut()) != 0 {
                return false;
            }
            IOSurfaceGetBaseAddress(self.id())
        };
        if !at.is_null() {
            // SAFETY: our own surface.
            let stride = unsafe { IOSurfaceGetBytesPerRow(self.id()) };
            let (w, all) = (buf.w as usize, buf.bytes());
            for part in &self.stale {
                copy(all, w, (0, 0), at, stride, *part);
                for (r, px) in over {
                    copy(px, r.w as usize, (r.x, r.y), at, stride, clip(*part, *r));
                }
            }
            self.stale.clear();
        }
        // SAFETY: locked above.
        unsafe { IOSurfaceUnlock(self.id(), 0, null_mut()) };
        !at.is_null()
    }
}

/// `part` (client pixels) of `from`, whose rows are `w` pixels and whose first one is
/// at `corner`, to the same place of the surface `to`, opaque.
fn copy(from: &[u8], w: usize, corner: (i32, i32), to: *mut u8, stride: usize, part: Rect) {
    if part.w <= 0 || part.h <= 0 {
        return;
    }
    let (x, n) = (part.x as usize, part.w as usize);
    let at = to as usize;
    let workers = dfv_engine::work::workers_for(part.h as usize, dfv_engine::work::DRAW_ROWS);
    #[cfg(target_arch = "x86_64")]
    let write = if n * part.h as usize >= LARGE { opaque_uncached } else { opaque };
    #[cfg(not(target_arch = "x86_64"))]
    let write = opaque;
    in_rows(part.h as usize, if n < 256 { 1 } else { workers }, &|row| {
        let y = part.y as usize + row;
        let from = &from[((y - corner.1 as usize) * w + x - corner.0 as usize) * 4..][..n * 4];
        // SAFETY: a part of the surface, which is locked; each row is one task's only.
        let to = unsafe { std::slice::from_raw_parts_mut((at + y * stride + x * 4) as *mut u8, n * 4) };
        write(from, to);
    });
}

/// So many pixels at once are written past an Intel Mac's caches.
#[cfg(target_arch = "x86_64")]
const LARGE: usize = 1 << 18;

/// `opaque` for so much that it doesn't stay in the caches anyway: not brought into them
/// first, as each line of 64 bytes is that a processor writes to. A sixth faster.
#[cfg(target_arch = "x86_64")]
pub(super) fn opaque_uncached(from: &[u8], to: &mut [u8]) {
    use std::arch::x86_64::*;
    let from = &from[..to.len()];
    let head = to.as_ptr().align_offset(16).min(to.len());
    let end = head + (to.len() - head) / 16 * 16;
    opaque(&from[..head], &mut to[..head]);
    // SAFETY: SSE2 is in every x86-64; 16 bytes at a time, all of them in both, those
    // written at a multiple of 16. They have arrived when the row is done.
    unsafe {
        let four = _mm_set1_epi32(0xff00_0000_u32 as i32);
        for i in (head..end).step_by(16) {
            let px = _mm_loadu_si128(from.as_ptr().add(i).cast());
            _mm_stream_si128(to.as_mut_ptr().add(i).cast(), _mm_or_si128(px, four));
        }
        _mm_sfence();
    }
    opaque(&from[end..], &mut to[end..]);
}

/// Pixels as they are but for the fourth byte: the buffer's is nothing's, to the
/// system it is how opaque a pixel is, in a layer that says it is opaque too (tried:
/// what is behind it shows). Four pixels at a time: half as long as one by one, which
/// the compiler gathers from single bytes.
pub(super) fn opaque(from: &[u8], to: &mut [u8]) {
    const FOUR: u128 = 0xff00_0000_ff00_0000_ff00_0000_ff00_0000;
    let rest = from.len() / 16 * 16;
    for (to, from) in to.chunks_exact_mut(16).zip(from.chunks_exact(16)) {
        let px = u128::from_le_bytes(from.try_into().unwrap_or_default()) | FOUR;
        to.copy_from_slice(&px.to_le_bytes());
    }
    for (to, from) in to[rest..].chunks_exact_mut(4).zip(from[rest..].chunks_exact(4)) {
        to.copy_from_slice(&[from[0], from[1], from[2], 255]);
    }
}

/// One more part that has changed.
pub(super) fn add(parts: &mut Vec<Rect>, new: Rect) {
    let within = |a: &Rect, b: &Rect| clip(*a, *b) == *a;
    if new.w <= 0 || new.h <= 0 || parts.iter().any(|p| within(&new, p)) {
        return;
    }
    parts.retain(|p| !within(p, &new));
    parts.push(new);
    if parts.len() > PARTS {
        let around = parts.iter().copied().reduce(|a, b| {
            let (x, y) = (a.x.min(b.x), a.y.min(b.y));
            Rect { x, y, w: (a.x + a.w).max(b.x + b.w) - x, h: (a.y + a.h).max(b.y + b.h) - y }
        });
        *parts = around.into_iter().collect();
    }
}

/// The layer of the window's view, over all of it.
pub struct Layer {
    pub(super) layer: Owned,
    pub(super) surfaces: Vec<Surface>,
    /// Which of them the layer shows.
    pub(super) shown: Option<usize>,
    size: (i32, i32),
    dpi: u32,
}

impl Layer {
    /// `view`: the window's NSView, which must outlive this. Called on the main
    /// thread, as all of it.
    ///
    /// # Safety
    /// `view` is an NSView.
    pub unsafe fn new(view: NonNull<std::ffi::c_void>) -> Option<Layer> {
        let _pool = Pool::new();
        send!(view.as_ptr(), c"setWantsLayer:", true => bool; ());
        Layer::within(send!(view.as_ptr(), c"layer"; Id))
    }

    /// In the layer `root`. (Not in its place: what a view's own layer shows is
    /// the view's to say.)
    ///
    /// # Safety
    /// `root` is null or a CALayer.
    pub(super) unsafe fn within(root: Id) -> Option<Layer> {
        const WITH_ITS_WIDTH_AND_HEIGHT: u32 = 2 | 16;
        let _pool = Pool::new();
        if root.is_null() {
            return None;
        }
        let layer = Owned::new(send!(class(c"CALayer"), c"new"; Id))?;
        let l = layer.id();
        let names = [c"contents", c"contentsGravity", c"contentsScale", c"bounds", c"position", c"onOrderIn", c"onOrderOut"];
        let names = names.map(|n| string(n.to_str().unwrap_or("")));
        let nothing: Vec<(Id, Id)> = names.iter().flatten().map(|n| (n.id(), kCFNull)).collect();
        send!(l, c"setActions:", dictionary(&nothing)?.id() => Id; ());
        send!(l, c"setOpaque:", true => bool; ());
        send!(l, c"setAutoresizingMask:", WITH_ITS_WIDTH_AND_HEIGHT => u32; ());
        // (Seen for a moment where a window that has just grown isn't drawn yet.)
        let parts = [CANVAS[0], CANVAS[1], CANVAS[2], 255].map(|v| v as f64 / 255.0);
        let canvas = Owned::new(CGColorCreate(srgb()?.id(), parts.as_ptr()))?;
        send!(l, c"setBackgroundColor:", canvas.id() => Id; ());
        send!(root, c"addSublayer:", l => Id; ());
        Some(Layer { layer, surfaces: Vec::new(), shown: None, size: (0, 0), dpi: 0 })
    }

    /// Show the back buffer with `over` (client rectangles and their pixels) on
    /// top of it. `parts` is what has changed since the last time, all of it in
    /// a new size; `dpi` is the window's. False: there was no memory for it, the
    /// screen is as it was, and what has changed is not forgotten.
    pub fn present(&mut self, buf: &BackBuffer, over: &[(Rect, Vec<u8>)], parts: &[Rect], dpi: u32) -> bool {
        let _pool = Pool::new();
        let whole = Rect { x: 0, y: 0, w: buf.w, h: buf.h };
        let resized = self.size != (buf.w, buf.h) || self.dpi != dpi;
        if !resized && parts.iter().all(|p| p.w <= 0 || p.h <= 0) {
            return true;
        }
        if self.size != (buf.w, buf.h) {
            self.surfaces.clear();
            (self.size, self.shown) = ((buf.w, buf.h), None);
        }
        for s in &mut self.surfaces {
            parts.iter().for_each(|p| add(&mut s.stale, clip(*p, whole)));
        }
        let Some(next) = self.next(whole) else { return false };
        if !self.surfaces[next].write(buf, over) {
            return false;
        }
        self.shown = Some(next);
        // SAFETY: our own layer in the view's; what it shows lives until it
        // shows something else, as it holds a count of its own.
        unsafe {
            let (l, transaction) = (self.layer.id(), class(c"CATransaction"));
            send!(transaction, c"begin"; ());
            if resized {
                self.dpi = dpi;
                self.fit();
            }
            send!(l, c"setContents:", self.surfaces[next].id() => Id; ());
            send!(transaction, c"commit"; ());
        }
        true
    }

    /// The surface to write into: one that nobody looks at.
    fn next(&mut self, whole: Rect) -> Option<usize> {
        let free = |i: &usize| Some(*i) != self.shown && !self.surfaces[*i].in_use();
        if let Some(i) = (0..self.surfaces.len()).find(free) {
            return Some(i);
        }
        if self.surfaces.len() < SURFACES {
            if let Some(s) = Surface::new(whole.w, whole.h) {
                self.surfaces.push(s);
                return Some(self.surfaces.len() - 1);
            }
        }
        // (The server is behind by two pictures: better a torn one than none.)
        (0..self.surfaces.len()).find(|i| Some(*i) != self.shown)
    }

    /// All of the view, a pixel of ours for each of the screen's, from the top
    /// left corner.
    unsafe fn fit(&self) {
        let l = self.layer.id();
        send!(l, c"setFrame:", rect_of(send!(l, c"superlayer"; Id), c"bounds") => CgRect; ());
        send!(l, c"setContentsScale:", self.dpi.max(1) as f64 / 96.0 => f64; ());
        // ("Top" is where y is largest: in a layer that is turned over, below.)
        let over: bool = send!(l, c"contentsAreFlipped"; bool);
        send!(l, c"setContentsGravity:", if over { kCAGravityBottomLeft } else { kCAGravityTopLeft } => Id; ());
    }
}

impl Drop for Layer {
    fn drop(&mut self) {
        let _pool = Pool::new();
        // SAFETY: our own layer; the surfaces go after it.
        unsafe {
            let transaction = class(c"CATransaction");
            send!(transaction, c"begin"; ());
            send!(self.layer.id(), c"removeFromSuperlayer"; ());
            send!(self.layer.id(), c"setContents:", null_mut() => Id; ());
            send!(transaction, c"commit"; ());
        }
    }
}
