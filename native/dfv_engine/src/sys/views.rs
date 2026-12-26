//! Windows: files mapped so that a page which can't be read doesn't end the
//! program (P6-S6, PHASE6_DESIGN 3).
//!
//! When a page of a mapped file can't be read (its drive was pulled out, its
//! share is gone, the disk is bad there) Windows raises an exception in the
//! thread that read it, wherever that is: in our code, in a C library, in one of
//! Windows' codecs. Nothing can be unwound there. So `on_lost`, called before any
//! frame's handler, does what `sys::unix` does on SIGBUS: it puts zeros in the
//! place of the file, says so in `VIEWS`, and has the thread read again. Who
//! mapped the file asks `broken` when it is done, and throws away what it read.
//!
//! Windows can't put other pages over a part of a view, only take all of it away.
//! For that moment the addresses must not become somebody else's, so a view lies in a
//! placeholder (`VirtualAlloc2`, `MapViewOfFile3`), which holds them from the
//! unmapping to the new pages. A thread that reads there meanwhile gets an access
//! violation, comes here too, and waits. The new pages have their memory only once they
//! are read, `PIECE` at a time and `MOST` at once: a view can be larger than the memory.

use std::ffi::c_void;
use std::fs::File;
use std::os::windows::io::AsRawHandle;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Memory::*;
use windows::Win32::System::Threading::GetCurrentProcess;

/// What of a lost view gets its zeros at once.
const PIECE: usize = 64 << 10;
/// How much memory a lost view may take: then all of it goes back first.
const MOST: usize = 64 << 20;

/// A view of ours, as the exception handler finds it.
struct View {
    /// Odd while the next two change.
    turn: AtomicUsize,
    /// 0: a free place.
    start: AtomicUsize,
    len: AtomicUsize,
    /// It is written too (a scratch file's).
    write: AtomicBool,
    state: AtomicU32,
    /// The bytes given memory since it was lost.
    given: AtomicUsize,
}

/// The file is there.
const SOUND: u32 = 0;
/// A thread puts zeros in its place.
const CHANGING: u32 = 1;
/// There are zeros in its place.
const LOST: u32 = 2;
/// That couldn't be done.
const HOPELESS: u32 = 3;

/// Far more than are ever open at once. (One that finds no place is mapped all the
/// same, as before P6-S6.)
static VIEWS: [View; 512] = [const {
    View {
        turn: AtomicUsize::new(0),
        start: AtomicUsize::new(0),
        len: AtomicUsize::new(0),
        write: AtomicBool::new(false),
        state: AtomicU32::new(SOUND),
        given: AtomicUsize::new(0),
    }
}; 512];

/// Held while a place in `VIEWS` is taken or left. The handler never takes it.
static CHANGE: Mutex<()> = Mutex::new(());

fn lock() -> MutexGuard<'static, ()> {
    CHANGE.lock().unwrap_or_else(|p| p.into_inner())
}

impl View {
    /// (Under `CHANGE`.)
    fn set(&self, start: usize, len: usize, write: bool) {
        self.turn.fetch_add(1, Ordering::AcqRel);
        self.start.store(start, Ordering::Release);
        self.len.store(len, Ordering::Release);
        self.write.store(write, Ordering::Release);
        self.state.store(SOUND, Ordering::Release);
        self.given.store(0, Ordering::Release);
        self.turn.fetch_add(1, Ordering::Release);
    }

    /// Where this view lies, if `at` is in it. A place that changes just now is
    /// another's: a view stays where it is while it is read.
    fn if_holds(&self, at: usize) -> Option<(usize, usize)> {
        let turn = self.turn.load(Ordering::Acquire);
        let (start, len) = (self.start.load(Ordering::Acquire), self.len.load(Ordering::Acquire));
        let holds = at.checked_sub(start).is_some_and(|n| n < len);
        (holds && turn % 2 == 0 && self.turn.load(Ordering::Acquire) == turn).then_some((start, len))
    }
}

fn find(at: usize) -> Option<(&'static View, usize, usize)> {
    VIEWS.iter().find_map(|v| v.if_holds(at).map(|(start, len)| (v, start, len)))
}

type Alloc2 = unsafe extern "system" fn(HANDLE, *const c_void, usize, u32, u32, *mut c_void, u32) -> *mut c_void;
type Map3 = unsafe extern "system" fn(HANDLE, HANDLE, *const c_void, u64, usize, u32, u32, *mut c_void, u32) -> *mut c_void;
type Unmap2 = unsafe extern "system" fn(HANDLE, *const c_void, u32) -> i32;

/// What Windows has since version 1803 of Windows 10.
#[derive(Clone, Copy)]
struct Calls {
    alloc: Alloc2,
    map: Map3,
    unmap: Unmap2,
}

static CALLS: OnceLock<Option<Calls>> = OnceLock::new();

/// (An import would keep the program from starting on an older Windows. The first
/// `map` asks, so that the handler finds the answer there.)
fn calls() -> Option<Calls> {
    *CALLS.get_or_init(|| {
        use windows::core::s;
        use windows::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
        // SAFETY: a DLL that every process has from its start to its end; the functions'
        // own types (memoryapi.h).
        unsafe {
            let dll = GetModuleHandleA(s!("kernelbase.dll")).ok()?;
            Some(Calls {
                alloc: std::mem::transmute::<unsafe extern "system" fn() -> isize, Alloc2>(GetProcAddress(dll, s!("VirtualAlloc2"))?),
                map: std::mem::transmute::<unsafe extern "system" fn() -> isize, Map3>(GetProcAddress(dll, s!("MapViewOfFile3"))?),
                unmap: std::mem::transmute::<unsafe extern "system" fn() -> isize, Unmap2>(GetProcAddress(dll, s!("UnmapViewOfFile2"))?),
            })
        }
    })
}

const RESERVE: u32 = MEM_RESERVE.0;
const RESERVE_PLACEHOLDER: u32 = 0x4_0000;
const REPLACE_PLACEHOLDER: u32 = 0x4000;
const PRESERVE_PLACEHOLDER: u32 = 0x2;

/// The first `len` bytes of `file`, mapped to be read, or (`write`) written too;
/// None when Windows won't map it. The mapping is sized to `len`: a file that was cut
/// short since it was measured is refused here. To be given back with `unmap`.
pub fn map(file: &File, len: usize, write: bool) -> Option<*mut u8> {
    super::on_exceptions();
    let (protect, access) = if write { (PAGE_READWRITE, FILE_MAP_WRITE) } else { (PAGE_READONLY, FILE_MAP_READ) };
    let size = len as u64;
    // SAFETY: an open handle with the access asked for; no name, no attributes.
    let mapping = unsafe {
        CreateFileMappingW(HANDLE(file.as_raw_handle()), None, protect, (size >> 32) as u32, size as u32, PCWSTR::null())
    }
    .ok()?;
    let ptr = calls().and_then(|c| guarded(c, mapping, len, protect.0, write)).or_else(|| {
        // SAFETY: the mapping just made; the view is the whole of it.
        let view = unsafe { MapViewOfFile(mapping, access, 0, 0, len) }.Value;
        (!view.is_null()).then_some(view)
    });
    // (The view keeps the mapping, and the file, open by itself.)
    // SAFETY: `mapping` is ours and closed once.
    let _ = unsafe { CloseHandle(mapping) };
    ptr.map(|p| p.cast())
}

/// The whole of `mapping` in a placeholder, and known to `on_lost`.
fn guarded(c: Calls, mapping: HANDLE, len: usize, protect: u32, write: bool) -> Option<*mut c_void> {
    let whole = len.checked_next_multiple_of(super::page())?;
    // SAFETY: new addresses, which only this function has yet; a view of the whole
    // mapping over the whole of them.
    unsafe {
        let me = GetCurrentProcess();
        let at = (c.alloc)(me, std::ptr::null(), whole, RESERVE | RESERVE_PLACEHOLDER, PAGE_NOACCESS.0, std::ptr::null_mut(), 0);
        if at.is_null() {
            return None;
        }
        let view = (c.map)(mapping, me, at, 0, len, REPLACE_PLACEHOLDER, protect, std::ptr::null_mut(), 0);
        if view.is_null() {
            let _ = VirtualFree(at, 0, MEM_RELEASE);
            return None;
        }
        let _one = lock();
        if let Some(v) = VIEWS.iter().find(|v| v.start.load(Ordering::Relaxed) == 0) {
            v.set(view as usize, whole, write);
        }
        Some(view)
    }
}

/// Give back what `map` gave.
///
/// # Safety
/// `ptr` is one of `map`'s, and nothing uses it any more.
pub unsafe fn unmap(ptr: *const u8) {
    let mut state = SOUND;
    let one = lock();
    if let Some(v) = VIEWS.iter().find(|v| v.start.load(Ordering::Relaxed) == ptr as usize) {
        state = v.state.load(Ordering::Acquire);
        // (Forgotten first: once unmapped, its place can be another view's.)
        v.set(0, 0, false);
    }
    drop(one);
    // SAFETY: the caller's promise: a view, or the pages that took its place.
    unsafe {
        let _ = match state {
            SOUND => UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: ptr as *mut _ }),
            _ => VirtualFree(ptr as *mut _, 0, MEM_RELEASE),
        };
    }
}

/// Whether the view that `ptr` points into has lost its file: since then it reads as zeros.
pub fn broken(ptr: *const u8) -> bool {
    find(ptr as usize).is_some_and(|(v, ..)| v.state.load(Ordering::Acquire) != SOUND)
}

/// An access violation (or, `unread`, a page that couldn't be read in) at `at`, by a
/// thread that wanted to write there or not. True: it can try again. (It runs in the
/// middle of anything: system calls and atomics only.)
pub(super) fn on_lost(at: usize, writes: bool) -> bool {
    let Some((v, start, len)) = find(at) else { return false };
    if writes && !v.write.load(Ordering::Acquire) {
        return false; // (A fault of ours: these pages are only to be read.)
    }
    // A sound view has every page it is asked for, but for those its file can't give.
    if v.state.compare_exchange(SOUND, CHANGING, Ordering::AcqRel, Ordering::Acquire).is_ok() {
        let done = calls().is_some_and(|c| empty(c, start, len));
        v.state.store(if done { LOST } else { HOPELESS }, Ordering::Release);
    }
    loop {
        match v.state.load(Ordering::Acquire) {
            CHANGING => std::thread::sleep(std::time::Duration::from_millis(1)),
            LOST => return zeros(v, start, len, at),
            _ => return false,
        }
    }
}

/// Take the file's pages away, and keep the addresses.
fn empty(c: Calls, start: usize, len: usize) -> bool {
    let at = start as *const c_void;
    // SAFETY: a view of ours, in a placeholder of its size. Who reads it waits in
    // `on_lost`, and who has a page read in just now finds none, and does too.
    unsafe {
        let me = GetCurrentProcess();
        (c.unmap)(me, at, PRESERVE_PLACEHOLDER) != 0
            && !(c.alloc)(me, at, len, RESERVE | REPLACE_PLACEHOLDER, PAGE_NOACCESS.0, std::ptr::null_mut(), 0).is_null()
    }
}

/// Memory for the pages about `at`, zeros. (Those that have it already keep it.)
fn zeros(v: &View, start: usize, len: usize, at: usize) -> bool {
    let from = (at - at % PIECE).max(start);
    let n = PIECE.min(start + len - from);
    let protect = if v.write.load(Ordering::Acquire) { PAGE_READWRITE } else { PAGE_READONLY };
    // SAFETY: whole pages of our own. What was in them is worth nothing (`broken`), so
    // they can go while others read them: they come here again.
    unsafe {
        let all_back = || {
            v.given.store(0, Ordering::Relaxed);
            let _ = VirtualFree(start as *mut _, len, MEM_DECOMMIT);
        };
        if v.given.fetch_add(n, Ordering::Relaxed) >= MOST {
            all_back();
        }
        for _ in 0..2000 {
            if !VirtualAlloc(Some(from as *const _), n, MEM_COMMIT, protect).is_null() {
                return true;
            }
            // (No memory at all: this view's own first, then what others give back.)
            all_back();
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
    false
}

/// For tests: `len` bytes from `at` on can't be read any more. What Windows raises then
/// is an access violation, not the error of a page that can't be read in: the two go one
/// way in here. Nothing happens unless all of it lies in one view of ours.
pub fn lose(at: *const u8, len: usize) {
    if !find(at as usize).is_some_and(|(_, start, whole)| len <= start + whole - at as usize) {
        return;
    }
    let mut was = PAGE_PROTECTION_FLAGS::default();
    // SAFETY: pages of a view of `map`'s; a read of them is caught (`on_lost`).
    let _ = unsafe { VirtualProtect(at as *const _, len, PAGE_NOACCESS, &mut was) };
}
