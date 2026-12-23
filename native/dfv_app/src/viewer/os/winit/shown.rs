//! What a window shows: the changed parts of the back buffer, copied into the
//! memory the window system reads (softbuffer: shared memory on X11 and
//! Wayland), and only those handed over.
//!
//! On Wayland there are two of these memories in turn, and the one to write now
//! can hold what was shown the time before last: `Damage` knows what has changed
//! since. On macOS the layer of `mac_present` shows the buffer when there is one.

use std::num::NonZeroU32;
use std::sync::Arc;

use ::softbuffer::{Context, SoftBufferError, Surface};
use ::winit::event_loop::OwnedDisplayHandle;
use ::winit::window::Window;

use super::super::super::chrome::clip;
use super::super::super::render::{in_rows, BackBuffer, Rect};

/// What each of the last times changed, the newest first; None: all of it.
#[derive(Default)]
pub struct Damage(Vec<Option<Vec<Rect>>>);

/// A memory older than this is written whole.
const KEPT: usize = 4;

/// More parts than this are taken as one.
const PARTS: usize = 16;

impl Damage {
    /// What has to be written into a memory that holds what was shown `age`
    /// times ago (0: nothing of ours) when `now` changes; None: all of it.
    pub fn due(&mut self, now: Option<Vec<Rect>>, age: u8) -> Option<Vec<Rect>> {
        let mut all = now.clone();
        if age == 0 || age as usize > self.0.len() + 1 {
            all = None;
        }
        for past in self.0.iter().take((age as usize).saturating_sub(1)) {
            all = all.zip(past.as_ref()).map(|(mut a, b)| {
                a.extend(b);
                a
            });
        }
        self.0.insert(0, now);
        self.0.truncate(KEPT);
        all.map(few)
    }

    /// The memories are new ones.
    pub fn forget(&mut self) {
        self.0.clear();
    }
}

/// The same parts, or the one around them when they are many.
pub fn few(parts: Vec<Rect>) -> Vec<Rect> {
    if parts.len() <= PARTS {
        return parts;
    }
    around(&parts).into_iter().collect()
}

/// The smallest rectangle with all of `parts` in it.
pub fn around(parts: &[Rect]) -> Option<Rect> {
    parts.iter().copied().reduce(|a, b| {
        let (x, y) = (a.x.min(b.x), a.y.min(b.y));
        Rect { x, y, w: (a.x + a.w).max(b.x + b.w) - x, h: (a.y + a.h).max(b.y + b.h) - y }
    })
}

/// The connection to the window system, for every window's `Shown`.
pub type Screen = Context<OwnedDisplayHandle>;

pub struct Shown {
    #[cfg(target_os = "macos")]
    layer: Option<super::super::mac_present::Layer>,
    surface: Surface<OwnedDisplayHandle, Arc<dyn Window>>,
    size: (i32, i32),
    /// Something of this size has been shown.
    begun: bool,
    damage: Damage,
}

impl Shown {
    pub fn new(screen: &Screen, window: Arc<dyn Window>) -> Result<Shown, SoftBufferError> {
        #[cfg(target_os = "macos")]
        let layer = {
            use ::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
            match window.window_handle().map(|h| h.as_raw()) {
                // SAFETY: winit's view, which `surface` keeps longer than this.
                Ok(RawWindowHandle::AppKit(h)) => unsafe { super::super::mac_present::Layer::new(h.ns_view) },
                _ => None,
            }
        };
        Ok(Shown {
            #[cfg(target_os = "macos")]
            layer,
            surface: Surface::new(screen, window)?,
            size: (0, 0),
            begun: false,
            damage: Damage::default(),
        })
    }

    /// The memory for a window of `size`, made while there is nothing to show
    /// yet: that and its first writing take longer than the picture's copy.
    pub fn ready(&mut self, size: (i32, i32)) {
        #[cfg(target_os = "macos")]
        if self.layer.is_some() {
            return;
        }
        if self.size == size || self.resize(size).is_err() {
            return;
        }
        if let Ok(mut memory) = self.surface.buffer_mut() {
            memory.fill(0);
        }
    }

    fn resize(&mut self, size: (i32, i32)) -> Result<(), SoftBufferError> {
        let of = |n: i32| NonZeroU32::new(n.max(0) as u32);
        if let (Some(w), Some(h)) = (of(size.0), of(size.1)) {
            self.surface.resize(w, h)?;
            self.size = size;
            self.begun = false;
            self.damage.forget();
        }
        Ok(())
    }

    /// Show `buf`, which `parts` have changed in (None: all of it), with `over`
    /// (rectangles and their pixels, BGRX) on top of it, in a window at `dpi`;
    /// `just_before` it is handed over. False: there was nothing to show.
    pub fn show(
        &mut self,
        buf: &BackBuffer,
        over: &[(Rect, Vec<u8>)],
        parts: Option<Vec<Rect>>,
        dpi: u32,
        just_before: impl FnOnce(),
    ) -> Result<bool, SoftBufferError> {
        let whole = Rect { x: 0, y: 0, w: buf.w, h: buf.h };
        let inside = |parts: Vec<Rect>| -> Vec<Rect> { parts.into_iter().map(|r| clip(r, whole)).filter(|r| r.w > 0 && r.h > 0).collect() };
        let mut parts = parts.map(inside);
        #[cfg(target_os = "macos")]
        if let Some(layer) = &mut self.layer {
            // (Without memory for it the screen stays as it was, until the next time.)
            return Ok(layer.present(buf, over, parts.as_deref().unwrap_or(&[whole]), dpi));
        }
        let _ = dpi;
        if self.size != (buf.w, buf.h) {
            self.resize((buf.w, buf.h))?;
        }
        if whole.w <= 0 || whole.h <= 0 {
            return Ok(false);
        }
        if !self.begun {
            parts = None;
        }
        if parts.as_ref().is_some_and(Vec::is_empty) {
            return Ok(false);
        }
        let mut memory = self.surface.buffer_mut()?;
        let write = self.damage.due(parts.clone(), memory.age()).unwrap_or_else(|| vec![whole]);
        // SAFETY: as many pixels as the memory has, each four bytes.
        let to: &mut [u8] = unsafe { std::slice::from_raw_parts_mut(memory.as_mut_ptr().cast(), memory.len() * 4) };
        for part in write {
            copy(buf, to, part);
            for (r, px) in over {
                put(to, buf.w, *r, px, part);
            }
        }
        let changed: Vec<_> = parts.map_or_else(|| vec![whole], few).into_iter().filter_map(theirs).collect();
        just_before();
        memory.present_with_damage(&changed)?;
        self.begun = true;
        Ok(true)
    }
}

/// `part` of `buf` into `to`, a memory as big. One thread for each 4 MB: a core
/// reads and writes that in half a millisecond.
fn copy(buf: &BackBuffer, to: &mut [u8], part: Rect) {
    let (from, stride, n) = (buf.bytes(), buf.w as usize * 4, part.w as usize * 4);
    assert!(from.len() == to.len());
    let base = to.as_mut_ptr() as usize;
    let threads = dfv_engine::work::workers_for(n * part.h as usize, 4 << 20);
    in_rows(part.h as usize, threads, &|y| {
        let at = (part.y as usize + y) * stride + part.x as usize * 4;
        let row = &from[at..at + n];
        // SAFETY: `to` is as long as `from`, and each row is one thread's only.
        unsafe { std::slice::from_raw_parts_mut((base + at) as *mut u8, n) }.copy_from_slice(row);
    });
}

fn theirs(r: Rect) -> Option<::softbuffer::Rect> {
    let (width, height) = (NonZeroU32::new(r.w as u32)?, NonZeroU32::new(r.h as u32)?);
    Some(::softbuffer::Rect { x: r.x as u32, y: r.y as u32, width, height })
}

/// `px`, the pixels of `at`, into `to`, whose rows are `w` pixels: only within `part`.
fn put(to: &mut [u8], w: i32, at: Rect, px: &[u8], part: Rect) {
    let r = clip(at, part);
    if r.w == 0 || r.h == 0 {
        return;
    }
    let n = r.w as usize * 4;
    for y in r.y..r.y + r.h {
        let i = (y as usize * w as usize + r.x as usize) * 4;
        let j = ((y - at.y) as usize * at.w as usize + (r.x - at.x) as usize) * 4;
        to[i..i + n].copy_from_slice(&px[j..j + n]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }

    /// Two memories in turn, as Wayland has them, and one, as X11: each shows
    /// after every time what one painted whole would.
    #[test]
    fn a_memory_gets_what_it_missed() {
        for memories in [1usize, 2, 3] {
            let (w, h) = (7usize, 5usize);
            let mut picture = vec![0u32; w * h];
            // (what it holds, when it was last shown)
            let mut held = vec![(vec![u32::MAX; w * h], 0u32); memories];
            let mut damage = Damage::default();
            let mut seed = 1u32;
            let mut any = |n: i32| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 16) as i32 % n
            };
            for time in 1..200u32 {
                let parts: Vec<Rect> = (0..1 + any(3))
                    .map(|_| {
                        let (x, y) = (any(w as i32), any(h as i32));
                        r(x, y, 1 + any(w as i32 - x), 1 + any(h as i32 - y))
                    })
                    .collect();
                let all = any(10) == 0;
                for p in if all { vec![r(0, 0, w as i32, h as i32)] } else { parts.clone() } {
                    for y in p.y..p.y + p.h {
                        picture[y as usize * w + p.x as usize..][..p.w as usize].fill(time);
                    }
                }
                let (memory, shown) = &mut held[time as usize % memories];
                let age = if *shown == 0 { 0 } else { (time - *shown) as u8 };
                let write = damage.due((!all).then_some(parts), age).unwrap_or_else(|| vec![r(0, 0, w as i32, h as i32)]);
                for p in write {
                    for y in p.y..p.y + p.h {
                        let i = y as usize * w + p.x as usize;
                        memory[i..i + p.w as usize].copy_from_slice(&picture[i..i + p.w as usize]);
                    }
                }
                *shown = time;
                assert_eq!(*memory, picture, "{memories} memories, time {time}");
            }
        }
    }

    #[test]
    fn many_parts_are_one() {
        let parts: Vec<Rect> = (0..40).map(|i| r(i, 2 * i, 3, 4)).collect();
        assert_eq!(few(parts.clone()), [r(0, 0, 42, 82)]);
        assert_eq!(few(parts[..16].to_vec()), parts[..16]);
        assert_eq!(around(&[]), None);
        let mut damage = Damage::default();
        assert_eq!(damage.due(Some(vec![]), 0), None);
        assert_eq!(damage.due(Some(vec![r(1, 1, 2, 2)]), 1), Some(vec![r(1, 1, 2, 2)]));
        // Older than what is kept, or new: all of it.
        assert_eq!(damage.due(Some(vec![]), 9), None);
        damage.forget();
        assert_eq!(damage.due(Some(vec![r(1, 1, 2, 2)]), 2), None);
    }

    #[test]
    fn a_part_is_copied_and_nothing_else() {
        let mut buf = BackBuffer::new(9, 40).unwrap();
        buf.pixels().iter_mut().enumerate().for_each(|(i, b)| *b = i as u8 | 1);
        let mut to = vec![0u8; 9 * 40 * 4];
        copy(&buf, &mut to, r(2, 3, 5, 30));
        for (i, b) in to.iter().enumerate() {
            let (x, y) = (i / 4 % 9, i / 36);
            assert_eq!(*b, if (2..7).contains(&x) && (3..33).contains(&y) { i as u8 | 1 } else { 0 });
        }
    }

    #[test]
    fn what_lies_on_top_is_cut_to_the_part() {
        let mut to = vec![0u8; 6 * 4 * 4];
        let px: Vec<u8> = (0..3 * 3).flat_map(|i| [i as u8 + 1; 4]).collect();
        put(&mut to, 6, r(2, 1, 3, 3), &px, r(3, 0, 3, 3));
        let row = |y: usize| to[y * 24..(y + 1) * 24].iter().step_by(4).copied().collect::<Vec<_>>();
        assert_eq!([row(0), row(1), row(2), row(3)], [[0; 6], [0, 0, 0, 2, 3, 0], [0, 0, 0, 5, 6, 0], [0; 6]]);
        put(&mut to, 6, r(0, 0, 1, 1), &[9; 4], r(3, 0, 3, 3));
        assert_eq!(to[0], 0);
    }
}
