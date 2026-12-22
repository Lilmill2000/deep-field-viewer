//! The picture handed to the Python tools as a named section (PHASE3_DESIGN
//! §5.1, §13.2; PHASE4_DESIGN 4.2).
//!
//! A pagefile-backed section, `CreateFileMappingW(INVALID_HANDLE_VALUE,
//! PAGE_READWRITE | SEC_COMMIT)` named `Local\DeepFieldViewer-{pid}-{seq}`,
//! holds a picture's level 0 and its zoom levels. The hand-off to the Python
//! tools (§13, `handoff.rs`) gives its name to `dfv_attach.py`, which maps it
//! copy-on-write.
//!
//! P4-6: a picture lives in memory of its own (the engine's `Frame::new`,
//! its levels in `bands.rs`); the section is made only when a hand-off is
//! asked for (`Section::copy_of`: level 0 and the levels copied in, about
//! 10 ms for photo.jpg), kept while the tools have it, and let go when
//! they are done. Before, every picture was loaded into one, for a hand-off
//! few pictures get.
//!
//! Layout (all integers little-endian):
//!
//! | Offset | Size | Field |
//! |---|---|---|
//! | 0 | 8 | magic `DFVATT1\0` |
//! | 8 | 4 | layout version = 1 |
//! | 12 | 4 | state: 0 loading, 1 loaded, 2 handed off, 3 reply written |
//! | 16 | 8 | total size of the section |
//! | 24 | 4 | level count `n` (1 + deepest) |
//! | 28 | 4 | reserved, 0 |
//! | 32 | 8 | JSON offset (= 4096) |
//! | 40 | 8 | JSON capacity (64 KiB + 2·len(icc), rounded up to 64 KiB) |
//! | 48 | 8 | JSON length (written at hand-off) |
//! | 56 | 8 | reply offset (= JSON offset + capacity) |
//! | 64 | 8 | reply capacity (64 KiB) |
//! | 72 | 8 | reply length (written by Python) |
//! | 80 | 32·n | per level k: offset u64, width u32, height u32, stride u64, bytes u64 |
//!
//! then the levels, each at a 64 KiB boundary, level 0 first, RGB8 rows
//! packed.

use std::ptr::NonNull;
use std::sync::atomic::{fence, AtomicU32, Ordering};
use std::sync::Arc;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::System::Memory::{
    CreateFileMappingW, MapViewOfFile, UnmapViewOfFile, FILE_MAP_ALL_ACCESS, MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READWRITE,
    SEC_COMMIT,
};

pub const MAGIC: &[u8; 8] = b"DFVATT1\0";
pub const VERSION: u32 = 1;
pub const JSON_OFFSET: u64 = 4096;
pub const REPLY_CAPACITY: u64 = 64 * 1024;
/// Levels start at the allocation granularity, so a view of one can be mapped alone.
pub const GRANULE: u64 = 64 * 1024;
/// The fixed part of the header, before the level table.
pub const TABLE: u64 = 80;
pub const LEVEL_ENTRY: u64 = 32;

pub const LOADING: u32 = 0;
pub const LOADED: u32 = 1;
pub const HANDED_OFF: u32 = 2;
pub const REPLIED: u32 = 3;

/// One level's place in the section.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slot {
    pub offset: u64,
    pub width: u32,
    pub height: u32,
    pub stride: u64,
    pub bytes: u64,
}

/// Where everything goes in a section (no memory touched: `plan` is pure).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub size: u64,
    pub json_cap: u64,
    pub reply_off: u64,
    pub levels: Vec<Slot>,
}

fn round_up(x: u64, to: u64) -> Option<u64> {
    x.checked_add(to - 1).map(|v| v / to * to)
}

/// The layout for a `w` x `h` picture with levels 1 to `deepest` and an ICC
/// profile of `icc_len` bytes. None when it would not fit in 64 bits (or
/// the header page would not hold the level table).
pub fn plan(w: u32, h: u32, deepest: u32, icc_len: usize) -> Option<Plan> {
    if w == 0 || h == 0 || TABLE + LEVEL_ENTRY * (deepest as u64 + 1) > JSON_OFFSET {
        return None;
    }
    let json_cap = round_up((64 * 1024u64).checked_add((icc_len as u64).checked_mul(2)?)?, 64 * 1024)?;
    let reply_off = JSON_OFFSET.checked_add(json_cap)?;
    let mut at = round_up(reply_off.checked_add(REPLY_CAPACITY)?, GRANULE)?;
    let mut levels = Vec::with_capacity(deepest as usize + 1);
    for k in 0..=deepest {
        let (lw, lh) = (w >> k, h >> k);
        let stride = lw as u64 * 3;
        let bytes = stride.checked_mul(lh as u64)?;
        levels.push(Slot { offset: at, width: lw, height: lh, stride, bytes });
        at = round_up(at.checked_add(bytes)?, GRANULE)?;
    }
    Some(Plan { size: at, json_cap, reply_off, levels })
}

/// The header page of `plan`, state `LOADING` (what `create` writes).
pub fn header(plan: &Plan) -> Vec<u8> {
    let mut out = Vec::with_capacity((TABLE + LEVEL_ENTRY * plan.levels.len() as u64) as usize);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&VERSION.to_le_bytes());
    out.extend_from_slice(&LOADING.to_le_bytes());
    out.extend_from_slice(&plan.size.to_le_bytes());
    out.extend_from_slice(&(plan.levels.len() as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&JSON_OFFSET.to_le_bytes());
    out.extend_from_slice(&plan.json_cap.to_le_bytes());
    out.extend_from_slice(&0u64.to_le_bytes());
    out.extend_from_slice(&plan.reply_off.to_le_bytes());
    out.extend_from_slice(&REPLY_CAPACITY.to_le_bytes());
    out.extend_from_slice(&0u64.to_le_bytes());
    for l in &plan.levels {
        out.extend_from_slice(&l.offset.to_le_bytes());
        out.extend_from_slice(&l.width.to_le_bytes());
        out.extend_from_slice(&l.height.to_le_bytes());
        out.extend_from_slice(&l.stride.to_le_bytes());
        out.extend_from_slice(&l.bytes.to_le_bytes());
    }
    out
}

static SEQ: AtomicU32 = AtomicU32::new(0);

/// A picture's mapped section.
pub struct Section {
    handle: HANDLE,
    base: NonNull<u8>,
    pub name: String,
    pub plan: Plan,
}

// SAFETY: the mapping is the process's; its bytes are shared by design: the
// pixels are written once, by `copy_of` before anyone else has the section,
// the header and the JSON only by the window's thread
// (`write_json`, `set_state`) and the child's reply area only by the child.
unsafe impl Send for Section {}
unsafe impl Sync for Section {}

impl Section {
    /// A new section for a `w` x `h` picture with levels 1 to `deepest`.
    /// None when Windows refuses it (not enough commit for it, say).
    pub fn create(w: u32, h: u32, deepest: u32, icc_len: usize) -> Option<Arc<Section>> {
        let plan = plan(w, h, deepest, icc_len)?;
        if plan.size > isize::MAX as u64 {
            return None;
        }
        let seq = SEQ.fetch_add(1, Ordering::Relaxed) + 1;
        let name = format!(r"Local\DeepFieldViewer-{}-{seq}", std::process::id());
        let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        // SAFETY: a NUL-terminated name; the default security (the user's own processes).
        let handle = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                None,
                PAGE_READWRITE | SEC_COMMIT,
                (plan.size >> 32) as u32,
                plan.size as u32,
                PCWSTR(wide.as_ptr()),
            )
        }
        .ok()?;
        // SAFETY: no arguments; read right after the call that set it.
        let existed = unsafe { windows::Win32::Foundation::GetLastError() } == windows::Win32::Foundation::ERROR_ALREADY_EXISTS;
        if handle.is_invalid() || existed {
            // (A name of ours already there: never share another picture's memory.)
            // SAFETY: the handle just made.
            unsafe {
                let _ = CloseHandle(handle);
            }
            return None;
        }
        // SAFETY: the mapping just made, the whole of it.
        let view = unsafe { MapViewOfFile(handle, FILE_MAP_ALL_ACCESS, 0, 0, plan.size as usize) };
        let Some(base) = NonNull::new(view.Value as *mut u8) else {
            // SAFETY: as above.
            unsafe {
                let _ = CloseHandle(handle);
            }
            return None;
        };
        let s = Section { handle, base, name, plan };
        let head = header(&s.plan);
        // SAFETY: the header page is inside the view and no one else has it yet.
        unsafe { std::ptr::copy_nonoverlapping(head.as_ptr(), s.base.as_ptr(), head.len()) };
        Some(Arc::new(s))
    }

    pub fn size(&self) -> u64 {
        self.plan.size
    }

    /// Level `k`'s first byte.
    pub fn level_ptr(&self, k: usize) -> Option<NonNull<u8>> {
        let l = self.plan.levels.get(k)?;
        // SAFETY: inside the view (`plan` placed it there).
        NonNull::new(unsafe { self.base.as_ptr().add(l.offset as usize) })
    }

    /// A new section holding a copy of a loaded picture: level 0 (`rows`,
    /// `w` x `h` RGB8 packed) and levels 1 to `deepest`, level `k`'s rows
    /// packed as `level(k)` gives them (None: left zero), state `LOADED`.
    /// None when Windows refuses the section or a size is not the plan's.
    pub fn copy_of<'a>(
        w: u32,
        h: u32,
        deepest: u32,
        icc_len: usize,
        rows: &[u8],
        level: &dyn Fn(u32) -> Option<&'a [u8]>,
    ) -> Option<Arc<Section>> {
        let s = Section::create(w, h, deepest, icc_len)?;
        for k in 0..=deepest {
            let slot = s.plan.levels[k as usize];
            let src = if k == 0 { Some(rows) } else { level(k) };
            let Some(src) = src else { continue };
            if src.len() as u64 != slot.bytes {
                return None;
            }
            let dst = s.level_ptr(k as usize)?;
            // SAFETY: the slot's `bytes` bytes are inside the view, and no one
            // else has the section yet.
            unsafe { std::ptr::copy_nonoverlapping(src.as_ptr(), dst.as_ptr(), src.len()) };
        }
        s.set_state(LOADED);
        Some(s)
    }

    fn put_u32(&self, at: usize, v: u32) {
        // SAFETY: inside the header page; written by the window's thread only.
        unsafe { std::ptr::write_volatile(self.base.as_ptr().add(at) as *mut [u8; 4], v.to_le_bytes()) };
    }

    fn put_u64(&self, at: usize, v: u64) {
        // SAFETY: as `put_u32`.
        unsafe { std::ptr::write_volatile(self.base.as_ptr().add(at) as *mut [u8; 8], v.to_le_bytes()) };
    }

    fn get_u64(&self, at: usize) -> u64 {
        // SAFETY: inside the header page.
        u64::from_le_bytes(unsafe { std::ptr::read_volatile(self.base.as_ptr().add(at) as *const [u8; 8]) })
    }

    pub fn state(&self) -> u32 {
        // SAFETY: inside the header page.
        let v = u32::from_le_bytes(unsafe { std::ptr::read_volatile(self.base.as_ptr().add(12) as *const [u8; 4]) });
        fence(Ordering::Acquire);
        v
    }

    pub fn set_state(&self, state: u32) {
        fence(Ordering::Release);
        self.put_u32(12, state);
    }

    /// The hand-off JSON (UTF-8) and its length; false when it does not fit.
    pub fn write_json(&self, json: &str) -> bool {
        let b = json.as_bytes();
        if b.len() as u64 > self.plan.json_cap {
            return false;
        }
        // SAFETY: the JSON area is inside the view; only the window's thread writes it.
        unsafe { std::ptr::copy_nonoverlapping(b.as_ptr(), self.base.as_ptr().add(JSON_OFFSET as usize), b.len()) };
        self.put_u64(48, b.len() as u64);
        // A reply from an earlier hand-off is forgotten.
        self.put_u64(72, 0);
        true
    }

    /// The child's reply (state `REPLIED`), as text.
    pub fn reply(&self) -> Option<String> {
        if self.state() != REPLIED {
            return None;
        }
        let n = self.get_u64(72).min(REPLY_CAPACITY) as usize;
        let mut out = vec![0u8; n];
        // SAFETY: the reply area is inside the view; the child has exited (or
        // set REPLIED after its last write).
        unsafe { std::ptr::copy_nonoverlapping(self.base.as_ptr().add(self.plan.reply_off as usize), out.as_mut_ptr(), n) };
        String::from_utf8(out).ok()
    }
}

impl Drop for Section {
    fn drop(&mut self) {
        // SAFETY: the view and handle made in `create`; nothing refers to
        // the bytes any more (whoever uses them holds an Arc of this).
        unsafe {
            let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.base.as_ptr() as *mut _ });
            let _ = CloseHandle(self.handle);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_places_levels_on_granules() {
        let p = plan(5202, 3464, 4, 3144).unwrap();
        assert_eq!(p.json_cap, 128 * 1024, "64 KiB + 2 * 3144 rounded up");
        assert_eq!(p.reply_off, 4096 + 128 * 1024);
        assert_eq!(p.levels.len(), 5);
        assert_eq!(p.levels[0].offset, 256 * 1024, "after the reply area, on a granule");
        for (k, l) in p.levels.iter().enumerate() {
            assert_eq!((l.width, l.height), (5202 >> k, 3464 >> k));
            assert_eq!(l.stride, l.width as u64 * 3);
            assert_eq!(l.bytes, l.stride * l.height as u64);
            assert_eq!(l.offset % GRANULE, 0);
            if k > 0 {
                let prev = p.levels[k - 1];
                assert!(l.offset >= prev.offset + prev.bytes && l.offset - (prev.offset + prev.bytes) < GRANULE);
            }
        }
        let last = p.levels[4];
        assert_eq!(p.size, round_up(last.offset + last.bytes, GRANULE).unwrap());
        assert_eq!(plan(1, 1, 0, 0).unwrap().json_cap, 64 * 1024);
        assert!(plan(0, 5, 0, 0).is_none());
        assert!(plan(u32::MAX, u32::MAX, 0, 0).is_none(), "~55 EB: more than 64 bits hold");
        assert!(plan(1 << 20, 1 << 20, 7, 0).is_some());
    }

    /// The check of §5.1 (run by hand, one size and way per process):
    /// `DFV_SECTION_MEASURE=w,h,deepest,way,fill` with way `section` or
    /// `alloc`; prints one JSON line: the time to make the memory (section:
    /// create + map + header; alloc: alloc_zeroed of level 0 and of each
    /// level), the time to write every byte once (fill=1, as a load and the
    /// level builder do), and the process's peak working set and private bytes.
    #[test]
    #[ignore = "a measurement"]
    fn measure_against_alloc_zeroed() {
        use std::alloc::{alloc_zeroed, dealloc, Layout};
        use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
        use windows::Win32::System::Threading::GetCurrentProcess;
        let Ok(spec) = std::env::var("DFV_SECTION_MEASURE") else { return };
        let f: Vec<&str> = spec.split(',').collect();
        let (w, h, deepest): (u32, u32, u32) = (f[0].parse().unwrap(), f[1].parse().unwrap(), f[2].parse().unwrap());
        let (way, fill) = (f[3], f.get(4) == Some(&"1"));
        let sizes: Vec<usize> = (0..=deepest).map(|k| (w >> k) as usize * (h >> k) as usize * 3).collect();
        let t0 = std::time::Instant::now();
        let mut blocks: Vec<(*mut u8, usize)> = Vec::new();
        let mut section = None;
        if way == "section" {
            let s = Section::create(w, h, deepest, 3144).expect("a section");
            for k in 0..=deepest as usize {
                blocks.push((s.level_ptr(k).unwrap().as_ptr(), sizes[k]));
            }
            section = Some(s);
        } else {
            for &n in &sizes {
                // SAFETY: a non-zero size.
                let p = unsafe { alloc_zeroed(Layout::array::<u8>(n).unwrap()) };
                assert!(!p.is_null());
                blocks.push((p, n));
            }
        }
        let make_ms = t0.elapsed().as_secs_f64() * 1e3;
        let t1 = std::time::Instant::now();
        if fill {
            for &(p, n) in &blocks {
                // SAFETY: the block just made, n bytes.
                unsafe { std::ptr::write_bytes(p, 0x5a, n) };
            }
        }
        let fill_ms = t1.elapsed().as_secs_f64() * 1e3;
        let mut pmc = PROCESS_MEMORY_COUNTERS { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
        // SAFETY: our own process; a struct to fill.
        let _ = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut pmc, pmc.cb) };
        println!(
            "{{\"way\":\"{way}\",\"bytes\":{},\"make_ms\":{make_ms:.3},\"fill_ms\":{fill_ms:.1},\"peak_ws\":{},\"peak_private\":{}}}",
            sizes.iter().sum::<usize>(),
            pmc.PeakWorkingSetSize,
            pmc.PeakPagefileUsage
        );
        if way != "section" {
            for (p, n) in blocks {
                // SAFETY: allocated above with this layout.
                unsafe { dealloc(p, Layout::array::<u8>(n).unwrap()) };
            }
        }
        drop(section);
    }

    #[test]
    fn header_writer() {
        let p = plan(1000, 600, 1, 0).unwrap();
        let h = header(&p);
        assert_eq!(h.len(), 80 + 2 * 32);
        let u32_at = |i: usize| u32::from_le_bytes(h[i..i + 4].try_into().unwrap());
        let u64_at = |i: usize| u64::from_le_bytes(h[i..i + 8].try_into().unwrap());
        assert_eq!(&h[..8], b"DFVATT1\0");
        assert_eq!((u32_at(8), u32_at(12), u64_at(16), u32_at(24), u32_at(28)), (1, 0, p.size, 2, 0));
        assert_eq!((u64_at(32), u64_at(40), u64_at(48)), (4096, 64 * 1024, 0));
        assert_eq!((u64_at(56), u64_at(64), u64_at(72)), (4096 + 64 * 1024, 64 * 1024, 0));
        for (k, l) in p.levels.iter().enumerate() {
            let e = 80 + 32 * k;
            assert_eq!((u64_at(e), u32_at(e + 8), u32_at(e + 12), u64_at(e + 16), u64_at(e + 24)),
                       (l.offset, l.width, l.height, l.stride, l.bytes));
        }
    }

    #[test]
    fn section_copy_json_and_reply() {
        let rows: Vec<u8> = (0..70 * 50 * 3).map(|i| (i % 251) as u8).collect();
        let l1: Vec<u8> = (0..35 * 25 * 3).map(|i| (i % 7) as u8 + 1).collect();
        let s = Section::copy_of(70, 50, 1, 10, &rows, &|k| (k == 1).then_some(&l1[..])).expect("a section");
        assert!(s.name.starts_with(&format!(r"Local\DeepFieldViewer-{}-", std::process::id())));
        // SAFETY: the levels are inside the view; nothing writes them now.
        let l0 = unsafe { std::slice::from_raw_parts(s.level_ptr(0).unwrap().as_ptr(), 70 * 50 * 3) };
        assert_eq!(l0, &rows[..], "level 0 copied in");
        let got1 = unsafe { std::slice::from_raw_parts(s.level_ptr(1).unwrap().as_ptr(), 35 * 25 * 3) };
        assert_eq!(got1, &l1[..], "level 1 copied in");
        assert_eq!(s.state(), LOADED);
        // A level not given stays zero; a size that is not the plan's makes none.
        let z = Section::copy_of(70, 50, 1, 0, &rows, &|_| None).unwrap();
        let z1 = unsafe { std::slice::from_raw_parts(z.level_ptr(1).unwrap().as_ptr(), 35 * 25 * 3) };
        assert!(z1.iter().all(|&b| b == 0));
        assert!(Section::copy_of(70, 50, 1, 0, &rows[1..], &|_| None).is_none());
        s.set_state(LOADING);
        assert_eq!(s.state(), LOADING);
        assert!(s.write_json("{\"a\":1}"));
        s.set_state(HANDED_OFF);
        assert_eq!(s.state(), HANDED_OFF);
        assert!(s.reply().is_none());
        assert_eq!(s.plan.json_cap, 128 * 1024, "64 KiB + 2 * 10, rounded up");
        assert!(!s.write_json(&"x".repeat(128 * 1024 + 1)));
        assert_eq!(Arc::strong_count(&s), 1);
    }
}
