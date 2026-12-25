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
//! A file cut short while it is mapped makes reading the lost pages raise an
//! in-page error (EXCEPTION_IN_PAGE_ERROR), as with Python's `mmap` (design §11).
//!
//! On Linux and macOS (`sys::map`, PHASE6_DESIGN 3) the lost pages read as
//! zeros, and `Reading` turns what was read into the damaged-file error.
//! Files under `SMALL` are read there, not mapped.

use std::fs::File;
use std::io::Read;
use std::path::Path;

use crate::error::Error;
use crate::first_look::{open_failed, read_failed};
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
    /// The open or load that mapped it, to be told of lost pages.
    #[cfg(not(windows))]
    reading: Option<Reading>,
}

enum Inner {
    /// A view of the file; unmapped when dropped.
    View { ptr: *const u8, len: usize },
    /// The file read into memory (it could not be mapped, or it is empty).
    Read(Vec<u8>),
}

// SAFETY: the view is read-only and lives until `Mapped` is dropped; nothing
// here writes through it, so it may be read from any thread.
unsafe impl Send for Mapped {}
unsafe impl Sync for Mapped {}

impl Mapped {
    /// Map `file` (Header::file) whole. `ram` is the free memory and `kind`
    /// the kind's name for the words of the refusal ("JPEG", "PNG", ...),
    /// both used only when the file can't be mapped and has to be read.
    /// To be called on the thread that opens or loads, never in a task on the
    /// pool: so a file cut short later is told (`Reading`).
    pub fn open(file: &Path, ram: u64, kind: &str) -> Result<Mapped, Error> {
        let mut fh = File::open(file).map_err(|e| open_failed(&e, file))?;
        let size = fh.metadata().map_err(|e| open_failed(&e, file))?.len();
        if size > 0 {
            if let Some(view) = map(&fh, size) {
                return Ok(Mapped::whole(view));
            }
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
            match (&mut fh).take(limit.saturating_add(1) - data.len() as u64).read_to_end(&mut data) {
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
        Ok(Mapped::whole(Inner::Read(data)))
    }

    fn whole(inner: Inner) -> Mapped {
        let len = match &inner {
            Inner::View { len, .. } => *len,
            Inner::Read(v) => v.len(),
        };
        #[cfg(not(windows))]
        let reading = match inner {
            Inner::View { ptr, .. } => Reading::of(ptr),
            Inner::Read(_) => None,
        };
        Mapped {
            inner,
            start: 0,
            len,
            _file: None,
            #[cfg(not(windows))]
            reading,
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
            let mut m = Mapped::whole(view);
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
            Some(Mapped::whole(Inner::Read(data)))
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
        let all: &[u8] = match &self.inner {
            // SAFETY: `ptr` is a live read-only view of `len` bytes until drop.
            Inner::View { ptr, len } => unsafe { std::slice::from_raw_parts(*ptr, *len) },
            Inner::Read(v) => v,
        };
        &all[self.start..self.start + self.len]
    }

    /// Bytes `start..start + len` of what `bytes` gives leave the process's
    /// working set (they stay in the file cache; read again, they come back
    /// as soft faults): `VirtualUnlock` on pages that are not locked. Only
    /// pages wholly inside go. Nothing when the file was read into memory.
    pub fn release(&self, start: usize, len: usize) {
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

    /// Whether the file is mapped (false: it was read into memory).
    pub fn is_mapped(&self) -> bool {
        matches!(self.inner, Inner::View { .. })
    }

    /// The bytes of `data`, held as if read from a file that could not be
    /// mapped (`anim::open_bytes`; tests of the code that reads a `Mapped`).
    pub fn from_vec(data: Vec<u8>) -> Mapped {
        Mapped::whole(Inner::Read(data))
    }
}

impl std::ops::Deref for Mapped {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        self.bytes()
    }
}

impl Drop for Mapped {
    fn drop(&mut self) {
        #[cfg(windows)]
        if let Inner::View { ptr, .. } = self.inner {
            use windows::Win32::System::Memory::{UnmapViewOfFile, MEMORY_MAPPED_VIEW_ADDRESS};
            // SAFETY: `ptr` is the base of a view from MapViewOfFile, unmapped once, here.
            let _ = unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: ptr as *mut _ }) };
        }
        #[cfg(not(windows))]
        if let Inner::View { ptr, len } = self.inner {
            if let Some(reading) = &self.reading {
                reading.leave(ptr);
            }
            // SAFETY: the mapping `map` made, given back once, here.
            unsafe { sys::unmap(ptr, len) };
        }
    }
}

/// The files one open maps, and its load: what was read of them is the
/// damaged-file error when one was cut short (or its drive went away)
/// meanwhile, since from there on zeros were read. Another mapping of the
/// same file, older or newer, has no say in it. Windows doesn't let a mapped
/// file be cut short: there this is nothing.
#[derive(Clone, Default)]
pub(crate) struct Reading(#[cfg(not(windows))] std::sync::Arc<std::sync::Mutex<Views>>);

#[cfg(windows)]
impl Reading {
    #[inline(always)]
    pub(crate) fn run<T>(&self, read: impl FnOnce() -> Result<T, Error>) -> Result<T, Error> {
        read()
    }
}

/// Where the files of a `Reading` are mapped now, and whether one that is
/// gone had lost pages.
#[cfg(not(windows))]
#[derive(Default)]
struct Views {
    now: Vec<usize>,
    lost: bool,
}

#[cfg(not(windows))]
thread_local! {
    /// The reading whose files this thread maps.
    static READING: std::cell::RefCell<Option<Reading>> = const { std::cell::RefCell::new(None) };
}

#[cfg(not(windows))]
impl Reading {
    /// Run `read`. What it maps on this thread belongs to this reading, with
    /// what earlier calls mapped.
    pub(crate) fn run<T>(&self, read: impl FnOnce() -> Result<T, Error>) -> Result<T, Error> {
        let was = READING.replace(Some(self.clone()));
        let got = read();
        READING.set(was);
        match got {
            Err(e) if e.kind == crate::ErrorKind::Cancelled => Err(e),
            _ if self.lost() => Err(Error::damaged(messages::DAMAGED_PART)),
            got => got,
        }
    }

    fn views(&self) -> std::sync::MutexGuard<'_, Views> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn lost(&self) -> bool {
        let views = self.views();
        views.lost || views.now.iter().any(|&view| sys::broken(view as *const u8))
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
    use std::os::windows::io::AsRawHandle;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::System::Memory::{CreateFileMappingW, MapViewOfFile, FILE_MAP_READ, PAGE_READONLY};

    let len = usize::try_from(size).ok()?;
    let file = HANDLE(fh.as_raw_handle());
    // SAFETY: `file` is an open handle with read access; no name, no attributes.
    let mapping = unsafe {
        CreateFileMappingW(file, None, PAGE_READONLY, (size >> 32) as u32, size as u32, PCWSTR::null())
    }
    .ok()?;
    // SAFETY: `mapping` is the mapping just made; the view is the whole of it.
    let view = unsafe { MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, len) };
    // The view keeps the mapping (and the file) open by itself.
    // SAFETY: `mapping` is ours and closed once.
    let _ = unsafe { CloseHandle(mapping) };
    if view.Value.is_null() {
        None
    } else {
        Some(Inner::View { ptr: view.Value as *const u8, len })
    }
}

#[cfg(not(windows))]
fn map(fh: &File, size: u64) -> Option<Inner> {
    if size < SMALL {
        return None;
    }
    let len = usize::try_from(size).ok()?;
    Some(Inner::View { ptr: sys::map(fh, len)?, len })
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
        drop(m);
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
