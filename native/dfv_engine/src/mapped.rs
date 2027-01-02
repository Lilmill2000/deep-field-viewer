//! A whole file, read-only, as one `&[u8]` (design §6).
//!
//! The file is mapped (`CreateFileMappingW(PAGE_READONLY)` and
//! `MapViewOfFile(FILE_MAP_READ)`), as Python maps it with `mmap` for JPEG,
//! slab PNG and TIFF strips (imaging.py:1356-1358, 1368-1370). Where Windows
//! won't map it (some network drives), the file is read into memory instead,
//! up to `max(ram * RAM_SHARE, 256 MiB)` (formats._slurp's limit and words,
//! formats.py:476-486). Python fails there; this is a deliberate difference
//! (design §10).
//!
//! Pages that can't be read any more (the drive was pulled out, the share is gone;
//! on Linux and macOS also a file cut short) read as zeros (`sys::map`, PHASE6_DESIGN
//! 3), and `Reading` turns what was made of them into words. (Python's `mmap`
//! ends the program there, design §11.)
//!
//! Files under `SMALL` are read on Linux and macOS, not mapped; on Windows those on a
//! drive that can go away are, up to `KEEP` (`open_all`, `open_later`).

use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;
#[cfg(windows)]
use std::sync::{atomic::AtomicI32, OnceLock, Weak};

use crate::drives;
use crate::error::Error;
use crate::first_look::{open_failed, read_failed};
use crate::lent;
use crate::messages;
use crate::sys;
use crate::RAM_SHARE;

/// Files larger than this and than `ram * RAM_SHARE` are not read into
/// memory when they can't be mapped (`1 << 28`, formats.py:481).
pub const SLURP_FLOOR: u64 = 1 << 28;

/// Files smaller than this are read on Linux and macOS: one that is read can't
/// be cut short under us, and reading costs 0.2 ms more than mapping at most.
#[cfg(not(windows))]
const SMALL: u64 = 1 << 20;

/// Files up to this size, and to an eighth of the free memory, are read into memory from a
/// drive that can go away (`open_all`): the picture is whole once it is there. (More would
/// keep an open that nobody waits for any more too long on a slow stick.)
const KEEP: u64 = 64 << 20;

/// They are read in pieces of `PIECE`, `AT_ONCE` of them at a time: over a network one
/// after the other takes twice as long, and longer than the page faults of many threads.
#[cfg(windows)]
const PIECE: usize = 1 << 20;
#[cfg(windows)]
const AT_ONCE: usize = 4;

/// A whole file, mapped or read into memory.
pub struct Mapped {
    inner: Inner,
    /// The part of the file given out (`open_range`): its start and length
    /// in `inner`; the whole of it otherwise.
    start: usize,
    len: usize,
    /// The file, kept open while the view lives (`open_view`: its share
    /// mode lets no one else write to it meanwhile); None otherwise.
    _file: Option<File>,
    /// The view, for all who hold it (`shared`): with the last of them it goes. (Some systems only hold it.)
    #[allow(dead_code)]
    view: Option<Arc<View>>,
    /// What the load puts in the place of the view (`open_later`).
    #[cfg(windows)]
    later: Option<Arc<Later>>,
}

/// A file that is mapped to be planned from, and read into memory when its load begins.
#[cfg(windows)]
struct Later {
    is: Looked,
    data: OnceLock<Vec<u8>>,
}

/// Let go of a file after a cancel, which nobody waits for (`room::given_back`). On Windows
/// it goes here: as long as a file is mapped, it can't be removed or replaced there.
pub(crate) fn given_back(file: Arc<Mapped>) {
    let bytes = if cfg!(windows) { 0 } else { file.len() };
    crate::room::given_back(file, bytes);
}

enum Inner {
    /// A view of the file; unmapped with the last [`View`] of it.
    View { ptr: *const u8, len: usize },
    /// The file read into memory (it could not be mapped, or it is empty).
    Read(Arc<Vec<u8>>),
}

/// What unmaps a view.
struct View {
    ptr: *const u8,
    #[cfg_attr(windows, allow(unused))]
    len: usize,
    /// The open or load that mapped it, to be told of lost pages.
    reading: Option<Reading>,
}

// SAFETY: the view is read-only and lives until the last `Mapped` that has it is dropped;
// nothing here writes through it, so it may be read from any thread.
unsafe impl Send for Mapped {}
unsafe impl Sync for Mapped {}

impl Mapped {
    /// Map `file` (Header::file) whole. `ram` is the free memory and `kind`
    /// the kind's name for the words of the refusal ("JPEG", "PNG", ...),
    /// both used only when the file can't be mapped and has to be read.
    /// To be called on the thread that opens or loads, never in a task on the
    /// pool: so a file cut short later is told (`Reading`).
    pub fn open(file: &Path, ram: u64, kind: &str) -> Result<Mapped, Error> {
        Mapped::opened(file, ram, kind, 0)
    }

    /// A font of the system's, mapped on Linux and macOS too if it is under `SMALL`: a PDF's
    /// stay open for the next one, and are told to hold nothing (P6-L8: 5 MB of Arial, Times,
    /// Verdana and others were in memory, on a Mac).
    pub(crate) fn open_font(file: &Path, ram: u64) -> Result<Mapped, Error> {
        #[cfg(not(windows))]
        {
            let view = |fh: File| {
                let len = fh.metadata().ok()?.len();
                let len = usize::try_from(len).ok().filter(|_| (1..=ram).contains(&len))?;
                Some(Inner::View { ptr: sys::map(&fh, len)?, len })
            };
            if let Some(view) = File::open(file).ok().and_then(view) {
                return Ok(Mapped::whole(view));
            }
        }
        Mapped::open(file, ram, "font")
    }

    /// `open` for a reader that needs every byte of the file (one that needs a few would
    /// have the rest read for nothing): from a drive that can go away it is read into
    /// memory if it is no larger than `KEEP`.
    pub fn open_all(file: &Path, ram: u64, kind: &str) -> Result<Mapped, Error> {
        // (A look ends before the reader begins: `how::look`.)
        let whole = crate::how::looking().is_none() && drives::may_go_away(file);
        Mapped::opened(file, ram, kind, if whole { Mapped::keeps(ram) } else { 0 })
    }

    /// `open_all` for a planner whose picture is read at the load: until then the file is
    /// mapped, and only what the planner looks at is read. So what is opened for its header
    /// alone, or passed by, costs no more than that, and the reading stops when the load is
    /// told to (`Reading::take_in`). Outside a `Reading` it stays mapped.
    pub(crate) fn open_later(file: &Path, ram: u64, kind: &str) -> Result<Mapped, Error> {
        #[allow(unused_mut)]
        let mut m = Mapped::open(file, ram, kind)?;
        #[cfg(windows)]
        if let (true, Some(reading)) = (m.is_mapped() && m.len as u64 <= Mapped::keeps(ram) && drives::may_go_away(file), m.view.as_ref().and_then(|v| v.reading.as_ref())) {
            if let Some(is) = Later::looked(file) {
                let later = Arc::new(Later { is, data: OnceLock::new() });
                reading.views().later.push(Arc::downgrade(&later));
                m.later = Some(later);
            }
        }
        Ok(m)
    }

    /// Up to which size a file on a drive that can go away is read into memory.
    pub(crate) fn keeps(ram: u64) -> u64 {
        KEEP.min(ram / 8)
    }

    /// `keep`: files up to this size are read, not mapped.
    fn opened(file: &Path, ram: u64, kind: &str, keep: u64) -> Result<Mapped, Error> {
        if let Some(data) = lent::of(file) {
            return Ok(Mapped::whole(Inner::Read(data)));
        }
        let mut fh = File::open(file).map_err(|e| open_failed(&e, file))?;
        let is = fh.metadata().map_err(|e| open_failed(&e, file))?;
        let size = is.len();
        if size > keep {
            if let Some(view) = map(&fh, size) {
                return Ok(Mapped::whole(view.lost(file)));
            }
        }
        #[cfg(windows)]
        if size > 0 && size <= keep {
            // (The planner before this one may have read it.)
            let is = (file.to_path_buf(), size, is.modified().ok());
            if let Some(data) = Reading::has(&is) {
                return Ok(Mapped::whole(Inner::Read(data)));
            }
            match read_apart(file, fh, size as usize, &|| false) {
                Ok(Some(data)) => {
                    let data = Arc::new(data);
                    Reading::keep(is, &data);
                    return Ok(Mapped::whole(Inner::Read(data)));
                }
                // (Cut short meanwhile, or no memory: as any other, below.)
                Ok(None) => {}
                Err(e) => {
                    if let Some(err) = read_failed(&e, file) {
                        return Err(err);
                    }
                }
            }
            fh = File::open(file).map_err(|e| open_failed(&e, file))?;
        }
        // Not mapped: read it, unless it is more than can be spared.
        let limit = ((ram as f64 * RAM_SHARE) as u64).max(SLURP_FLOOR);
        if size > limit {
            return Err(Error::too_big(messages::slurp_too_big(kind, size)));
        }
        let mut data = Vec::new();
        if data.try_reserve_exact(size as usize).is_err() {
            return Err(Error::memory(messages::NO_MEMORY_TO_READ));
        }
        loop {
            let read = (&mut fh).take(limit.saturating_add(1) - data.len() as u64).read_to_end(&mut data);
            #[cfg(windows)]
            let read = read.and_then(|n| drives::lost_read(&fh, 0, data.len()).map(|()| n));
            match read {
                Ok(_) => break,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => match read_failed(&e, file) {
                    Some(err) => return Err(err),
                    None => break,
                },
            }
        }
        if data.len() as u64 > limit {
            // It grew while being read.
            return Err(Error::too_big(messages::slurp_too_big(kind, data.len() as u64)));
        }
        Ok(Mapped::whole(Inner::Read(Arc::new(data))))
    }

    fn whole(inner: Inner) -> Mapped {
        let len = match &inner {
            Inner::View { len, .. } => *len,
            Inner::Read(v) => v.len(),
        };
        let view = match inner {
            Inner::View { ptr, len } => Some(Arc::new(View { ptr, len, reading: Reading::of(ptr) })),
            Inner::Read(_) => None,
        };
        Mapped {
            inner,
            start: 0,
            len,
            _file: None,
            view,
            #[cfg(windows)]
            later: None,
        }
    }

    /// The same bytes for somebody who may have them for longer than this lives (a thread
    /// that is left behind: `small/waited.rs`). Nothing is copied.
    #[cfg(any(test, target_os = "macos"))]
    pub(crate) fn shared(&self) -> Mapped {
        let inner = match &self.inner {
            &Inner::View { ptr, len } => Inner::View { ptr, len },
            Inner::Read(v) => Inner::Read(Arc::clone(v)),
        };
        Mapped {
            inner,
            start: self.start,
            len: self.len,
            _file: None,
            view: self.view.clone(),
            #[cfg(windows)]
            later: self.later.clone(),
        }
    }

    /// `file` mapped whole and kept open with read sharing only, for a
    /// picture shown straight from its mapping (PHASE4_DESIGN 6.1,
    /// `Plan::View`): while it is held no other program can open the file to
    /// write it, so the pixels shown can't change under the view (a save over
    /// it is refused as a file in use).
    /// None when the file can't be opened so (someone has it open to write)
    /// or can't be mapped: the caller reads it another way.
    /// Linux and macOS have no such lock: there a program that writes into
    /// the file changes the pixels shown, and one that puts a new file in its
    /// place doesn't. A file under `SMALL` comes read into memory.
    pub fn open_view(file: &Path) -> Option<Mapped> {
        Mapped::open_kept(file, false)
    }

    /// `open_view`; `renamed`: the file may be given another name meanwhile, or none. (By
    /// that a save over it finds out beforehand whether it may; it lets go of this first.)
    pub(crate) fn open_kept(file: &Path, #[cfg_attr(not(windows), allow(unused))] renamed: bool) -> Option<Mapped> {
        if let Some(data) = lent::of(file) {
            return Some(Mapped::whole(Inner::Read(data))).filter(|m| m.len > 0);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_SHARE_READ: u32 = 0x1;
            const FILE_SHARE_DELETE: u32 = 0x4;
            let share = if renamed { FILE_SHARE_READ | FILE_SHARE_DELETE } else { FILE_SHARE_READ };
            let fh = std::fs::OpenOptions::new().read(true).share_mode(share).open(file).ok()?;
            let size = fh.metadata().ok()?.len();
            if size == 0 {
                return None;
            }
            let view = map(&fh, size)?;
            let mut m = Mapped::whole(view.lost(file));
            m._file = Some(fh);
            Some(m)
        }
        #[cfg(not(windows))]
        {
            let mut fh = File::open(file).ok()?;
            let size = fh.metadata().ok()?.len();
            if size == 0 || size >= SMALL {
                return map(&fh, size).map(Mapped::whole);
            }
            let mut data = Vec::new();
            fh.read_to_end(&mut data).ok()?;
            Some(Mapped::whole(Inner::Read(Arc::new(data))))
        }
    }

    /// `len` bytes of `file` from `offset` (a JPEG inside a camera RAW,
    /// `Store::open_range`): the file mapped (or read) as by `open`, and only
    /// that part given out. A part that does not lie inside the file is the
    /// damaged-file error.
    pub fn open_range(file: &Path, offset: u64, len: u64, ram: u64, kind: &str) -> Result<Mapped, Error> {
        let mut m = Mapped::open(file, ram, kind)?;
        let size = m.len as u64;
        let end = offset.checked_add(len).filter(|&e| e <= size && len > 0);
        let Some(_) = end else {
            return Err(Error::damaged(messages::EMBEDDED_OUTSIDE));
        };
        m.start = offset as usize;
        m.len = len as usize;
        Ok(m)
    }

    /// The file's bytes (or the part of it `open_range` gave).
    pub fn bytes(&self) -> &[u8] {
        #[cfg(windows)]
        if let Some(data) = self.taken_in() {
            return &data[self.start..self.start + self.len];
        }
        let all: &[u8] = match &self.inner {
            // SAFETY: `ptr` is a live read-only view of `len` bytes as long as `view` is held.
            Inner::View { ptr, len } => unsafe { std::slice::from_raw_parts(*ptr, *len) },
            Inner::Read(v) => v,
        };
        &all[self.start..self.start + self.len]
    }

    /// The file in memory, once the load has read it (`open_later`).
    #[cfg(windows)]
    #[inline]
    fn taken_in(&self) -> Option<&Vec<u8>> {
        self.later.as_ref()?.data.get()
    }

    /// Bytes `start..start + len` of what `bytes` gives leave the process's
    /// working set (they stay in the file cache; read again, they come back
    /// as soft faults): `VirtualUnlock` on pages that are not locked. Only
    /// pages wholly inside go. Nothing when the file was read into memory.
    pub fn release(&self, start: usize, len: usize) {
        #[cfg(windows)]
        if self.taken_in().is_some() {
            return;
        }
        if let Inner::View { ptr, .. } = self.inner {
            let end = (start.saturating_add(len)).min(self.len);
            if start >= end {
                return;
            }
            let page = sys::page();
            let base = ptr as usize + self.start;
            let (a, b) = ((base + start).div_ceil(page) * page, (base + end) / page * page);
            if a < b {
                #[cfg(windows)]
                {
                    use windows::Win32::System::Memory::VirtualUnlock;
                    // SAFETY: a..b lies inside the live view; unlocking pages that
                    // are not locked only takes them out of the working set.
                    let _ = unsafe { VirtualUnlock(a as *const std::ffi::c_void, b - a) };
                }
                #[cfg(not(windows))]
                // SAFETY: a..b lies inside the live view.
                unsafe {
                    sys::drop_pages(a as *const u8, b - a);
                }
            }
        }
    }

    /// Whether the file is mapped (false: it was read into memory, or is to be).
    pub fn is_mapped(&self) -> bool {
        #[cfg(windows)]
        if self.later.is_some() {
            return false;
        }
        matches!(self.inner, Inner::View { .. })
    }

    /// The bytes of `data`, held as if read from a file that could not be
    /// mapped (`anim::open_bytes`; tests of the code that reads a `Mapped`).
    pub fn from_vec(data: Vec<u8>) -> Mapped {
        Mapped::whole(Inner::Read(Arc::new(data)))
    }
}

#[cfg(windows)]
impl Later {
    fn looked(file: &Path) -> Option<Looked> {
        let is = std::fs::metadata(file).ok()?;
        Some((file.to_path_buf(), is.len(), is.modified().ok()))
    }

    /// Read the file, unless `stop` says so first. What can't be had stays mapped. (One
    /// whose drive went away is told by `read_failed`.)
    fn take_in(&self, stop: &AtomicI32) {
        let file = &self.is.0;
        if self.data.get().is_some() || Later::looked(file).as_ref() != Some(&self.is) {
            return;
        }
        let stopped = || stop.load(std::sync::atomic::Ordering::Relaxed) != 0;
        match File::open(file).and_then(|fh| read_apart(file, fh, self.is.1 as usize, &stopped)) {
            Ok(Some(data)) => {
                let _ = self.data.set(data);
            }
            Ok(None) => {}
            Err(e) => {
                let _ = read_failed(&e, file);
            }
        }
    }
}

/// The `size` bytes of `file`, several pieces at once. None: they aren't all there, or
/// there is no memory for them, or `stop` said so.
#[cfg(windows)]
fn read_apart(file: &Path, fh: File, size: usize, stop: &(dyn Fn() -> bool + Sync)) -> std::io::Result<Option<Vec<u8>>> {
    use std::sync::Mutex;
    let Ok(mut data) = crate::room::filled::<u8>(size) else { return Ok(None) };
    let pieces: Vec<_> = data.chunks_mut(PIECE).map(Mutex::new).collect();
    // (Windows does the reads of one handle one after the other.)
    let handles = Mutex::new(vec![fh]);
    let failed = Mutex::new(None);
    let ends = |why| *failed.lock().unwrap_or_else(|p| p.into_inner()) = Some(why);
    crate::work::spread(pieces.len(), AT_ONCE, |i| {
        if failed.lock().is_ok_and(|f| f.is_some()) {
            return;
        }
        if stop() {
            return ends(None);
        }
        let read = || {
            let had = handles.lock().unwrap_or_else(|p| p.into_inner()).pop();
            let fh = had.map_or_else(|| File::open(file), Ok)?;
            let mut piece = pieces[i].lock().unwrap_or_else(|p| p.into_inner());
            let mut at = 0;
            while at < piece.len() {
                match sys::read_at(&fh, &mut piece[at..], (i * PIECE + at) as u64)? {
                    0 => return Ok(false),
                    n => at += n,
                }
            }
            handles.lock().unwrap_or_else(|p| p.into_inner()).push(fh);
            Ok(true)
        };
        match read() {
            Ok(true) => {}
            Ok(false) => ends(None),
            Err(e) => ends(Some(e)),
        }
    });
    drop(pieces);
    match failed.into_inner().unwrap_or_else(|p| p.into_inner()) {
        None => Ok(Some(data)),
        Some(None) => Ok(None),
        Some(Some(e)) => Err(e),
    }
}

impl std::ops::Deref for Mapped {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        self.bytes()
    }
}

impl Drop for View {
    fn drop(&mut self) {
        if let Some(reading) = &self.reading {
            reading.leave(self.ptr);
        }
        // SAFETY: the mapping `map` made, given back once, here: nobody holds it any more.
        #[cfg(windows)]
        unsafe {
            sys::unmap(self.ptr);
        }
        // SAFETY: as above.
        #[cfg(not(windows))]
        unsafe {
            sys::unmap(self.ptr, self.len)
        };
    }
}

/// The files one open maps, and its load: what was read of them is an error
/// (`lost_error`) when a drive went away meanwhile, or on Linux and macOS when
/// one was cut short (Windows doesn't let a mapped file be), since from there
/// on zeros were read. Another mapping of the same file, older or newer, has no
/// say in it.
#[derive(Clone, Default)]
pub(crate) struct Reading(std::sync::Arc<std::sync::Mutex<Views>>);

/// What is told of a picture whose mapped file has lost pages. Windows only has them
/// when a drive can't be read; the others don't say whether the file was cut short.
#[cold]
pub(crate) fn lost_error() -> Error {
    #[cfg(windows)]
    return Error::new(crate::ErrorKind::Os, messages::DRIVE_WENT);
    #[cfg(not(windows))]
    Error::damaged(messages::DAMAGED_PART)
}

/// Whether an error is `lost_error`.
pub(crate) fn is_lost(e: &Error) -> bool {
    let lost = lost_error();
    e.kind == lost.kind && e.reason == lost.reason
}

/// A read on this thread failed because the drive went away: so the reading it is part of
/// has lost something, whatever its planner makes of the error.
#[cfg(windows)]
#[cold]
pub(crate) fn note_lost() {
    READING.with_borrow(|r| {
        if let Some(r) = r {
            r.views().lost = true;
        }
    });
}

/// Whether an error came of a read whose drive went away (`first_look::read_failed`).
#[cfg(windows)]
fn tells_of_it(e: &Error) -> bool {
    e.reason.contains(messages::DRIVE_WENT) || e.said.iter().any(|s| s.contains(messages::DRIVE_WENT))
}

/// Where the files of a `Reading` are mapped now, and whether one that is
/// gone had lost pages.
#[derive(Default)]
struct Views {
    now: Vec<usize>,
    lost: bool,
    /// The file read last, for as long as `run` lasts.
    #[cfg(windows)]
    read: Option<(Looked, Arc<Vec<u8>>)>,
    /// What its planners opened with `Mapped::open_later`.
    #[cfg(windows)]
    later: Vec<Weak<Later>>,
}

/// A file as it was: its name, size and time.
#[cfg(windows)]
type Looked = (std::path::PathBuf, u64, Option<std::time::SystemTime>);

thread_local! {
    /// The reading whose files this thread maps.
    static READING: std::cell::RefCell<Option<Reading>> = const { std::cell::RefCell::new(None) };
}

impl Reading {
    /// Run `read`. What it maps on this thread belongs to this reading, with
    /// what earlier calls mapped.
    pub(crate) fn run<T>(&self, read: impl FnOnce() -> Result<T, Error>) -> Result<T, Error> {
        let was = READING.replace(Some(self.clone()));
        let got = read();
        READING.set(was);
        #[cfg(windows)]
        let _ = std::mem::take(&mut self.views().read);
        match got {
            Err(e) if e.kind == crate::ErrorKind::Cancelled => Err(e),
            _ if self.lost() => Err(lost_error()),
            // (What the pool's threads read, not mapped, says so itself.)
            #[cfg(windows)]
            Err(e) if tells_of_it(&e) => Err(lost_error()),
            got => got,
        }
    }

    /// The planned picture's pixels are to be read now, all of them: its file goes into
    /// memory if it is one of `Mapped::open_later`'s. (Within `run`.)
    pub(crate) fn take_in(#[cfg_attr(not(windows), allow(unused))] stop: &std::sync::atomic::AtomicI32) {
        #[cfg(windows)]
        {
            let Some(reading) = READING.with_borrow(|r| r.clone()) else { return };
            let later = std::mem::take(&mut reading.views().later);
            later.iter().filter_map(Weak::upgrade).for_each(|l| l.take_in(stop));
        }
    }

    fn views(&self) -> std::sync::MutexGuard<'_, Views> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn lost(&self) -> bool {
        let views = self.views();
        views.lost || views.now.iter().any(|&view| sys::broken(view as *const u8))
    }

    /// The bytes of the file `is`, if this thread's reading has just read them.
    #[cfg(windows)]
    fn has(is: &Looked) -> Option<Arc<Vec<u8>>> {
        let reading = READING.with_borrow(|r| r.clone())?;
        let views = reading.views();
        views.read.as_ref().filter(|(was, _)| was == is).map(|(_, data)| data.clone())
    }

    #[cfg(windows)]
    fn keep(is: Looked, data: &Arc<Vec<u8>>) {
        if let Some(reading) = READING.with_borrow(|r| r.clone()) {
            reading.views().read = Some((is, data.clone()));
        }
    }

    /// This thread's reading, with the new mapping `view` put to it.
    fn of(view: *const u8) -> Option<Reading> {
        let reading = READING.with_borrow(|r| r.clone())?;
        reading.views().now.push(view as usize);
        Some(reading)
    }

    /// `view` is about to be unmapped.
    fn leave(&self, view: *const u8) {
        let mut views = self.views();
        views.lost |= sys::broken(view);
        views.now.retain(|&v| v != view as usize);
    }
}

/// A read-only view of the first `size` bytes of `fh`; None when Windows
/// won't map it (the file then gets read). The mapping is sized to `size`,
/// so a file cut short since its size was taken is refused here (a
/// read-only mapping can't be larger than its file) rather than mapped short.
#[cfg(windows)]
fn map(fh: &File, size: u64) -> Option<Inner> {
    if size == 0 {
        return None;
    }
    let len = usize::try_from(size).ok()?;
    Some(Inner::View { ptr: sys::map(fh, len, false)?, len })
}

#[cfg(not(windows))]
fn map(fh: &File, size: u64) -> Option<Inner> {
    if size < SMALL {
        return None;
    }
    let len = usize::try_from(size).ok()?;
    Some(Inner::View { ptr: sys::map(fh, len)?, len })
}

impl Inner {
    /// For tests (`drives::pretend`): the end of `file` can't be read any more.
    #[inline]
    fn lost(self, file: &Path) -> Inner {
        #[cfg(windows)]
        if let (Some(from), &Inner::View { ptr, len }) = (drives::lost_from(file), &self) {
            let from = (from as usize).next_multiple_of(sys::page());
            if from < len {
                sys::views::lose(ptr.wrapping_add(from), len - from);
            }
        }
        #[cfg(not(windows))]
        let _ = file;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ErrorKind;
    use std::fs;
    use std::path::PathBuf;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Scratch {
            let dir = std::env::temp_dir().join(format!("dfv_t7_mapped_{}_{name}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Scratch(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn maps_the_whole_file() {
        let dir = Scratch::new("whole");
        let p = dir.0.join("a.bin");
        let data: Vec<u8> = (0..100_000u32).map(|i| (i * 7 % 251) as u8).collect();
        fs::write(&p, &data).unwrap();
        let m = Mapped::open(&p, 1 << 30, "JPEG").unwrap();
        assert_eq!(m.is_mapped(), cfg!(windows), "elsewhere a file this small is read");
        assert_eq!(m.bytes(), &data[..]);
        // Read from other threads.
        let m = std::sync::Arc::new(m);
        let sums: Vec<u64> = (0..4)
            .map(|_| {
                let m = m.clone();
                std::thread::spawn(move || m.iter().map(|&b| b as u64).sum::<u64>())
            })
            .map(|t| t.join().unwrap())
            .collect();
        let want: u64 = data.iter().map(|&b| b as u64).sum();
        assert!(sums.iter().all(|&s| s == want));
        // Held by another as well: the same bytes, not their like, for as long as that one has them.
        let more = m.shared();
        assert!(std::ptr::eq(m.bytes(), more.bytes()));
        drop(m);
        assert_eq!(more.iter().map(|&b| b as u64).sum::<u64>(), want);
        // (Windows lets nobody cut a file short that is mapped.)
        #[cfg(windows)]
        let cut = || fs::File::options().write(true).open(&p).and_then(|f| f.set_len(1));
        #[cfg(windows)]
        assert_eq!(cut().unwrap_err().raw_os_error(), Some(1224), "it isn't mapped any more");
        drop(more);
        #[cfg(windows)]
        cut().unwrap();
        // Unmapped: the file can be deleted now.
        fs::remove_file(&p).unwrap();
    }

    #[cfg(not(windows))]
    #[test]
    fn a_file_cut_short_is_a_damaged_file() {
        let dir = Scratch::new("cut");
        let (p, q) = (dir.0.join("a.tif"), dir.0.join("b.tif"));
        for file in [&p, &q] {
            fs::write(file, vec![9u8; 3 << 20]).unwrap();
        }
        let (first, other) = (Reading::default(), Reading::default());
        let a = opened(&first, &p);
        let b = opened(&other, &q);
        assert!(a.is_mapped() && a[2 << 20] == 9 && said(&first, Ok(())).is_ok());
        cut(&p);
        assert!(said(&first, Ok(())).is_ok(), "nothing was read of what is gone");
        assert_eq!((a[2 << 20], b[2 << 20]), (0, 9));
        // Whatever the reader made of the zeros; but a cancel is a cancel.
        assert_eq!(said(&first, Ok(())), damaged());
        assert_eq!(said(&first, Err(Error::internal("a strange marker"))), damaged());
        assert_eq!(said(&first, Err(Error::cancelled())).unwrap_err().0, ErrorKind::Cancelled);
        assert!(said(&other, Ok(())).is_ok(), "the other file is sound");
        // A planner that has let its mapping go is told too.
        drop(a);
        assert_eq!(said(&first, Ok(())), damaged());
        assert!(b.iter().all(|&b| b == 9));
    }

    /// Another program saves over the picture that is shown: the file is cut,
    /// the window reads a lost page, the save ends, the file is opened again.
    #[cfg(not(windows))]
    #[test]
    fn a_file_saved_anew_is_sound_while_its_old_self_is_shown() {
        let dir = Scratch::new("anew");
        let p = dir.0.join("a.tif");
        fs::write(&p, vec![9u8; 3 << 20]).unwrap();
        let (old, new) = (Reading::default(), Reading::default());
        let shown = opened(&old, &p);
        cut(&p);
        assert_eq!(shown[2 << 20], 0);
        fs::write(&p, vec![8u8; 3 << 20]).unwrap();
        let again = opened(&new, &p);
        assert!(again.is_mapped() && again.iter().all(|&b| b == 8));
        assert!(said(&new, Ok(())).is_ok());
        assert_eq!(said(&old, Ok(())), damaged(), "the old one is told, whoever asks first");
        drop(shown);
        assert!(said(&new, Ok(())).is_ok());
        assert_eq!(said(&old, Ok(())), damaged());
        // The other way round: a newer mapping that breaks, an older one read whole.
        let newest = Reading::default();
        let last = opened(&newest, &p);
        let copy = again.to_vec();
        drop(again);
        cut(&p);
        assert_eq!(last[2 << 20], 0);
        assert!(said(&new, Ok(())).is_ok() && copy.iter().all(|&b| b == 8));
        assert_eq!(said(&newest, Ok(())), damaged());
    }

    /// `convert a.webp out.jpg`: two readers open the name as it was given.
    #[cfg(not(windows))]
    #[test]
    fn a_file_opened_by_a_relative_name_is_told_too() {
        let dir = Scratch::new("relative");
        let p = dir.0.join("a.webp");
        fs::write(&p, vec![9u8; 3 << 20]).unwrap();
        let here = std::env::current_dir().unwrap();
        let up: PathBuf = here.ancestors().skip(1).map(|_| "..").collect();
        let name = up.join(p.strip_prefix("/").unwrap());
        assert!(name.is_relative());
        let read = Reading::default().run(|| {
            let a = Mapped::open(&name, 1 << 30, "WebP")?;
            cut(&name);
            Ok(a[2 << 20])
        });
        assert_eq!(read.map_err(|e| e.kind), Err(ErrorKind::Damaged));
        // What is mapped after it is not its own.
        assert!(READING.with_borrow(|r| r.is_none()));
    }

    #[cfg(not(windows))]
    fn opened(reading: &Reading, file: &Path) -> Mapped {
        reading.run(|| Mapped::open(file, 1 << 30, "TIFF")).unwrap()
    }

    /// What `reading` makes of `got`.
    #[cfg(not(windows))]
    fn said(reading: &Reading, got: Result<(), Error>) -> Result<(), (ErrorKind, String)> {
        reading.run(|| got).map_err(|e| (e.kind, e.reason))
    }

    #[cfg(not(windows))]
    fn damaged() -> Result<(), (ErrorKind, String)> {
        Err((ErrorKind::Damaged, messages::DAMAGED_PART.to_string()))
    }

    #[cfg(not(windows))]
    fn cut(file: &Path) {
        File::options().write(true).open(file).unwrap().set_len(100).unwrap();
    }

    #[cfg(windows)]
    fn opened(reading: &Reading, file: &Path) -> Mapped {
        reading.run(|| Mapped::open(file, 1 << 30, "TIFF")).unwrap()
    }

    /// What `reading` makes of `got`.
    #[cfg(windows)]
    fn said(reading: &Reading, got: Result<(), Error>) -> Result<(), (ErrorKind, String)> {
        reading.run(|| got).map_err(|e| (e.kind, e.reason))
    }

    #[cfg(windows)]
    fn went() -> Result<(), (ErrorKind, String)> {
        Err((ErrorKind::Os, messages::DRIVE_WENT.to_string()))
    }

    /// The end of a view can't be read any more: zeros from then on, and words from those
    /// who mapped it. No one else has a say.
    #[cfg(windows)]
    #[test]
    fn a_page_that_can_not_be_read() {
        let dir = Scratch::new("page");
        let p = dir.0.join("a.tif");
        fs::write(&p, vec![9u8; 3 << 20]).unwrap();
        let (first, other) = (Reading::default(), Reading::default());
        let (a, b) = (opened(&first, &p), opened(&other, &p));
        assert!(a.is_mapped() && a[2 << 20] == 9 && said(&first, Ok(())).is_ok());
        sys::views::lose(a[2 << 20..].as_ptr(), 1 << 20);
        assert_eq!(a[(2 << 20) - 1], 9);
        assert!(said(&first, Ok(())).is_ok(), "nothing was read of what is gone");
        assert_eq!((a[2 << 20], b[2 << 20]), (0, 9));
        assert!(a.iter().all(|&b| b == 0), "all of it is gone now");
        assert_eq!(said(&first, Ok(())), went());
        assert_eq!(said(&first, Err(Error::internal("a strange marker"))), went());
        assert_eq!(said(&first, Err(Error::cancelled())).unwrap_err().0, ErrorKind::Cancelled);
        a.release(0, 3 << 20);
        drop(a);
        assert_eq!(said(&first, Ok(())), went(), "a planner that has let its mapping go is told too");
        assert!(said(&other, Ok(())).is_ok() && b.iter().all(|&b| b == 9));
        drop(b);
        // Nothing holds the file, the addresses or a place in the list.
        fs::remove_file(&p).unwrap();
        fs::write(&p, vec![7u8; 2 << 20]).unwrap();
        for _ in 0..1500 {
            let m = Mapped::open(&p, 1 << 30, "TIFF").unwrap();
            sys::views::lose(m.as_ptr(), 4096);
            assert_eq!((m[0], sys::broken(m.as_ptr())), (0, true));
        }
    }

    /// A planner's file on a stick: mapped until its load begins, then in memory, where
    /// nothing that becomes of the drive touches it; and mapped still when the load is stopped.
    #[cfg(windows)]
    #[test]
    fn read_when_the_load_begins() {
        drives::pretend();
        let dir = Scratch::new("later");
        fs::create_dir_all(dir.0.join("stick")).unwrap();
        let (p, disk) = (dir.0.join("stick/a.tif"), dir.0.join("a.tif"));
        fs::write(&p, vec![9u8; 3 << 20]).unwrap();
        fs::write(&disk, b"on a disk").unwrap();
        let later = |reading: &Reading, p: &Path| reading.run(|| Mapped::open_later(p, 1 << 30, "TIFF")).unwrap();
        let (go, stop) = (AtomicI32::new(0), AtomicI32::new(1));
        for (flag, read) in [(&stop, false), (&go, true)] {
            let reading = Reading::default();
            let m = later(&reading, &p);
            assert!(!m.is_mapped() && m.taken_in().is_none() && m[5] == 9);
            let view = m.as_ptr();
            reading.run(|| {
                Reading::take_in(flag);
                Ok(())
            }).unwrap();
            assert_eq!((m.taken_in().is_some(), m.as_ptr() != view), (read, read));
            sys::views::lose(view, m.len());
            assert_eq!(m.iter().all(|&b| b == 9), read);
            assert_eq!(said(&reading, Ok(())).is_ok(), read);
        }
        // Another file by then, or a small budget, or a disk: as any other.
        let reading = Reading::default();
        assert!(later(&reading, &disk).is_mapped());
        assert!(reading.run(|| Mapped::open_later(&p, 8 << 20, "TIFF")).unwrap().is_mapped());
        let m = later(&reading, &p);
        File::options().write(true).open(&p).unwrap().set_modified(std::time::SystemTime::UNIX_EPOCH).unwrap();
        reading.run(|| {
            Reading::take_in(&go);
            Ok(())
        }).unwrap();
        assert!(m.taken_in().is_none());
        // A drive that is gone when the load begins.
        fs::create_dir_all(dir.0.join("stick/lost1048576")).unwrap();
        let p = dir.0.join("stick/lost1048576/a.tif");
        fs::write(&p, vec![9u8; 3 << 20]).unwrap();
        let reading = Reading::default();
        let m = later(&reading, &p);
        assert!(m[0] == 9 && said(&reading, Ok(())).is_ok());
        let told = reading.run(|| {
            Reading::take_in(&go);
            Ok(())
        });
        assert_eq!(told.unwrap_err().reason, messages::DRIVE_WENT);
    }

    /// Many threads come to it at once, all over a view larger than what it may take of
    /// the memory: all of them go on, with the file's bytes or zeros.
    #[cfg(windows)]
    #[test]
    fn many_threads_in_a_view_that_goes() {
        let dir = Scratch::new("threads");
        let p = dir.0.join("a.bin");
        let size = 300usize << 20;
        fs::write(&p, vec![5u8; size]).unwrap();
        for round in 0..4 {
            let reading = Reading::default();
            let m = opened(&reading, &p);
            sys::views::lose(m[size / 2..].as_ptr(), size / 2);
            let most = std::sync::atomic::AtomicUsize::new(0);
            let wrong = std::sync::atomic::AtomicUsize::new(0);
            let stand = std::sync::Barrier::new(8);
            std::thread::scope(|s| {
                for t in 0..8usize {
                    let (m, most, stand, wrong) = (&m, &most, &stand, &wrong);
                    s.spawn(move || {
                        for i in 0..size / 4096 {
                            // (Each begins elsewhere, some go backwards.)
                            let at = (i + t * size / 4096 / 8) % (size / 4096);
                            let at = if t % 2 == 0 { at } else { size / 4096 - 1 - at } * 4096;
                            let word = &m[at..at + 32];
                            // (No assert here: the others would stand for ever.)
                            if word.iter().any(|&b| b != 0 && b != 5) {
                                wrong.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            }
                            // (All stand still for it.)
                            if i % 2048 == 2047 {
                                if stand.wait().is_leader() {
                                    most.fetch_max(given(m), std::sync::atomic::Ordering::Relaxed);
                                }
                                stand.wait();
                            }
                        }
                    });
                }
            });
            assert_eq!(said(&reading, Ok(())), went(), "round {round}");
            assert_eq!(wrong.into_inner(), 0, "round {round}");
            let took = most.into_inner();
            println!("round {round}: {} MB of memory for {} MB that are gone", took >> 20, size >> 20);
            drop(m);
            // (64 MB, and what other threads take while one gives all back.)
            assert!((16 << 20..72 << 20).contains(&took), "{took}");
        }
    }

    /// How much memory stands at the addresses of `view` in place of its file.
    #[cfg(windows)]
    fn given(view: &[u8]) -> usize {
        use windows::Win32::System::Memory::{VirtualQuery, MEMORY_BASIC_INFORMATION, MEM_COMMIT, MEM_PRIVATE};
        let (mut at, end) = (view.as_ptr() as usize, view.as_ptr() as usize + view.len());
        let mut took = 0;
        while at < end {
            let mut part = MEMORY_BASIC_INFORMATION::default();
            // SAFETY: a structure of the size told; the addresses are only looked at.
            assert!(unsafe { VirtualQuery(Some(at as *const _), &mut part, size_of_val(&part)) } != 0);
            if part.State == MEM_COMMIT && part.Type == MEM_PRIVATE {
                took += part.RegionSize;
            }
            at = part.BaseAddress as usize + part.RegionSize;
        }
        took
    }

    /// The error Windows itself raises for such a page, as a program can raise it too: it
    /// is taken for what it is in a view of ours, and nowhere else.
    #[cfg(windows)]
    #[test]
    fn the_code_of_a_page_that_can_not_be_read() {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn RaiseException(code: u32, flags: u32, count: u32, more: *const usize);
        }
        let dir = Scratch::new("code");
        let p = dir.0.join("a.tif");
        fs::write(&p, vec![9u8; 1 << 20]).unwrap();
        let reading = Reading::default();
        let m = opened(&reading, &p);
        // A read there; the reason: the network's name was deleted.
        let more = [0, m[70_000..].as_ptr() as usize, 0xC000_00C9];
        // SAFETY: what is raised is caught, and the thread goes on after it.
        unsafe { RaiseException(0xC000_0006, 0, 3, more.as_ptr()) };
        assert!(m.iter().all(|&b| b == 0));
        assert_eq!(said(&reading, Ok(())), went());
    }

    /// The same with a true one: `DFV_UNREAD` names a file that says it has bytes and
    /// gives none. In WSL, without any rights and without a change to it:
    /// `\\wsl.localhost\Ubuntu-24.04\sys\devices\virtual\net\lo\speed` (4,096 bytes, "Invalid argument").
    #[cfg(windows)]
    #[test]
    fn a_file_that_can_not_be_read() {
        let Some(file) = std::env::var_os("DFV_UNREAD") else { return println!("no DFV_UNREAD: skipped") };
        let reading = Reading::default();
        let m = opened(&reading, Path::new(&file));
        assert!(m.is_mapped() && !m.is_empty());
        assert_eq!((m[0], m[m.len() - 1]), (0, 0));
        assert_eq!(said(&reading, Ok(())), went());
        let read = Mapped::open_all(Path::new(&file), 1 << 30, "TIFF").err().map(|e| (e.kind, e.reason));
        println!("mapped: zeros, and the words; read: {read:?}");
        assert!(read.is_some());
    }

    #[test]
    fn empty_file_is_empty() {
        let dir = Scratch::new("empty");
        let p = dir.0.join("e.bin");
        fs::write(&p, b"").unwrap();
        let m = Mapped::open(&p, 1 << 30, "JPEG").unwrap();
        assert!(m.bytes().is_empty());
    }

    #[test]
    fn missing_file_in_first_look_words() {
        let dir = Scratch::new("missing");
        let e = Mapped::open(&dir.0.join("gone.jpg"), 1 << 30, "JPEG").err().unwrap();
        assert_eq!(e.kind, ErrorKind::FileNotFound);
        assert_eq!(e.reason, messages::GONE);
    }

    #[test]
    fn slurp_refusal_words() {
        // formats._slurp: size / 1024**3 to one place.
        assert_eq!(
            messages::slurp_too_big("JPEG", 3 << 30),
            "This JPEG file is 3.0 GB, which is more memory than can be spared to open it, and this format can't be read piece by piece. Close other programs to free memory, or convert the picture to TIFF and open that."
        );
    }
}
