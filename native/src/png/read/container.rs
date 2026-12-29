//! PNG container: the chunks before the image data, and the IDAT payload as
//! one byte stream.
use super::super::zl;
use super::inflate::Error;
use crate::zeroed;
use std::io::{Read, Seek, SeekFrom};

pub trait ReadSeek: Read + Seek + Send {}
impl<T: Read + Seek + Send> ReadSeek for T {}

/// std's BufReader, but for memory that is refused: that ends the program there.
pub struct Input {
    r: Box<dyn ReadSeek>,
    buf: Vec<u8>,
    /// What of `buf` was read and not yet handed on.
    at: usize,
    end: usize,
}

impl Input {
    pub fn new(r: Box<dyn ReadSeek>, room: usize) -> Result<Input, Error> {
        Ok(Input { r, buf: zeroed(room)?, at: 0, end: 0 })
    }

    fn skip(&mut self, n: u64) -> std::io::Result<()> {
        let here = (self.end - self.at) as u64;
        self.at += n.min(here) as usize;
        if n > here {
            self.r.seek(SeekFrom::Current((n - here) as i64))?;
        }
        Ok(())
    }
}

impl Read for Input {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if self.at == self.end {
            if out.len() >= self.buf.len() {
                return self.r.read(out);
            }
            (self.at, self.end) = (0, 0);
            self.end = self.r.read(&mut self.buf)?;
        }
        let n = out.len().min(self.end - self.at);
        out[..n].copy_from_slice(&self.buf[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

/// A cursor over memory the caller keeps alive for the whole call.
pub struct RawCursor {
    ptr: *const u8,
    len: usize,
    pos: usize,
}

// SAFETY: the cursor only reads `ptr[..len]`, which the caller of the exported
// function keeps valid and unchanged until that function returns, and every
// task that could hold the cursor has ended by then (they run inside a scope
// of the shared pool that the exported function waits for).
unsafe impl Send for RawCursor {}

impl RawCursor {
    /// # Safety
    /// `ptr[..len]` must stay valid and unchanged for as long as the cursor lives.
    pub unsafe fn new(ptr: *const u8, len: usize) -> RawCursor {
        RawCursor { ptr, len, pos: 0 }
    }
}

impl Read for RawCursor {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = buf.len().min(self.len - self.pos);
        if n > 0 {
            // SAFETY: `pos + n <= len` (seek keeps `pos <= len`), and `buf` holds at least `n` bytes.
            unsafe { std::ptr::copy_nonoverlapping(self.ptr.add(self.pos), buf.as_mut_ptr(), n) };
        }
        self.pos += n;
        Ok(n)
    }
}

impl Seek for RawCursor {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        let new = match to {
            SeekFrom::Start(o) => o as i128,
            SeekFrom::Current(o) => self.pos as i128 + o as i128,
            SeekFrom::End(o) => self.len as i128 + o as i128,
        };
        if new < 0 {
            return Err(std::io::Error::from(std::io::ErrorKind::InvalidInput));
        }
        self.pos = (new as u128).min(self.len as u128) as usize;
        Ok(self.pos as u64)
    }
}

#[derive(Default, Clone)]
pub struct Header {
    pub width: u32,
    pub height: u32,
    pub bit_depth: u8,
    pub color_type: u8,
    pub interlace: u8,
    /// RGB triples.
    pub palette: Vec<u8>,
    pub trns: Vec<u8>,
    pub has_trns: bool,
    /// Where the compressed profile of an iCCP chunk lies in the file (a zlib
    /// stream), and how long it is; (0, 0) without one.
    pub icc: (u64, u64),
    pub phys: Option<(u32, u32, u8)>,
    pub gamma: Option<u32>,
    pub srgb: Option<u8>,
    pub first_idat_len: u32,
    /// A chunk before the pixel data does not match its checksum, has a name
    /// that is not four letters, or is one that a reader must know and this
    /// one does not.
    pub crc_bad: bool,
}

impl Header {
    pub fn channels(&self) -> usize {
        match self.color_type {
            0 | 3 => 1,
            4 => 2,
            2 => 3,
            _ => 4,
        }
    }
    /// Bits in one pixel.
    pub fn pixel_bits(&self) -> usize {
        self.channels() * self.bit_depth as usize
    }
    /// Bytes in a row of `w` pixels, without the filter byte.
    pub fn row_bytes(&self, w: usize) -> usize {
        (w * self.pixel_bits()).div_ceil(8)
    }
    /// The distance the row filters look back.
    pub fn bpp(&self) -> usize {
        self.pixel_bits().div_ceil(8).max(1)
    }
    /// Size of the whole inflated image stream.
    pub fn inflated_size(&self) -> u64 {
        let (w, h) = (self.width as usize, self.height as usize);
        if self.interlace == 0 {
            return h as u64 * (self.row_bytes(w) as u64 + 1);
        }
        let mut total = 0u64;
        for p in 0..7 {
            let (pw, ph) = pass_size(p, w, h);
            if pw > 0 && ph > 0 {
                total += ph as u64 * (self.row_bytes(pw) as u64 + 1);
            }
        }
        total
    }
}

pub const A7_XS: [usize; 7] = [0, 4, 0, 2, 0, 1, 0];
pub const A7_YS: [usize; 7] = [0, 0, 4, 0, 2, 0, 1];
pub const A7_DX: [usize; 7] = [8, 8, 4, 4, 2, 2, 1];
pub const A7_DY: [usize; 7] = [8, 8, 8, 4, 4, 2, 2];

pub fn pass_size(p: usize, w: usize, h: usize) -> (usize, usize) {
    let pw = if w > A7_XS[p] { (w - A7_XS[p]).div_ceil(A7_DX[p]) } else { 0 };
    let ph = if h > A7_YS[p] { (h - A7_YS[p]).div_ceil(A7_DY[p]) } else { 0 };
    (pw, ph)
}

/// Read the 4-byte checksum that ends a chunk and compare it.
fn crc_ok(r: &mut Input, tag: &[u8; 4], data: &[u8]) -> Result<bool, Error> {
    let mut c = [0u8; 4];
    read_exact(r, &mut c)?;
    Ok(zl::crc32(zl::crc32(0, tag), data) == u32::from_be_bytes(c))
}

/// Read the rest of a chunk without keeping it (`len` bytes of data, of
/// which `seen` were read already, then the checksum) and say whether the
/// checksum matches. A chunk too long to be worth reading for that is
/// stepped over and passes.
fn rest_ok(r: &mut Input, tag: &[u8; 4], seen: &[u8], len: usize) -> Result<bool, Error> {
    let left = len - seen.len();
    if len > SUMMED_UP_TO {
        skip(r, left as u64 + 4)?;
        return Ok(true);
    }
    let mut sum = zl::crc32(zl::crc32(0, tag), seen);
    let mut buf = [0u8; 4096];
    let mut left = left;
    while left > 0 {
        let n = left.min(buf.len());
        read_exact(r, &mut buf[..n])?;
        sum = zl::crc32(sum, &buf[..n]);
        left -= n;
    }
    let mut c = [0u8; 4];
    read_exact(r, &mut c)?;
    Ok(sum == u32::from_be_bytes(c))
}

/// Chunks up to this long that are not otherwise read are read all the same,
/// for their checksum.
const SUMMED_UP_TO: usize = 1 << 20;

/// Is a tRNS chunk of this length one the colour type can have? A grey
/// picture names one grey level (two bytes), an RGB picture one colour (six),
/// a palette has up to 256 alphas; pictures with an alpha channel have none.
fn trns_fits(color_type: u8, len: usize) -> bool {
    match color_type {
        0 => len == 2,
        2 => len == 6,
        3 => (1..=256).contains(&len),
        _ => false,
    }
}

/// The file can't be read on; or there is no memory for that, and nothing is wrong with it.
fn failed(e: std::io::Error) -> Error {
    if crate::no_memory(&e) { Error::NoMemory } else { Error::Io }
}

fn read_exact(r: &mut Input, buf: &mut [u8]) -> Result<(), Error> {
    r.read_exact(buf).map_err(|e| if e.kind() == std::io::ErrorKind::UnexpectedEof { Error::Truncated } else { failed(e) })
}

const SIG: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];

/// Read everything up to the first IDAT chunk, leaving the reader at the
/// first byte of its payload.
pub fn read_header(r: &mut Input) -> Result<Header, Error> {
    let mut sig = [0u8; 8];
    r.read_exact(&mut sig).map_err(|e| if e.kind() == std::io::ErrorKind::UnexpectedEof { Error::NotPng } else { failed(e) })?;
    if sig != SIG {
        return Err(Error::NotPng);
    }
    let mut h = Header::default();
    let mut first = true;
    // Where the chunk being read starts in the file.
    let mut at = 8u64;
    loop {
        let mut ch = [0u8; 8];
        read_exact(r, &mut ch)?;
        let len = u32::from_be_bytes([ch[0], ch[1], ch[2], ch[3]]);
        let tag = [ch[4], ch[5], ch[6], ch[7]];
        if len > 0x7fff_ffff {
            return Err(Error::BadHeader);
        }
        let data_at = at + 8;
        at = data_at + len as u64 + 4;
        if first {
            if &tag != b"IHDR" || len != 13 {
                return Err(Error::BadHeader);
            }
            let mut d = [0u8; 13];
            read_exact(r, &mut d)?;
            h.crc_bad |= !crc_ok(r, &tag, &d)?;
            h.width = u32::from_be_bytes([d[0], d[1], d[2], d[3]]);
            h.height = u32::from_be_bytes([d[4], d[5], d[6], d[7]]);
            h.bit_depth = d[8];
            h.color_type = d[9];
            h.interlace = d[12];
            if h.width == 0 || h.height == 0 || h.width > 0x7fff_ffff || h.height > 0x7fff_ffff {
                return Err(Error::BadHeader);
            }
            let ok = match h.color_type {
                0 => matches!(h.bit_depth, 1 | 2 | 4 | 8 | 16),
                3 => matches!(h.bit_depth, 1 | 2 | 4 | 8),
                2 | 4 | 6 => matches!(h.bit_depth, 8 | 16),
                _ => false,
            };
            if !ok || d[10] != 0 || d[11] != 0 || h.interlace > 1 {
                return Err(Error::BadHeader);
            }
            first = false;
            continue;
        }
        let len = len as usize;
        // Damage to a chunk before the pixel data must not go unnoticed: a
        // tRNS whose name has one bit flipped reads as a chunk nobody knows,
        // and stepping over it would give a picture without its transparency
        // and no warning. So the checksum of every chunk here is compared,
        // not only of those that are used; a name that is not four letters
        // counts as damage, and so does a chunk that the format says a reader
        // must know (capital first letter) and this one does not. The price:
        // a file with a wrong checksum on a comment it could do without is
        // now reported as damaged (as libpng reports it), though every pixel
        // is right.
        if !tag.iter().all(|b| b.is_ascii_alphabetic()) {
            h.crc_bad = true;
        }
        match &tag {
            b"IDAT" => {
                h.first_idat_len = len as u32;
                return Ok(h);
            }
            b"IEND" => return Err(Error::Truncated),
            b"PLTE" if len <= 768 && len % 3 == 0 => {
                h.palette = zeroed(len)?;
                read_exact(r, &mut h.palette)?;
                h.crc_bad |= !crc_ok(r, &tag, &h.palette)?;
            }
            // The first tRNS of a length that its colour type can have is
            // the one that counts; any other is stepped over like a chunk
            // nobody knows.
            b"tRNS" if !h.has_trns && trns_fits(h.color_type, len) => {
                h.trns = zeroed(len)?;
                read_exact(r, &mut h.trns)?;
                h.has_trns = true;
                h.crc_bad |= !crc_ok(r, &tag, &h.trns)?;
            }
            b"iCCP" => {
                // A name of up to 79 bytes, a zero, the compression method
                // (0), then the profile as a zlib stream. Only its place is
                // noted: the caller unpacks it, with a limit on its size.
                let mut d = [0u8; 82];
                let n = len.min(d.len());
                read_exact(r, &mut d[..n])?;
                if let Some(z) = d[..n].iter().position(|&b| b == 0) {
                    if z + 2 <= n && d[z + 1] == 0 && h.icc.1 == 0 {
                        h.icc = (data_at + z as u64 + 2, (len - z - 2) as u64);
                    }
                }
                h.crc_bad |= !rest_ok(r, &tag, &d[..n], len)?;
            }
            b"pHYs" if len == 9 => {
                let mut d = [0u8; 9];
                read_exact(r, &mut d)?;
                h.phys = Some((
                    u32::from_be_bytes([d[0], d[1], d[2], d[3]]),
                    u32::from_be_bytes([d[4], d[5], d[6], d[7]]),
                    d[8],
                ));
                h.crc_bad |= !crc_ok(r, &tag, &d)?;
            }
            b"gAMA" if len == 4 => {
                let mut d = [0u8; 4];
                read_exact(r, &mut d)?;
                h.gamma = Some(u32::from_be_bytes(d));
                h.crc_bad |= !crc_ok(r, &tag, &d)?;
            }
            b"sRGB" if len == 1 => {
                let mut d = [0u8; 1];
                read_exact(r, &mut d)?;
                h.srgb = Some(d[0]);
                h.crc_bad |= !crc_ok(r, &tag, &d)?;
            }
            _ => {
                // PLTE of an impossible length lands here too.
                h.crc_bad |= tag[0].is_ascii_uppercase();
                h.crc_bad |= !rest_ok(r, &tag, &[], len)?;
            }
        }
    }
}

fn skip(r: &mut Input, n: u64) -> Result<(), Error> {
    r.skip(n).map_err(failed)
}

/// The IDAT chunks' payload as one stream.
pub struct IdatReader {
    r: Input,
    remaining: u64,
    ended: bool,
    /// Checksum of the chunk being read so far, if checksums are wanted.
    /// (crc32fast, not zlib-rs: on a file whose pixel data barely compresses
    /// the thread that reads is what the decode waits for, and this sums
    /// twice as fast.)
    crc: Option<crc32fast::Hasher>,
    /// Some IDAT chunk did not match its checksum, or the file stops before
    /// the end of one.
    pub crc_bad: bool,
}

fn idat_crc() -> crc32fast::Hasher {
    let mut sum = crc32fast::Hasher::new();
    sum.update(b"IDAT");
    sum
}

impl IdatReader {
    pub fn new(r: Input, first_len: u32, check: bool) -> IdatReader {
        IdatReader { r, remaining: first_len as u64, ended: false, crc: check.then(idat_crc), crc_bad: false }
    }

    fn read_some(&mut self, buf: &mut [u8]) -> Result<usize, Error> {
        loop {
            match self.r.read(buf) {
                Ok(n) => return Ok(n),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(failed(e)),
            }
        }
    }

    /// Fill `buf` as far as the stream goes; a short count means the end
    /// (the last IDAT, or the end of a cut-off file).
    pub fn fill(&mut self, buf: &mut [u8]) -> Result<usize, Error> {
        let mut filled = 0;
        while filled < buf.len() && !self.ended {
            if self.remaining == 0 {
                // CRC of the chunk just finished, then the next chunk's header.
                let mut ch = [0u8; 12];
                let mut got = 0;
                while got < 12 {
                    let n = self.read_some(&mut ch[got..])?;
                    if n == 0 {
                        break;
                    }
                    got += n;
                }
                if let Some(sum) = self.crc.as_mut() {
                    // a file that stops before the checksum counts as a mismatch
                    let sum = std::mem::replace(sum, idat_crc()).finalize();
                    self.crc_bad |= got < 4 || sum != u32::from_be_bytes([ch[0], ch[1], ch[2], ch[3]]);
                }
                if got < 12 || &ch[8..12] != b"IDAT" {
                    self.ended = true;
                    break;
                }
                self.remaining = u32::from_be_bytes([ch[4], ch[5], ch[6], ch[7]]) as u64;
                continue;
            }
            let want = ((buf.len() - filled) as u64).min(self.remaining) as usize;
            let n = self.read_some(&mut buf[filled..filled + want])?;
            if n == 0 {
                // the file stops in the middle of a chunk
                self.ended = true;
                self.crc_bad |= self.crc.is_some();
                break;
            }
            if let Some(sum) = self.crc.as_mut() {
                sum.update(&buf[filled..filled + n]);
            }
            filled += n;
            self.remaining -= n as u64;
        }
        Ok(filled)
    }
}
