//! Thin safe wrappers over zlib-rs (through its C-style API in libz-rs-sys).
//!
//! What the writer allocates here is asked for, not demanded: memory that is
//! not there is `NoMemory`, never the end of the process (a failed allocation
//! in Rust's collections is an abort, which nothing can catch).

use crate::NoMemory;
use libz_rs_sys as z;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, Ordering};

pub const Z_DEFAULT_STRATEGY: i32 = 0;
pub const Z_FILTERED: i32 = 1;

fn new_stream() -> Box<z::z_stream> {
    // All-zero is a valid z_stream (null pointers, no allocator callbacks).
    Box::new(unsafe { std::mem::zeroed() })
}

/// Where compressed bytes go: a plain Vec (one block of memory), or the
/// writer's pieces (see encode::Pieces), which never set aside more than
/// they hold.
pub trait Sink {
    /// Free room at the end, at least `min` bytes: (where it starts, how many bytes).
    fn spare(&mut self, min: usize) -> Result<(*mut u8, usize), NoMemory>;
    /// The first `n` bytes of the room `spare` gave last were written.
    ///
    /// # Safety
    /// They were, and `n` is no more than that room.
    unsafe fn commit(&mut self, n: usize);
    /// About `n` more bytes are coming (a Vec sets the room aside at once).
    fn expect(&mut self, _n: usize) -> Result<(), NoMemory> {
        Ok(())
    }
}

impl Sink for Vec<u8> {
    fn spare(&mut self, min: usize) -> Result<(*mut u8, usize), NoMemory> {
        if self.capacity() - self.len() < min {
            crate::could_be::<u8>(self.len(), min.max(1 << 16))?;
            self.try_reserve(min.max(1 << 16)).map_err(|_| NoMemory)?;
        }
        let room = (self.capacity() - self.len()).min(1 << 30);
        // SAFETY: len <= capacity.
        Ok((unsafe { self.as_mut_ptr().add(self.len()) }, room))
    }

    unsafe fn commit(&mut self, n: usize) {
        self.set_len(self.len() + n);
    }

    fn expect(&mut self, n: usize) -> Result<(), NoMemory> {
        crate::could_be::<u8>(self.len(), n)?;
        self.try_reserve(n).map_err(|_| NoMemory)
    }
}

/// Raw-deflate compressor that is reset for every piece it compresses.
pub struct Deflater {
    strm: Box<z::z_stream>, // boxed: zlib keeps a pointer back to it
    /// good_length, max_lazy, nice_length, max_chain for deflateTune; zeros keep the level's own.
    pub tune: [i32; 4],
}

unsafe impl Send for Deflater {}

impl Deflater {
    /// A compressor, or NoMemory when zlib cannot get its state (Z_MEM_ERROR).
    pub fn try_new(level: i32, strategy: i32, mem_level: i32) -> Result<Deflater, NoMemory> {
        let mut strm = new_stream();
        let r = unsafe {
            z::deflateInit2_(&mut *strm, level, z::Z_DEFLATED, -15, mem_level, strategy,
                             z::zlibVersion(), size_of::<z::z_stream>() as i32)
        };
        if r == z::Z_MEM_ERROR {
            // deflateInit2 leaves nothing allocated behind when it fails.
            return Err(NoMemory);
        }
        assert_eq!(r, z::Z_OK, "deflateInit2 failed");
        Ok(Deflater { strm, tune: [0; 4] })
    }

    /// For the tests: as try_new, sure of the memory.
    #[cfg(test)]
    pub fn new(level: i32, strategy: i32, mem_level: i32) -> Deflater {
        Self::try_new(level, strategy, mem_level).expect("no memory for zlib")
    }

    /// Append `input`, deflated from a fresh state, to `out`. With `last` false the
    /// output ends on a byte boundary (sync flush) so that more deflate data can
    /// follow; with `last` true the stream is finished.
    ///
    /// The input is fed in pieces and `stop` is looked at between them, so a
    /// slow level can be abandoned within milliseconds: Ok(false) means it was.
    pub fn try_run<S: Sink + ?Sized>(&mut self, input: &[u8], last: bool, out: &mut S, stop: Option<&AtomicBool>)
                                     -> Result<bool, NoMemory> {
        self.feed(true, input, last, out, stop, &|_| ())
    }

    /// `try_run`, telling the bytes of each piece once it is compressed.
    pub fn try_run_told<S: Sink + ?Sized>(&mut self, input: &[u8], last: bool, out: &mut S, stop: &AtomicBool, told: &dyn Fn(usize))
                                          -> Result<bool, NoMemory> {
        self.feed(true, input, last, out, Some(stop), told)
    }

    /// For the tests: try_run into a Vec, sure of the memory.
    #[cfg(test)]
    pub fn run(&mut self, input: &[u8], last: bool, out: &mut Vec<u8>, stop: Option<&AtomicBool>) -> bool {
        self.feed(true, input, last, out, stop, &|_| ()).expect("no memory")
    }

    /// For the tests: the same, going on from what the last call was given
    /// (which must not have been the last), so that this piece may copy
    /// from that one.
    #[cfg(test)]
    pub fn run_on(&mut self, input: &[u8], last: bool, out: &mut Vec<u8>) {
        self.feed(false, input, last, out, None, &|_| ()).expect("no memory");
    }

    fn feed<S: Sink + ?Sized>(&mut self, fresh: bool, input: &[u8], last: bool, out: &mut S, stop: Option<&AtomicBool>,
                              told: &dyn Fn(usize)) -> Result<bool, NoMemory> {
        // (A few milliseconds of a slow machine's time, for a cancel.)
        const PIECE: usize = 64 << 10;
        assert!(input.len() < u32::MAX as usize);
        let s = &mut *self.strm;
        unsafe {
            if fresh {
                z::deflateReset(s);
                if self.tune[3] != 0 {
                    z::deflateTune(s, self.tune[0], self.tune[1], self.tune[2], self.tune[3]);
                }
            }
            out.expect(z::deflateBound_z(s, input.len()) + 64)?;
            let end = if last { z::Z_FINISH } else { z::Z_SYNC_FLUSH };
            let mut fed = 0;
            loop {
                if stop.is_some_and(|f| f.load(Ordering::Relaxed)) {
                    return Ok(false);
                }
                let take = PIECE.min(input.len() - fed);
                s.next_in = input.as_ptr().add(fed) as *mut u8;
                s.avail_in = take as u32;
                fed += take;
                let flush = if fed == input.len() { end } else { z::Z_NO_FLUSH };
                loop {
                    let (at, room) = out.spare(1 << 12)?;
                    s.next_out = at;
                    s.avail_out = room as u32;
                    let r = z::deflate(s, flush);
                    out.commit(room - s.avail_out as usize);
                    assert!(r == z::Z_OK || r == z::Z_STREAM_END || r == z::Z_BUF_ERROR, "deflate failed: {r}");
                    let done = if flush == z::Z_FINISH { r == z::Z_STREAM_END } else { s.avail_in == 0 && s.avail_out != 0 };
                    if done {
                        break;
                    }
                }
                told(take);
                if fed == input.len() {
                    return Ok(true);
                }
            }
        }
    }
}

impl Drop for Deflater {
    fn drop(&mut self) {
        unsafe {
            z::deflateEnd(&mut *self.strm);
        }
    }
}

/// Raw-deflate decompressor for one independently decodable piece.
pub struct Inflater {
    strm: Box<z::z_stream>,
}

unsafe impl Send for Inflater {}

impl Inflater {
    pub fn new() -> Inflater {
        Self::try_new().expect("no memory for zlib")
    }

    /// A decompressor, or NoMemory when zlib cannot get its state.
    pub fn try_new() -> Result<Inflater, NoMemory> {
        let mut strm = new_stream();
        let r = unsafe { z::inflateInit2_(&mut *strm, -15, z::zlibVersion(), size_of::<z::z_stream>() as i32) };
        if r == z::Z_MEM_ERROR {
            return Err(NoMemory);
        }
        assert_eq!(r, z::Z_OK, "inflateInit2 failed");
        Ok(Inflater { strm })
    }

    /// Inflate `input` into `out`; true when it held exactly `out.len()` bytes
    /// and nothing else. The output can never grow past `out`, whatever the
    /// data claims, so a slab made to inflate to gigabytes costs nothing.
    pub fn run(&mut self, input: &[u8], out: &mut [u8]) -> bool {
        if input.len() >= u32::MAX as usize || out.len() >= u32::MAX as usize {
            return false;
        }
        let fine = |r: i32| r == z::Z_OK || r == z::Z_STREAM_END || r == z::Z_BUF_ERROR;
        let s = &mut *self.strm;
        unsafe {
            if z::inflateReset(s) != z::Z_OK {
                return false;
            }
            s.next_in = input.as_ptr() as *mut u8;
            s.avail_in = input.len() as u32;
            s.next_out = out.as_mut_ptr();
            s.avail_out = out.len() as u32;
            let r = z::inflate(s, z::Z_SYNC_FLUSH);
            if !fine(r) || s.avail_out != 0 {
                return false;
            }
            if r == z::Z_STREAM_END {
                return s.avail_in == 0;
            }
            // `out` is full. What is left of the input may only close the
            // piece (the end-of-block code, an empty stored block): one more
            // byte of output means the slab is longer than its header says.
            let mut spare = [0u8; 1];
            s.next_out = spare.as_mut_ptr();
            s.avail_out = 1;
            let r = z::inflate(s, z::Z_SYNC_FLUSH);
            fine(r) && s.avail_out == 1 && s.avail_in == 0
        }
    }
}

/// One piece of raw deflate, inflated a part at a time.
pub struct Inflating<'a> {
    inf: Inflater,
    data: &'a [u8],
    /// The end of the stream was seen.
    over: bool,
}

impl<'a> Inflating<'a> {
    pub fn new(data: &'a [u8]) -> Result<Inflating<'a>, NoMemory> {
        Ok(Inflating { inf: Inflater::try_new()?, data, over: false })
    }

    /// What `out` is filled to of the stream's next bytes, at most 1 GB.
    fn go(&mut self, out: &mut [u8]) -> Option<usize> {
        let s = &mut *self.inf.strm;
        let (give, room) = (self.data.len().min(1 << 30), out.len().min(1 << 30));
        s.next_in = self.data.as_ptr() as *mut u8;
        s.avail_in = give as u32;
        s.next_out = out.as_mut_ptr();
        s.avail_out = room as u32;
        // SAFETY: `strm` was made by `try_new` and never moves (it is boxed);
        // both runs are live slices of at least the lengths given.
        let r = unsafe { z::inflate(s, z::Z_SYNC_FLUSH) };
        self.data = &self.data[give - s.avail_in as usize..];
        self.over = r == z::Z_STREAM_END;
        matches!(r, z::Z_OK | z::Z_STREAM_END | z::Z_BUF_ERROR).then(|| room - s.avail_out as usize)
    }

    /// The next bytes, as many as `out` takes; false when there aren't that many.
    pub fn fill(&mut self, mut out: &mut [u8]) -> bool {
        while !out.is_empty() {
            match self.go(out) {
                Some(n) if n > 0 => out = &mut out[n..],
                _ => return false,
            }
        }
        true
    }

    /// For the timings: what comes next, and whether anything can.
    #[cfg(test)]
    pub fn some(&mut self, out: &mut [u8]) -> Option<usize> {
        self.go(out)
    }

    #[cfg(test)]
    pub fn is_over(&self) -> bool {
        self.over
    }

    /// Nothing more comes, and the data holds nothing else (as `Inflater::run`).
    pub fn ends(&mut self) -> bool {
        (self.over || self.go(&mut [0]) == Some(0)) && self.data.is_empty()
    }
}

impl Drop for Inflater {
    fn drop(&mut self) {
        unsafe {
            z::inflateEnd(&mut *self.strm);
        }
    }
}

pub fn adler32(data: &[u8]) -> u32 {
    unsafe { z::adler32_z(1, data.as_ptr(), data.len()) as u32 }
}

/// Adler-32 of a byte string followed by `data`, from the first one's.
pub fn adler32_more(adler: u32, data: &[u8]) -> u32 {
    unsafe { z::adler32_z(adler as _, data.as_ptr(), data.len()) as u32 }
}

pub fn crc32(crc: u32, data: &[u8]) -> u32 {
    unsafe { z::crc32_z(crc as _, data.as_ptr(), data.len()) as u32 }
}

/// Adler-32 of two byte strings joined, from each one's Adler-32.
pub fn adler32_combine(a1: u32, a2: u32, len2: u64) -> u32 {
    const MOD: u64 = 65521;
    let rem = len2 % MOD;
    let (s1, s2) = ((a1 & 0xFFFF) as u64, (a1 >> 16) as u64);
    let (t1, t2) = ((a2 & 0xFFFF) as u64, (a2 >> 16) as u64);
    let lo = (s1 + t1 + MOD - 1) % MOD;
    let hi = (s2 + t2 + rem * s1 + MOD - rem) % MOD;
    ((hi << 16) | lo) as u32
}

/// `prefix`, then a complete zlib stream (header and checksum) of `data`: an iCCP chunk's body.
pub fn try_zlib_compress(prefix: &[u8], data: &[u8]) -> Result<Vec<u8>, NoMemory> {
    let mut out = Vec::new();
    out.try_reserve(prefix.len() + 2).map_err(|_| NoMemory)?;
    out.extend_from_slice(prefix);
    out.extend_from_slice(&[0x78, 0xDA]);
    Deflater::try_new(9, Z_DEFAULT_STRATEGY, 8)?.try_run(data, true, &mut out, None)?;
    out.try_reserve(4).map_err(|_| NoMemory)?;
    out.extend_from_slice(&adler32(data).to_be_bytes());
    Ok(out)
}

/// For the tests: a complete zlib stream of `data`.
#[cfg(test)]
pub fn zlib_compress(data: &[u8]) -> Vec<u8> {
    try_zlib_compress(&[], data).expect("no memory")
}
