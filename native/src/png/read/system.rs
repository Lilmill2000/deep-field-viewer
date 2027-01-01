//! Inflating with the zlib that belongs to the system: another way for one
//! thread, on macOS, where Apple has made its own for its processors (P6-N3d).
//! Off (`SYSTEM_FIRST`) until `png_parts_timed` has shown it to be faster than
//! inflate.rs on an Apple chip; `dfv_png_tune(7, 2)` asks for it.
//!
//! It is found at run time, so the program links to nothing more, and where it
//! isn't there inflate.rs does the work. So it does as soon as the library
//! refuses anything: from the file's start, with what was handed on already
//! left out. Pixels, errors and their words are then inflate.rs's in every
//! case; a damaged file only takes longer.
use super::super::zl;
use super::inflate::{check_zlib_header, Error, Seg, SegSource};
use super::pipe::{ChunkSource, Parts, SerialSource, Watch};
use super::store::Store;
use crate::zeroed;
use std::ffi::{c_char, c_int, c_uint, c_ulong, c_void, CStr};
use std::sync::{Arc, OnceLock};

/// Whether one thread inflates with the system's zlib unless told otherwise.
pub const SYSTEM_FIRST: bool = false;

/// `z_stream` of zlib.h.
#[repr(C)]
struct ZStream {
    next_in: *const u8,
    avail_in: c_uint,
    total_in: c_ulong,
    next_out: *mut u8,
    avail_out: c_uint,
    total_out: c_ulong,
    msg: *const c_char,
    state: *mut c_void,
    alloc: [*mut c_void; 3],
    data_type: c_int,
    adler: c_ulong,
    reserved: c_ulong,
}

struct Lib {
    init: unsafe extern "C" fn(*mut ZStream, c_int, *const c_char, c_int) -> c_int,
    inflate: unsafe extern "C" fn(*mut ZStream, c_int) -> c_int,
    end: unsafe extern "C" fn(*mut ZStream) -> c_int,
    version: unsafe extern "C" fn() -> *const c_char,
}

extern "C" {
    fn dlopen(name: *const c_char, how: c_int) -> *mut c_void;
    fn dlsym(lib: *mut c_void, name: *const c_char) -> *mut c_void;
}

/// The function `name` of the library `lib`.
///
/// # Safety
/// `F` must be the type of a pointer to that function.
pub unsafe fn find<F: Copy>(lib: &CStr, name: &CStr) -> Option<F> {
    const { assert!(size_of::<F>() == size_of::<*mut c_void>()) };
    // (2: every name is looked for now. A library once open stays so.)
    let lib = dlopen(lib.as_ptr(), 2);
    let f = if lib.is_null() { lib } else { dlsym(lib, name.as_ptr()) };
    (!f.is_null()).then(|| std::mem::transmute_copy(&f))
}

fn lib() -> Option<&'static Lib> {
    static LIB: OnceLock<Option<Lib>> = OnceLock::new();
    LIB.get_or_init(|| {
        let name = if cfg!(target_os = "macos") { c"/usr/lib/libz.1.dylib" } else { c"libz.so.1" };
        // SAFETY: the types are zlib.h's.
        unsafe {
            Some(Lib {
                init: find(name, c"inflateInit2_")?,
                inflate: find(name, c"inflate")?,
                end: find(name, c"inflateEnd")?,
                version: find(name, c"zlibVersion")?,
            })
        }
    })
    .as_ref()
}

/// Which zlib it is; None where there is none.
#[cfg(test)]
pub fn version() -> Option<String> {
    // SAFETY: a string that stays.
    lib().map(|l| unsafe { CStr::from_ptr((l.version)()) }.to_string_lossy().into_owned())
}

/// Raw deflate, a piece at a time.
pub struct Zlib {
    /// (Boxed: zlib keeps a pointer back to it.)
    strm: Box<ZStream>,
    lib: &'static Lib,
}

impl Zlib {
    /// None where the system has none, or no memory for it.
    pub fn new() -> Option<Zlib> {
        let lib = lib()?;
        // SAFETY: a `z_stream` of zeros is one that asks for zlib's own allocator.
        let mut strm: Box<ZStream> = Box::new(unsafe { std::mem::zeroed() });
        // SAFETY: as zlib.h has it, with the library's own version.
        let r = unsafe { (lib.init)(&mut *strm, -15, (lib.version)(), size_of::<ZStream>() as c_int) };
        (r == 0).then_some(Zlib { strm, lib })
    }

    /// Inflate from `input` into `out`: (bytes used, bytes made, the stream's
    /// end was reached). None when the library refuses.
    pub fn step(&mut self, input: &[u8], out: &mut [u8]) -> Option<(usize, usize, bool)> {
        let (give, room) = (input.len().min(1 << 30), out.len().min(1 << 30));
        let s = &mut *self.strm;
        (s.next_in, s.avail_in) = (input.as_ptr(), give as c_uint);
        (s.next_out, s.avail_out) = (out.as_mut_ptr(), room as c_uint);
        // SAFETY: made by `new`; both runs are live for the lengths given.
        let r = unsafe { (self.lib.inflate)(s, 0) };
        // (-5: nothing could be done, for want of input or room.)
        matches!(r, 0 | 1 | -5).then(|| (give - s.avail_in as usize, room - s.avail_out as usize, r == 1))
    }
}

impl Drop for Zlib {
    fn drop(&mut self) {
        // SAFETY: made by `new`.
        unsafe { (self.lib.end)(&mut *self.strm) };
    }
}

/// `SerialSource` with the system's zlib.
pub struct SystemSource<'a> {
    z: Zlib,
    store: Arc<Store>,
    seg: Arc<Seg>,
    /// Which segment that is, and how much of it is used.
    at: (usize, usize),
    out: Vec<u8>,
    /// Bytes handed on so far.
    given: u64,
    adler: Option<u32>,
    sum_bad: bool,
    done: bool,
    /// The same file from its start, for inflate.rs.
    again: Box<dyn Fn() -> Result<Arc<Store>, Error> + 'a>,
    own: Option<(SerialSource, Arc<Store>)>,
    watch: &'a Watch,
}

impl<'a> SystemSource<'a> {
    /// None where the system's zlib can't be had.
    pub fn new(
        store: Arc<Store>, chunk: usize, check: bool, watch: &'a Watch, again: Box<dyn Fn() -> Result<Arc<Store>, Error> + 'a>,
    ) -> Result<Option<SystemSource<'a>>, Error> {
        let Some(z) = Zlib::new() else { return Ok(None) };
        let seg = store.get(0)?;
        if seg.valid < 2 {
            return Err(Error::Truncated);
        }
        check_zlib_header(seg.data[0], seg.data[1])?;
        Ok(Some(SystemSource {
            z, store, seg, at: (0, 2), out: zeroed(chunk)?, given: 0, adler: check.then_some(1), sum_bad: false, done: false, again, own: None, watch,
        }))
    }

    /// A checksum of the file didn't match, in what inflate.rs read of it.
    pub fn crc_bad(&self) -> bool {
        self.own.as_ref().is_some_and(|(_, store)| store.crc_bad())
    }

    /// What the segment at hand still holds; the next one when that is nothing.
    fn input(&mut self) -> Result<&[u8], Error> {
        if self.at.1 == self.seg.valid && !self.seg.last {
            self.seg = self.store.get(self.at.0 + 1)?;
            self.at = (self.at.0 + 1, 0);
        }
        Ok(&self.seg.data[self.at.1..self.seg.valid])
    }

    /// The four bytes after the stream; None if the file ends before them.
    fn trailer(&mut self) -> Option<u32> {
        let mut sum = 0;
        for _ in 0..4 {
            sum = sum << 8 | *self.input().ok()?.first()? as u32;
            self.at.1 += 1;
        }
        Some(sum)
    }

    /// Fill `out`: how much there is. None when inflate.rs has to see to it.
    fn fill(&mut self) -> Option<usize> {
        let mut n = 0;
        while n < self.out.len() && !self.done {
            self.input().ok()?;
            let input = &self.seg.data[self.at.1..self.seg.valid];
            let (used, made, over) = self.z.step(input, &mut self.out[n..])?;
            if used + made == 0 && !over {
                return None; // the file ends here
            }
            self.at.1 += used;
            n += made;
            self.done = over;
        }
        Some(n)
    }

    /// inflate.rs from the start, up to what was handed on.
    fn by_own_loop(&mut self) -> Result<Option<Parts>, Error> {
        if self.own.is_none() {
            let store = (self.again)()?;
            self.own = Some((SerialSource::new(store.clone(), self.out.len(), self.adler.is_some())?, store));
        }
        let own = &mut self.own.as_mut().expect("just made").0;
        loop {
            let Some([(p, n), rest]) = own.next()? else {
                self.sum_bad = own.sum_bad();
                return Ok(None);
            };
            let skip = self.given.min(n as u64) as usize;
            self.given -= skip as u64;
            if skip < n {
                // SAFETY: `n` bytes are at `p`.
                return Ok(Some([(unsafe { p.add(skip) }, n - skip), rest]));
            }
            if self.watch.stopped() {
                return Err(Error::Cancelled);
            }
        }
    }
}

impl ChunkSource for SystemSource<'_> {
    fn next(&mut self) -> Result<Option<Parts>, Error> {
        if self.own.is_none() {
            if self.done {
                return Ok(None);
            }
            if let Some(n) = self.fill() {
                if let Some(sum) = self.adler.as_mut() {
                    *sum = zl::adler32_more(*sum, &self.out[..n]);
                }
                if self.done && self.adler.is_some() {
                    self.sum_bad = self.trailer() != self.adler;
                }
                self.given += n as u64;
                return Ok((n > 0).then(|| [(self.out.as_ptr(), n), (std::ptr::null(), 0)]));
            }
        }
        self.by_own_loop()
    }

    fn sum_bad(&self) -> bool {
        self.sum_bad
    }
}
