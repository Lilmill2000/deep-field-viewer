//! A picture held reduced, seen finer than the level it is held at
//! (PHASE4_DESIGN 9, P4-13): the part of level 0 the view needs, read again
//! from the file on a thread of its own (`dfv-region`), kept (one region at
//! a time), and drawn from as level 0 is (halved on the fly for a level
//! between 0 and `top`). Until it is in, the held level stands in, as
//! Python shows it at every zoom.

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use dfv_engine::{RegionReader, Store};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use super::render::Rect;
use super::view::View;

/// The most bytes of level 0 a region may hold: a view needing more (one
/// just finer than a deep `top`) shows the held level instead.
pub const REGION_MAX: u64 = 128 << 20;

/// Regions read so far (the test pipe's `region_reads`).
pub static READS: AtomicU64 = AtomicU64::new(0);

/// Columns `x0..x1`, rows `y0..y1` of level 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub x0: u32,
    pub y0: u32,
    pub x1: u32,
    pub y1: u32,
}

impl Span {
    pub fn covers(&self, o: &Span) -> bool {
        self.x0 <= o.x0 && self.y0 <= o.y0 && self.x1 >= o.x1 && self.y1 >= o.y1
    }

    pub fn bytes(&self) -> u64 {
        (self.x1 - self.x0) as u64 * (self.y1 - self.y0) as u64 * 3
    }
}

/// What a view of a `w` x `h` picture held at level `top` needs of level 0
/// on `canvas` (`need`: what it shows, with a pixel round it for the
/// filters), and the region to ask for (`ask`: that with a quarter of the
/// canvas more each way, so a short pan stays inside). Both start on a
/// multiple of `2**top`, so a level halved from them is the stored one
/// exactly. None when the region would hold more than `REGION_MAX`.
pub fn wanted(v: &View, canvas: Rect, w: u32, h: u32, top: u32) -> Option<(Span, Span)> {
    let (cw, ch) = (canvas.w.max(0) as f64, canvas.h.max(0) as f64);
    if cw <= 0.0 || ch <= 0.0 || v.zoom <= 0.0 {
        return None;
    }
    let (ax, ay) = v.to_image(0.0, 0.0, cw, ch);
    let (bx, by) = v.to_image(cw, ch, cw, ch);
    let g = 1u64 << top;
    let span = |m: f64| -> Option<Span> {
        let (mx, my) = (m * cw / v.zoom, m * ch / v.zoom);
        let lo = |a: f64, mm: f64| ((a - mm - 2.0).floor().max(0.0) as u64 / g * g) as u32;
        let hi = |b: f64, mm: f64, n: u32| ((b + mm + 2.0).ceil().max(0.0) as u64).div_ceil(g).saturating_mul(g).min(n as u64) as u32;
        let s = Span { x0: lo(ax, mx), y0: lo(ay, my), x1: hi(bx, mx, w), y1: hi(by, my, h) };
        (s.x0 < s.x1 && s.y0 < s.y1).then_some(s)
    };
    let (need, ask) = (span(0.0)?, span(0.25)?);
    (ask.bytes() <= REGION_MAX).then_some((need, ask))
}

/// A region read.
pub struct Have {
    pub span: Span,
    pub rgb: Arc<Vec<u8>>,
}

impl Have {
    /// The pixel at level-0 (`x`, `y`), when the region holds it.
    pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 3]> {
        let s = &self.span;
        if !(s.x0..s.x1).contains(&x) || !(s.y0..s.y1).contains(&y) {
            return None;
        }
        let i = (((y - s.y0) * (s.x1 - s.x0) + (x - s.x0)) * 3) as usize;
        self.rgb.get(i..i + 3).map(|p| [p[0], p[1], p[2]])
    }
}

/// What a `dfv-region` thread hands back: (picture token, span, pixels).
type Done = (u64, Span, Result<Vec<u8>, String>);

/// The regions of the picture on screen.
#[derive(Default)]
pub struct Regions {
    token: u64,
    reader: Arc<Mutex<Option<Arc<RegionReader>>>>,
    /// The picture's reader can't read a region: the held level is shown.
    cant: Arc<AtomicBool>,
    pub have: Option<Have>,
    asked: Option<(Span, Arc<AtomicI32>)>,
    done: Arc<Mutex<Option<Done>>>,
    /// The last region read failed (it is not asked for again until the view moves).
    pub failed: Option<String>,
}

impl Regions {
    /// Forget everything of another picture.
    fn picture(&mut self, token: u64) {
        if self.token != token {
            if let Some((_, c)) = self.asked.take() {
                c.store(1, Ordering::Release);
            }
            *self = Regions { token, ..Regions::default() };
        }
    }

    /// The picture (its token) the regions are of.
    pub fn token(&self) -> u64 {
        self.token
    }

    pub fn cant(&self) -> bool {
        self.cant.load(Ordering::Acquire)
    }

    /// The region read for `token` that covers `need`, taking a finished
    /// read in first.
    pub fn covering(&mut self, token: u64, need: &Span) -> Option<&Have> {
        self.picture(token);
        self.take_done();
        self.have.as_ref().filter(|h| h.span.covers(need))
    }

    /// Take a finished read in: true when a new region came.
    pub fn take_done(&mut self) -> bool {
        let done = self.done.lock().unwrap_or_else(|p| p.into_inner()).take();
        let Some((token, span, got)) = done else { return false };
        if token != self.token {
            return false;
        }
        if self.asked.as_ref().is_some_and(|(s, _)| *s == span) {
            self.asked = None;
        }
        match got {
            Ok(rgb) => {
                self.have = Some(Have { span, rgb: Arc::new(rgb) });
                self.failed = None;
                true
            }
            Err(e) => {
                self.failed = Some(e);
                false
            }
        }
    }

    /// Ask for `span` of `store`'s level 0 (unless it is being read): a read
    /// asked for before is told to stop. `msg` is posted to `hwnd` when it is in.
    pub fn ask(&mut self, token: u64, store: &Arc<Store>, span: Span, hwnd: HWND, msg: u32) {
        self.picture(token);
        if self.cant() || self.asked.as_ref().is_some_and(|(s, _)| s.covers(&span)) {
            return;
        }
        if let Some((_, c)) = self.asked.take() {
            c.store(1, Ordering::Release);
        }
        // The last region goes now: the new one takes its place.
        self.have = None;
        let cancel = Arc::new(AtomicI32::new(0));
        self.asked = Some((span, cancel.clone()));
        let (reader, cant, done, store) = (self.reader.clone(), self.cant.clone(), self.done.clone(), store.clone());
        let h = hwnd.0 as isize;
        let spawned = std::thread::Builder::new().name("dfv-region".into()).spawn(move || {
            let got = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let r = {
                    let mut slot = reader.lock().unwrap_or_else(|p| p.into_inner());
                    if slot.is_none() {
                        match store.region_reader() {
                            Ok(r) => *slot = Some(Arc::new(r)),
                            Err(e) => {
                                cant.store(true, Ordering::Release);
                                return Err(e.reason);
                            }
                        }
                    }
                    slot.clone().expect("made just above")
                };
                if cancel.load(Ordering::Acquire) != 0 {
                    return Err("cancelled".into());
                }
                READS.fetch_add(1, Ordering::Relaxed);
                r.read(span.x0, span.y0, span.x1, span.y1, &cancel, dfv_engine::worker_count()).map_err(|e| e.reason)
            }))
            .unwrap_or_else(|_| Err("the region's reader failed".into()));
            if cancel.load(Ordering::Acquire) != 0 {
                return;
            }
            *done.lock().unwrap_or_else(|p| p.into_inner()) = Some((token, span, got));
            // SAFETY: posting to the viewer's window; a gone window refuses it.
            unsafe {
                let _ = PostMessageW(Some(HWND(h as *mut _)), msg, WPARAM(0), LPARAM(0));
            }
        });
        if spawned.is_err() {
            self.asked = None;
        }
    }

    /// The span being read, if one is.
    pub fn asked(&self) -> Option<Span> {
        self.asked.as_ref().map(|(s, _)| *s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wanted_covers_the_view_on_whole_groups() {
        let c = Rect { x: 0, y: 0, w: 900, h: 600 };
        // 100 % at the picture's top-left corner.
        let v = View { zoom: 1.0, cx: 450.0, cy: 300.0, fitted: false };
        let (need, ask) = wanted(&v, c, 30000, 20000, 2).unwrap();
        assert_eq!((need.x0, need.y0), (0, 0));
        assert!(need.x1 >= 900 && need.y1 >= 600 && need.x1 % 4 == 0);
        assert!(ask.covers(&need) && ask.x1 >= 900 + 225);
        // The far corner: clamped to the picture.
        let v = View { zoom: 1.0, cx: 30000.0 - 450.0, cy: 20000.0 - 300.0, fitted: false };
        let (need, _) = wanted(&v, c, 30001, 20000, 2).unwrap();
        assert_eq!((need.x1, need.y1), (30001, 20000));
        assert_eq!(need.x0 % 4, 0);
        // Too much of level 0 for one region.
        let v = View { zoom: 0.02, cx: 15000.0, cy: 10000.0, fitted: false };
        assert!(wanted(&v, c, 30000, 20000, 7).is_none());
    }
}
