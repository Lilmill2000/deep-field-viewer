//! Where decoded rows go (design §3.2): the `RowSink` trait, `Frame` (the
//! held picture, Python's `levels[0]`) and `Upright` (rows of a picture
//! stored turned or mirrored, put where turning it upright puts them).

use std::alloc::{alloc_zeroed, dealloc, Layout};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use crate::error::Error;
use crate::messages;

/// Receives decoded rows of the *upright* picture, 8-bit RGB.
pub trait RowSink: Sync {
    /// Rows from `y0` on: `rows` holds them `stride` bytes apart, `width * 3`
    /// bytes used of each (the last may end there). Called from any pool
    /// thread, in any order, unless `in_order()` is true.
    ///
    /// A sink that is not a Frame may be given rows again from the top when
    /// a load falls back to another reader part-way (a JPEG with restart
    /// markers whose parallel decode gives up; a Frame is blanked instead).
    fn put(&self, y0: u32, rows: &[u8], stride: usize) -> Result<(), Error>;
    /// Somewhere to decode rows `y0..y1` in place, when the sink holds the
    /// picture. The engine asks for each row range at most once and never
    /// overlapping.
    fn direct(&self, _y0: u32, _y1: u32) -> Option<RowsMut<'_>> {
        None
    }
    /// Rows must arrive top to bottom (a streaming encoder). Default false.
    fn in_order(&self) -> bool {
        false
    }
    /// The bands may come in the spread order (PHASE4_DESIGN 8.1). Default:
    /// unless they must arrive in order (a test sink that takes them one at
    /// a time may say yes all the same).
    fn spread_ok(&self) -> bool {
        !self.in_order()
    }
    /// The sink as a `Frame`, when it is one. A picture stored turned is
    /// decoded into a Frame (design §3.2); Phase 1 has no other sink for it.
    fn as_frame(&self) -> Option<&Frame> {
        None
    }
    /// A coarse look at the picture (`Status::coarse`) has just been made;
    /// the decode goes on when this returns. Default: nothing (a test sink
    /// holds the load here, so the look can be watched).
    fn coarse_shown(&self) {}
    /// Rows `y0..y1` are in without being written (the sink's frame is the
    /// file's mapping, `Plan::View`), and their band is about to be marked
    /// done. Default: nothing (a test sink waits here, as it does before
    /// each band it is given, so the bands can be watched arriving).
    fn pace(&self, _y0: u32, _y1: u32) {}
}

/// Rows to decode into: `data` holds them `stride` bytes apart.
pub struct RowsMut<'a> {
    pub data: &'a mut [u8],
    pub stride: usize,
}

/// The number of rows `len` bytes hold, `stride` apart with `row` used of each.
pub(crate) fn rows_in(len: usize, row: usize, stride: usize) -> usize {
    if len < row || stride == 0 {
        0
    } else {
        (len - row) / stride + 1
    }
}

/// The held picture: `width * height * 3` bytes of 8-bit RGB, rows packed.
///
/// The memory comes zeroed and lazily from the OS (`alloc_zeroed`, as numpy's
/// `zeros`, imaging.py:1309): no page is touched until a row is written.
/// Each row may be written once, through `put` or `direct`; a second write of
/// a row is refused, which is what lets threads write different rows at once.
///
/// The bytes are the frame's own (`new`) or someone else's (`over`: the
/// viewer's named section, PHASE3_DESIGN §13.2, which a second process can
/// map without a copy), or a read-only file mapping that already holds the
/// picture (`view`: an uncompressed RGB TIFF, PHASE4_DESIGN 6.1), whose rows
/// are all in from the start and are never written.
pub struct Frame {
    width: u32,
    height: u32,
    ptr: NonNull<u8>,
    len: usize,
    /// One flag per row: handed out to a writer.
    claimed: Vec<AtomicBool>,
    /// None: `ptr` is the global allocator's (`new`). Some: what keeps the
    /// external bytes alive (`over`, `view`); dropped with the frame.
    backing: Option<Box<dyn std::any::Any + Send + Sync>>,
    /// The bytes are a read-only view of a file (`view`).
    read_only: bool,
    /// The bytes are a scratch file's mapping (`spill`): rows written and
    /// used may leave the working set (`release_rows`).
    spill: bool,
    /// `view` only: the rows `keep_only` keeps in the working set now, as
    /// `y0 << 32 | y1` (0: none).
    kept: AtomicU64,
    /// Dropped after the bytes, as it is the last field (`gone`).
    gone: Arc<()>,
}

// SAFETY: the bytes are only written through rows claimed once each (an
// atomic swap), so no two threads ever write the same bytes; reading needs
// `&mut self` (or the unsafe `rows_shared`).
unsafe impl Send for Frame {}
unsafe impl Sync for Frame {}

impl Frame {
    /// A black `w` x `h` picture. No pixels: the "no pixels" ValueError.
    /// Not enough memory: `ErrorKind::Memory`, never an abort.
    pub fn new(w: u32, h: u32) -> Result<Frame, Error> {
        if w == 0 || h == 0 {
            return Err(Error::value(messages::NO_PIXELS));
        }
        let no_memory = || Error::memory(messages::NO_MEMORY_TO_READ);
        let len = (w as usize)
            .checked_mul(h as usize)
            .and_then(|n| n.checked_mul(3))
            .filter(|&n| n <= isize::MAX as usize)
            .ok_or_else(no_memory)?;
        let layout = Layout::array::<u8>(len).map_err(|_| no_memory())?;
        let _held = crate::room::beside(len);
        // SAFETY: `layout` has a non-zero size (w, h >= 1).
        let ptr = NonNull::new(unsafe { alloc_zeroed(layout) }).ok_or_else(no_memory)?;
        let mut claimed = Vec::new();
        if claimed.try_reserve_exact(h as usize).is_err() {
            // SAFETY: allocated just above with this layout.
            unsafe { dealloc(ptr.as_ptr(), layout) };
            return Err(no_memory());
        }
        claimed.resize_with(h as usize, || AtomicBool::new(false));
        Ok(Frame { width: w, height: h, ptr, len, claimed, backing: None, read_only: false, spill: false, kept: AtomicU64::new(0), gone: Arc::default() })
    }

    /// A black `w` x `h` picture in bytes the frame does not own: `ptr` and
    /// the `w * h * 3` bytes after it, kept alive by `keep` (dropped with the
    /// frame). The rules of `new` hold: no pixels is the "no pixels"
    /// ValueError, too many is `ErrorKind::Memory`.
    ///
    /// # Safety
    /// `ptr` must point to `w * h * 3` writable bytes, all zero, that stay
    /// valid while `keep` lives, and that nothing but this frame writes (or
    /// reads while a load may write them) for as long as the frame lives.
    pub unsafe fn over(ptr: NonNull<u8>, w: u32, h: u32, keep: Box<dyn std::any::Any + Send + Sync>) -> Result<Frame, Error> {
        if w == 0 || h == 0 {
            return Err(Error::value(messages::NO_PIXELS));
        }
        let no_memory = || Error::memory(messages::NO_MEMORY_TO_READ);
        let len = (w as usize)
            .checked_mul(h as usize)
            .and_then(|n| n.checked_mul(3))
            .filter(|&n| n <= isize::MAX as usize)
            .ok_or_else(no_memory)?;
        let mut claimed = Vec::new();
        claimed.try_reserve_exact(h as usize).map_err(|_| no_memory())?;
        claimed.resize_with(h as usize, || AtomicBool::new(false));
        Ok(Frame { width: w, height: h, ptr, len, claimed, backing: Some(keep), read_only: false, spill: false, kept: AtomicU64::new(0), gone: Arc::default() })
    }

    /// The `w` x `h` picture that `ptr` and the `w * h * 3` bytes after it
    /// already hold, read-only (a view of a file's mapping, kept alive by
    /// `keep`: PHASE4_DESIGN 6.1). Every row is taken from the start, so no
    /// load can write one (`put` and `direct` refuse); the load marks its
    /// bands done at once (`Plan::View`). The rules of `new` hold for the size.
    ///
    /// # Safety
    /// `ptr` must point to `w * h * 3` readable bytes that stay valid and
    /// unchanged while `keep` lives.
    pub unsafe fn view(ptr: NonNull<u8>, w: u32, h: u32, keep: Box<dyn std::any::Any + Send + Sync>) -> Result<Frame, Error> {
        // SAFETY: passed on; no row of it is ever written (all claimed below).
        let mut f = unsafe { Frame::over(ptr, w, h, keep) }?;
        for c in &f.claimed {
            c.store(true, Ordering::Relaxed);
        }
        f.read_only = true;
        Ok(f)
    }

    /// A black `w` x `h` picture in a scratch file's writable mapping, kept
    /// alive by `keep` (P4-13: a whole-file decoder's own frame for a picture
    /// held reduced, whose pages are the file's, not the process's commit).
    /// As `over`, and its rows may be let go of (`release_rows`).
    ///
    /// # Safety
    /// As `over`.
    pub(crate) unsafe fn spill(ptr: NonNull<u8>, w: u32, h: u32, keep: Box<dyn std::any::Any + Send + Sync>) -> Result<Frame, Error> {
        // SAFETY: passed on.
        let mut f = unsafe { Frame::over(ptr, w, h, keep) }?;
        f.spill = true;
        Ok(f)
    }

    /// Write rows `y0..` from `rows` (packed, `width * 3` bytes a row) over
    /// whatever they hold, written before or not (P4-13: the reduced level a
    /// `LevelSink` makes, whose rows come again when a load starts again).
    ///
    /// # Safety
    /// No other thread may write or read rows `y0..y0 + n` while this runs.
    pub(crate) unsafe fn write_rows(&self, y0: u32, rows: &[u8]) -> Result<(), Error> {
        let row = self.stride();
        let n = rows.len() / row.max(1);
        if row == 0 || rows.len() % row != 0 || y0 as u64 + n as u64 > self.height as u64 || self.read_only {
            return Err(Error::internal(format!("rows from {y0} can't be written over")));
        }
        let y1 = y0 + n as u32;
        for y in y0..y1 {
            self.claimed[y as usize].store(true, Ordering::Release);
        }
        // SAFETY: inside the frame (checked); the caller writes these rows alone.
        unsafe { self.claimed_rows(y0, y1) }.copy_from_slice(rows);
        Ok(())
    }

    /// Alive for as long as the frame's bytes are. (An `Arc<Frame>`'s own count is 0
    /// before they are given back, and for 300 MB that takes a busy PC tens of ms.)
    pub fn gone(&self) -> Weak<()> {
        Arc::downgrade(&self.gone)
    }

    /// Whether the frame is a read-only view of a file (`view`).
    pub fn is_view(&self) -> bool {
        self.read_only
    }

    /// The first byte of the picture (to tell which bytes a frame shows).
    pub fn as_ptr(&self) -> *const u8 {
        self.ptr.as_ptr()
    }

    /// A view's rows `y0..y1` leave the process's working set: they stay in
    /// the file cache, and come back (a soft fault) when read again.
    /// `VirtualUnlock` on pages that are not locked does that ("releases the
    /// pages from the process's working set", its documentation). Only the
    /// pages wholly inside the rows go; nothing happens for a frame that is
    /// not a view (its pages are its own: they would go to the page file).
    pub fn release_rows(&self, y0: u32, y1: u32) {
        if !self.read_only && !self.spill {
            return;
        }
        let (y0, y1) = (y0.min(self.height), y1.min(self.height));
        if y0 >= y1 {
            return;
        }
        let stride = self.stride();
        let start = self.ptr.as_ptr() as usize + y0 as usize * stride;
        let end = self.ptr.as_ptr() as usize + y1 as usize * stride;
        let page = crate::sys::page();
        let (a, b) = (start.div_ceil(page) * page, end / page * page);
        if a >= b {
            return;
        }
        #[cfg(windows)]
        {
            use windows::Win32::System::Memory::VirtualUnlock;
            // SAFETY: a..b lies inside the view `keep` holds mapped; unlocking
            // pages that are not locked only takes them out of the working
            // set (it reports ERROR_NOT_LOCKED, which is expected here).
            let _ = unsafe { VirtualUnlock(a as *const std::ffi::c_void, b - a) };
        }
        #[cfg(not(windows))]
        // SAFETY: a..b lies inside the mapping of a file that `keep` holds.
        unsafe {
            crate::sys::drop_pages(a as *const u8, b - a);
        }
    }

    /// Whether a frame in a file still holds what it did; if not, the picture
    /// made of it is to be thrown away. In a scratch file (`spill`) a page may
    /// not reach the disk (it filled up after all, or is failing): a Memory
    /// error. The picture's own file (a view) may be cut short, or its drive go.
    pub fn kept(&self) -> Result<(), Error> {
        if crate::sys::broken(self.as_ptr()) {
            return Err(if self.spill { Error::memory(messages::NO_MEMORY_TO_READ) } else { crate::mapped::lost_error() });
        }
        Ok(())
    }

    /// A view's rows `y0..y1` are what is drawn now: the rows kept before
    /// (the last call's) that are not among them are released
    /// (`release_rows`), and these are kept. Nothing for a frame that is not
    /// a view. (PHASE4_DESIGN 6.1: rows read at 100 % leave the working set
    /// once the view has moved on.)
    pub fn keep_only(&self, y0: u32, y1: u32) {
        if !self.read_only {
            return;
        }
        let new = if y0 < y1 { (y0 as u64) << 32 | y1 as u64 } else { 0 };
        let old = self.kept.swap(new, Ordering::AcqRel);
        if old == 0 {
            return;
        }
        let (o0, o1) = ((old >> 32) as u32, old as u32);
        if new == 0 {
            self.release_rows(o0, o1);
            return;
        }
        if o0 < y0 {
            self.release_rows(o0, o1.min(y0));
        }
        if o1 > y1 {
            self.release_rows(o0.max(y1), o1);
        }
    }

    /// What keeps the bytes of a frame made by `over` alive (to downcast);
    /// None for a frame that owns its bytes.
    pub fn backing(&self) -> Option<&(dyn std::any::Any + Send + Sync)> {
        self.backing.as_deref()
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    /// Bytes from one row to the next: `width * 3`.
    pub fn stride(&self) -> usize {
        self.width as usize * 3
    }

    /// Every pixel, row after row. `&mut self`: no load can be writing.
    pub fn rows(&mut self) -> &[u8] {
        // SAFETY: `ptr` holds `len` initialised (zeroed) bytes; `&mut self`
        // rules out a writer.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }

    /// Every pixel, while others may hold the frame.
    ///
    /// # Safety
    /// No row may be being written while the slice lives: call it after the
    /// load that writes the frame has finished (`Status::wait`).
    pub unsafe fn rows_shared(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }

    /// Rows `y0..y1`, read while the load may still be writing other rows
    /// (an export that follows the load, PHASE2_DESIGN §6). Empty when the
    /// range is outside the picture.
    ///
    /// # Safety
    /// No row of `y0..y1` may be being written while the slice lives: their
    /// bands have been marked done (`Status::band_done`, which orders the
    /// load's writes before this read). A road that then gives up and draws
    /// them again (`Status::resets` goes up) makes what was read worthless;
    /// the caller must check for that and throw it away.
    pub unsafe fn rows_at(&self, y0: u32, y1: u32) -> &[u8] {
        if y0 >= y1 || y1 > self.height {
            return &[];
        }
        let stride = self.stride();
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr().add(y0 as usize * stride), (y1 - y0) as usize * stride) }
    }

    /// Rows `y0..y1`, when every band they are in is complete
    /// (`status.band_done`; the engine marks a band only after every row of
    /// it is in the frame, and that mark orders the load's writes before
    /// this read). None when the range is empty, outside the picture, or
    /// any of its bands is still to come. This is how the viewer reads
    /// while the load writes other bands (PHASE3_DESIGN §5.1).
    ///
    /// `status` must be the status of the load that writes this frame.
    /// A road that gives up part-way draws its rows again (`status.resets()`
    /// goes up, and its bands are no longer done): the caller reads
    /// `resets()` before and after, and throws away what it drew from rows
    /// read across a change.
    pub fn ready_rows(&self, status: &crate::store::Status, y0: u32, y1: u32) -> Option<&[u8]> {
        let band_h = status.band_h();
        if y0 >= y1 || y1 > self.height || band_h == 0 {
            return None;
        }
        let (b0, b1) = ((y0 / band_h) as usize, ((y1 - 1) / band_h) as usize);
        if !(b0..=b1).all(|b| status.band_done(b)) {
            return None;
        }
        // SAFETY: every band of y0..y1 is done, so no writer holds these rows
        // (the engine writes a row once, before its band is marked).
        Some(unsafe { self.rows_at(y0, y1) })
    }

    /// The pixels as a Vec, without a copy (with one for a frame made by
    /// `over`, whose bytes are not the allocator's; an empty Vec when there
    /// is no memory for it).
    pub fn into_vec(mut self) -> Vec<u8> {
        if self.backing.is_some() {
            let mut v = Vec::new();
            if v.try_reserve_exact(self.len).is_ok() {
                v.extend_from_slice(self.rows());
            }
            return v;
        }
        let me = std::mem::ManuallyDrop::new(self);
        // SAFETY: allocated by the global allocator as `[u8; len]`, which is
        // the layout a Vec<u8> of capacity `len` has; ownership moves to the Vec.
        let v = unsafe { Vec::from_raw_parts(me.ptr.as_ptr(), me.len, me.len) };
        // SAFETY: `claimed` is read out once, and `me` is never dropped.
        drop(unsafe { std::ptr::read(&me.claimed) });
        // SAFETY: likewise.
        drop(unsafe { std::ptr::read(&me.gone) });
        v
    }

    /// Claim rows `y0..y1` for one writer; false (nothing claimed) when any
    /// of them was handed out before or the range is outside the picture.
    fn claim(&self, y0: u32, y1: u32) -> bool {
        if y0 > y1 || y1 > self.height {
            return false;
        }
        for y in y0..y1 {
            if self.claimed[y as usize].swap(true, Ordering::AcqRel) {
                for back in y0..y {
                    self.claimed[back as usize].store(false, Ordering::Release);
                }
                return false;
            }
        }
        true
    }

    /// Forget what a load that gave up wrote: every row handed out is made
    /// black again and may be written once more (Python's next road writes
    /// over `levels[0]` from the top, imaging.py:1743-1758). Rows never
    /// handed out are still the zero pages they came as and are not touched.
    ///
    /// # Safety
    /// Nothing may be writing to the frame, or hold rows of it (`RowsMut`,
    /// an `Upright` over it), while this runs: call it after every task of
    /// the failed load has ended.
    pub(crate) unsafe fn start_again(&self) {
        if self.read_only {
            // A view is never written: nothing to make black (and it can't be).
            return;
        }
        for y in 0..self.height {
            if self.claimed[y as usize].load(Ordering::Acquire) {
                // SAFETY: no writer holds row y (the caller's promise), so
                // this is the only reference to its bytes.
                unsafe { self.claimed_rows(y, y + 1) }.fill(0);
                self.claimed[y as usize].store(false, Ordering::Release);
            }
        }
    }

    /// Bytes of rows `y0..y1`, which the caller has claimed.
    ///
    /// # Safety
    /// Rows `y0..y1` must be claimed by the caller, inside the picture, and
    /// not handed out again while the slice lives.
    unsafe fn claimed_rows(&self, y0: u32, y1: u32) -> &mut [u8] {
        let stride = self.stride();
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr().add(y0 as usize * stride), (y1 - y0) as usize * stride) }
    }

    /// Half-size copies of the picture, levels 1 to `deepest` (level k is the
    /// picture halved k times, odd rows and columns dropped), each pixel the
    /// rounded 2x2 mean, as Python's `_half` (imaging.py:297-315; design §3.1).
    /// The viewer builds them; the engine never does during a load.
    pub fn build_levels(&mut self, deepest: u32) -> Result<Vec<Level>, Error> {
        let (fw, fh) = (self.width, self.height);
        let mut levels: Vec<Level> = Vec::new();
        for _ in 0..deepest {
            let (src, sw, sh) = match levels.last() {
                Some(l) => (&l.data[..], l.width, l.height),
                None => (self.rows() as &[u8], fw, fh),
            };
            let (w, h) = (sw / 2, sh / 2);
            if w == 0 || h == 0 {
                break;
            }
            let mut data = Vec::new();
            data.try_reserve_exact(w as usize * h as usize * 3)
                .map_err(|_| Error::memory(messages::NO_MEMORY_TO_READ))?;
            data.resize(w as usize * h as usize * 3, 0);
            dfv_core::api::half_rgb8(src, sw as usize * 3, w, h, &mut data, w as usize * 3)
                .map_err(|e| Error::internal(e.message))?;
            levels.push(Level { width: w, height: h, data });
        }
        Ok(levels)
    }
}

impl Drop for Frame {
    fn drop(&mut self) {
        if self.backing.is_some() {
            // Not ours: `backing` lets the bytes go when it drops (after this).
            return;
        }
        // SAFETY: allocated in `new` with exactly this layout.
        unsafe { dealloc(self.ptr.as_ptr(), Layout::array::<u8>(self.len).unwrap()) };
    }
}

impl RowSink for Frame {
    fn put(&self, y0: u32, rows: &[u8], stride: usize) -> Result<(), Error> {
        let row = self.stride();
        if stride < row {
            return Err(Error::internal(format!("rows {stride} bytes apart are shorter than a row of {row} bytes")));
        }
        let n = rows_in(rows.len(), row, stride) as u64;
        let y1 = y0 as u64 + n;
        if y1 > self.height as u64 || !self.claim(y0, y1 as u32) {
            return Err(Error::internal(format!(
                "rows {y0} to {y1} can't be written: outside the picture or written before"
            )));
        }
        // SAFETY: rows y0..y1 were claimed just now, by this call only.
        let out = unsafe { self.claimed_rows(y0, y1 as u32) };
        if stride == row {
            out.copy_from_slice(&rows[..out.len()]);
        } else {
            for (i, dst) in out.chunks_exact_mut(row).enumerate() {
                dst.copy_from_slice(&rows[i * stride..i * stride + row]);
            }
        }
        Ok(())
    }

    fn direct(&self, y0: u32, y1: u32) -> Option<RowsMut<'_>> {
        if !self.claim(y0, y1) {
            return None;
        }
        // SAFETY: rows y0..y1 were claimed just now, for this RowsMut only.
        let data = unsafe { self.claimed_rows(y0, y1) };
        Some(RowsMut { data, stride: self.stride() })
    }

    fn as_frame(&self) -> Option<&Frame> {
        Some(self)
    }
}

/// A zoom level built by `Frame::build_levels`.
pub struct Level {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// Where stored pixel (`y`, `x`) of a `w` x `h` picture goes when turned
/// upright for EXIF orientation `turn`: the inverse of `formats.upright`
/// (formats.py:269-278), as (row, column) of the upright picture.
pub fn upright_at(turn: u8, y: u32, x: u32, w: u32, h: u32) -> (u32, u32) {
    match turn {
        2 => (y, w - 1 - x),
        3 => (h - 1 - y, w - 1 - x),
        4 => (h - 1 - y, x),
        5 => (x, y),
        6 => (x, h - 1 - y),
        7 => (w - 1 - x, h - 1 - y),
        8 => (w - 1 - x, y),
        _ => (y, x),
    }
}

/// The upright size of a `w` x `h` picture stored with orientation `turn`.
pub fn upright_size(turn: u8, w: u32, h: u32) -> (u32, u32) {
    if (5..=8).contains(&turn) {
        (h, w)
    } else {
        (w, h)
    }
}

/// A sink for the rows of a picture *as stored* (orientation `turn`), which
/// puts each pixel where turning the picture upright puts it, in `frame`
/// (Python writes into `_upright(levels[0], {6: 8, 8: 6}.get(turn, turn))`,
/// imaging.py:1586, 1789, 1884, which is the same thing).
///
/// It takes every row of the frame for itself when made; each stored row
/// may be put once. `direct` is None: a stored row is an upright column for
/// turns 5 to 8.
pub struct Upright<'a> {
    frame: &'a Frame,
    turn: u8,
    stored_w: u32,
    stored_h: u32,
    claimed: Vec<AtomicBool>,
}

impl<'a> Upright<'a> {
    /// `frame` must be the upright size of a `stored_w` x `stored_h` picture
    /// and must not have had any row written.
    pub fn new(frame: &'a Frame, turn: u8, stored_w: u32, stored_h: u32) -> Result<Upright<'a>, Error> {
        if !(1..=8).contains(&turn) {
            return Err(Error::internal(format!("orientation {turn} is not one of 1 to 8")));
        }
        if upright_size(turn, stored_w, stored_h) != (frame.width, frame.height) {
            return Err(Error::internal(format!(
                "a {stored_w} x {stored_h} picture with orientation {turn} does not fit a {} x {} frame",
                frame.width, frame.height
            )));
        }
        if !frame.claim(0, frame.height) {
            return Err(Error::internal("the frame already has rows written"));
        }
        let mut claimed = Vec::new();
        claimed.try_reserve_exact(stored_h as usize).map_err(|_| Error::memory(messages::NO_MEMORY_TO_READ))?;
        claimed.resize_with(stored_h as usize, || AtomicBool::new(false));
        Ok(Upright { frame, turn, stored_w, stored_h, claimed })
    }

    /// `put`; an error soon after `stop` is set, and the frame is worth nothing then.
    ///
    /// Of a picture turned a quarter some columns at a time: a stored row goes to as
    /// many rows of the frame as it has pixels, each in a page of its own (that of a
    /// scratch file has to be made first: 6,000 of them took 65 ms on a small ARM
    /// machine, P6-L7), and a cache holds only so many.
    pub(crate) fn put_or_stop(&self, y0: u32, rows: &[u8], stride: usize, stop: &AtomicI32) -> Result<(), Error> {
        let row = self.stored_w as usize * 3;
        if stride < row {
            return Err(Error::internal(format!("rows {stride} bytes apart are shorter than a row of {row} bytes")));
        }
        let n = rows_in(rows.len(), row, stride) as u64;
        let y1 = y0 as u64 + n;
        if y1 > self.stored_h as u64 {
            return Err(Error::internal(format!("rows {y0} to {y1} are outside the picture")));
        }
        for y in y0..y1 as u32 {
            if self.claimed[y as usize].swap(true, Ordering::AcqRel) {
                return Err(Error::internal(format!("row {y} was written before")));
            }
        }
        let base = self.frame.ptr.as_ptr();
        // Where a pixel goes, in bytes of the frame: both ways are straight lines.
        let at = |y: u32, x: u32| {
            let (uy, ux) = upright_at(self.turn, y, x, self.stored_w, self.stored_h);
            uy as isize * self.frame.stride() as isize + ux as isize * 3
        };
        let on = if self.stored_w > 1 { at(0, 1) - at(0, 0) } else { 0 };
        let columns = if self.turn > 4 { 64 } else { self.stored_w };
        for x0 in (0..self.stored_w).step_by(columns as usize) {
            if stop.load(Ordering::Relaxed) != 0 {
                return Err(Error::cancelled());
            }
            let x1 = self.stored_w.min(x0 + columns);
            for (i, y) in (y0..y1 as u32).enumerate() {
                let src = &rows[i * stride + x0 as usize * 3..i * stride + x1 as usize * 3];
                let first = at(y, x0);
                for (k, px) in src.chunks_exact(3).enumerate() {
                    // SAFETY: the place is that of (y, x0 + k), inside the frame
                    // (upright_at maps the stored picture onto the frame's size,
                    // checked in `new`), the frame is all ours (claimed in `new`),
                    // and each stored pixel maps to its own upright pixel, written
                    // by the one caller that claimed stored row y.
                    unsafe { std::ptr::copy_nonoverlapping(px.as_ptr(), base.offset(first + k as isize * on), 3) };
                }
            }
        }
        Ok(())
    }
}

impl RowSink for Upright<'_> {
    fn put(&self, y0: u32, rows: &[u8], stride: usize) -> Result<(), Error> {
        self.put_or_stop(y0, rows, stride, &AtomicI32::new(0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bytes someone else owns, and whether they have been let go.
    struct Outside {
        bytes: Box<[u8]>,
        gone: std::sync::Arc<AtomicBool>,
    }

    impl Drop for Outside {
        fn drop(&mut self) {
            self.gone.store(true, Ordering::Release);
        }
    }

    #[test]
    fn frame_over_outside_bytes() {
        let gone = std::sync::Arc::new(AtomicBool::new(false));
        let mut keep = Box::new(Outside { bytes: vec![0u8; 4 * 3 * 3].into_boxed_slice(), gone: gone.clone() });
        let ptr = NonNull::new(keep.bytes.as_mut_ptr()).unwrap();
        // SAFETY: 36 zeroed bytes, alive while `keep` is, written by the frame only.
        let mut f = unsafe { Frame::over(ptr, 4, 3, keep) }.unwrap();
        assert_eq!((f.width(), f.height(), f.stride()), (4, 3, 12));
        assert!(f.backing().is_some_and(|b| b.is::<Outside>()));
        f.put(1, &[7u8; 12], 12).unwrap();
        assert!(f.put(1, &[8u8; 12], 12).is_err(), "a row is written once");
        {
            let rows = f.direct(2, 3).unwrap();
            rows.data.fill(9);
        }
        let mut want = vec![0u8; 12];
        want.extend([7u8; 12]);
        want.extend([9u8; 12]);
        assert_eq!(f.rows(), &want[..]);
        // SAFETY: nothing writes the frame now.
        unsafe { f.start_again() };
        assert!(f.rows().iter().all(|&b| b == 0));
        f.put(0, &[5u8; 36], 12).unwrap();
        assert!(!gone.load(Ordering::Acquire));
        // into_vec copies (the bytes are not the allocator's), then lets them go.
        assert_eq!(f.into_vec(), vec![5u8; 36]);
        assert!(gone.load(Ordering::Acquire));
        let gone2 = std::sync::Arc::new(AtomicBool::new(false));
        let mut keep = Box::new(Outside { bytes: vec![0u8; 3].into_boxed_slice(), gone: gone2.clone() });
        let ptr = NonNull::new(keep.bytes.as_mut_ptr()).unwrap();
        // SAFETY: as above.
        let f = unsafe { Frame::over(ptr, 1, 1, keep) }.unwrap();
        drop(f);
        assert!(gone2.load(Ordering::Acquire), "dropping the frame drops what keeps its bytes");
        assert!(Frame::new(2, 2).unwrap().backing().is_none());
        // SAFETY: no bytes are touched for an empty picture.
        let e = unsafe { Frame::over(NonNull::dangling(), 0, 5, Box::new(())) }.err().unwrap();
        assert_eq!(e.kind, crate::ErrorKind::Value);
    }

    /// A 3 x 2 stored picture: pixel (y, x) is (v, v + 10, v + 20) with v = 3y + x + 1.
    fn stored() -> Vec<u8> {
        let mut out = Vec::new();
        for y in 0..2u8 {
            for x in 0..3u8 {
                let v = 3 * y + x + 1;
                out.extend_from_slice(&[v, v + 10, v + 20]);
            }
        }
        out
    }

    #[test]
    fn upright_all_turns_match_formats_upright() {
        // formats.upright(a, turn)[:, :, 0].tolist() for the picture above
        // (printed by the .venv Python, 2026-12-12).
        let expected: [(u8, &[&[u8]]); 8] = [
            (1, &[&[1, 2, 3], &[4, 5, 6]]),
            (2, &[&[3, 2, 1], &[6, 5, 4]]),
            (3, &[&[6, 5, 4], &[3, 2, 1]]),
            (4, &[&[4, 5, 6], &[1, 2, 3]]),
            (5, &[&[1, 4], &[2, 5], &[3, 6]]),
            (6, &[&[4, 1], &[5, 2], &[6, 3]]),
            (7, &[&[6, 3], &[5, 2], &[4, 1]]),
            (8, &[&[3, 6], &[2, 5], &[1, 4]]),
        ];
        let src = stored();
        for (turn, rows) in expected {
            let (w, h) = upright_size(turn, 3, 2);
            assert_eq!((w as usize, h as usize), (rows[0].len(), rows.len()), "turn {turn}");
            let mut frame = Frame::new(w, h).unwrap();
            {
                let up = Upright::new(&frame, turn, 3, 2).unwrap();
                // Second stored row first: any order will do.
                up.put(1, &src[9..18], 9).unwrap();
                up.put(0, &src[..9], 9).unwrap();
                assert!(up.put(0, &src[..9], 9).is_err(), "a row put twice");
                assert!(up.direct(0, 1).is_none());
            }
            let want: Vec<u8> = rows.iter().flat_map(|r| r.iter().flat_map(|&v| [v, v + 10, v + 20])).collect();
            assert_eq!(frame.rows(), &want[..], "turn {turn}");
        }
    }

    #[test]
    fn upright_needs_the_upright_size() {
        let frame = Frame::new(3, 2).unwrap();
        assert!(Upright::new(&frame, 6, 3, 2).is_err());
        assert!(Upright::new(&frame, 9, 3, 2).is_err());
        let frame = Frame::new(2, 3).unwrap();
        let up = Upright::new(&frame, 6, 3, 2).unwrap();
        assert!(up.put(1, &stored(), 9).is_err(), "rows past the bottom");
        // The frame is taken: nothing else may write it.
        assert!(frame.direct(0, 1).is_none());
    }

    /// Some columns at a time, in parts of some rows: every pixel where
    /// `upright_at` has it. Stopped, it says so.
    #[test]
    fn many_columns_are_turned() {
        let (w, h) = (201u32, 77u32);
        let stored: Vec<u8> = (0..w * h).flat_map(|i| [i as u8, (i >> 8) as u8, (i % 251) as u8]).collect();
        let stride = w as usize * 3;
        for turn in 1..=8 {
            let (fw, fh) = upright_size(turn, w, h);
            let mut frame = Frame::new(fw, fh).unwrap();
            let up = Upright::new(&frame, turn, w, h).unwrap();
            for (y, rows) in [(50, &stored[50 * stride..]), (0, &stored[..50 * stride])] {
                up.put(y, rows, stride).unwrap();
            }
            for (i, px) in stored.chunks_exact(3).enumerate() {
                let (uy, ux) = upright_at(turn, i as u32 / w, i as u32 % w, w, h);
                assert_eq!(&frame.rows()[(uy * fw + ux) as usize * 3..][..3], px, "turn {turn}, pixel {i}");
            }
            let frame = Frame::new(fw, fh).unwrap();
            let stopped = Upright::new(&frame, turn, w, h).unwrap().put_or_stop(0, &stored, stride, &AtomicI32::new(1));
            assert_eq!(stopped.unwrap_err().kind, crate::ErrorKind::Cancelled);
        }
    }

    #[test]
    fn frame_put_and_direct() {
        let mut f = Frame::new(2, 4).unwrap();
        assert_eq!(f.stride(), 6);
        // Rows 1 and 2, 8 bytes apart, the last one ending at its 6th byte.
        let rows = [1, 2, 3, 4, 5, 6, 99, 99, 7, 8, 9, 10, 11, 12];
        f.put(1, &rows, 8).unwrap();
        {
            let d = f.direct(3, 4).unwrap();
            assert_eq!(d.stride, 6);
            d.data.copy_from_slice(&[21, 22, 23, 24, 25, 26]);
        }
        assert!(f.direct(2, 4).is_none(), "rows 2 and 3 are written");
        assert!(f.put(1, &rows[..6], 6).is_err(), "row 1 again");
        assert!(f.direct(4, 5).is_none(), "past the bottom");
        assert!(f.put(0, &rows, 4).is_err(), "stride shorter than a row");
        assert!(f.direct(0, 2).is_none(), "row 1 is written");
        // Row 0 is still free after the refused claim that took it first.
        f.direct(0, 1).unwrap().data.fill(5);
        assert_eq!(
            f.rows(),
            &[5, 5, 5, 5, 5, 5, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 21, 22, 23, 24, 25, 26][..]
        );
        assert_eq!(f.into_vec().len(), 24);
    }

    #[test]
    fn start_again_blanks_what_was_written() {
        let mut f = Frame::new(2, 3).unwrap();
        f.put(1, &[9; 6], 6).unwrap();
        {
            let up_rows = f.direct(2, 3).unwrap();
            up_rows.data.fill(7);
        }
        // SAFETY: nothing else holds the frame.
        unsafe { f.start_again() };
        assert_eq!(f.rows(), &[0u8; 18][..]);
        // Every row may be written again, through an Upright too.
        f.put(0, &[1; 18], 6).unwrap();
        unsafe { f.start_again() };
        let up = Upright::new(&f, 3, 2, 3).unwrap();
        up.put(0, &[4; 18], 6).unwrap();
        drop(up);
        assert_eq!(f.rows(), &[4u8; 18][..]);
    }

    #[test]
    fn frame_rows_from_many_threads() {
        let mut f = Frame::new(100, 64).unwrap();
        std::thread::scope(|s| {
            for t in 0..8u32 {
                let f = &f;
                s.spawn(move || {
                    for y in (t..64).step_by(8) {
                        let row: Vec<u8> = (0..300).map(|i| (y as usize * 3 + i) as u8).collect();
                        if y % 2 == 0 {
                            f.put(y, &row, 300).unwrap();
                        } else {
                            f.direct(y, y + 1).unwrap().data.copy_from_slice(&row);
                        }
                    }
                });
            }
        });
        let rows = f.rows();
        for y in 0..64usize {
            for i in 0..300 {
                assert_eq!(rows[y * 300 + i], (y * 3 + i) as u8);
            }
        }
    }

    #[test]
    fn no_pixels_and_no_memory() {
        let e = Frame::new(0, 5).err().unwrap();
        assert_eq!(e.kind, crate::ErrorKind::Value);
        assert_eq!(e.reason, messages::NO_PIXELS);
        let e = Frame::new(u32::MAX, u32::MAX).err().unwrap();
        assert_eq!(e.kind, crate::ErrorKind::Memory);
    }

    #[test]
    fn eight_gb_frame_returns_at_once() {
        // 32768 x 87382 x 3 = 8,590,196,736 bytes. The pages come zeroed from
        // the OS when first touched (design §3.2): no memset, nothing committed
        // to RAM up front.
        let _alone = crate::room::ALONE.lock().unwrap_or_else(|p| p.into_inner());
        let gives = |gb: &usize| Vec::<u8>::new().try_reserve_exact(gb << 30).is_ok();
        if cfg!(target_os = "macos") && !gives(&9) {
            let most = (1..9).rev().find(gives);
            println!("this machine gives a program {} GB at once, not 9: skipped", most.unwrap_or(0));
            return;
        }
        // (In one of five tries, and in no more than the 64 MB before it take to
        // be written: a busy machine may stop any of them for longer. A memset of
        // 8 GB takes 128 times that.)
        assert!((0..5).any(|_| {
            let started = std::time::Instant::now();
            std::hint::black_box(vec![1u8; 64 << 20]);
            let written = started.elapsed();
            let started = std::time::Instant::now();
            let f = Frame::new(32768, 87382).unwrap();
            let took = started.elapsed();
            eprintln!("8 GB Frame::new took {:.3} ms, 64 MB of writing {:.3}", took.as_secs_f64() * 1000.0, written.as_secs_f64() * 1000.0);
            // The far end is there and zero.
            let d = f.direct(87381, 87382).unwrap();
            assert!(d.data.iter().all(|&b| b == 0));
            took < written.max(std::time::Duration::from_millis(10))
        }));
    }

    #[test]
    fn levels_are_rounded_2x2_means() {
        let mut f = Frame::new(5, 3).unwrap();
        let row = |y: u32| -> Vec<u8> { (0..15).map(|i| (y * 40 + i * 3) as u8).collect() };
        for y in 0..3 {
            f.put(y, &row(y), 15).unwrap();
        }
        let levels = f.build_levels(3).unwrap();
        assert_eq!(levels.len(), 1, "5 x 3 halves once to 2 x 1, then stops");
        let l = &levels[0];
        assert_eq!((l.width, l.height), (2, 1));
        let (r0, r1) = (row(0), row(1));
        for x in 0..2usize {
            for c in 0..3usize {
                let at = |r: &Vec<u8>, xx: usize| r[xx * 3 + c] as u32;
                let want = (at(&r0, 2 * x) + at(&r0, 2 * x + 1) + at(&r1, 2 * x) + at(&r1, 2 * x + 1) + 2) >> 2;
                assert_eq!(l.data[x * 3 + c] as u32, want);
            }
        }
    }
}
