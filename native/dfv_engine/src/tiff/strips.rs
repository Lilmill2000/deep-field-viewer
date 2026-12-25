//! Decoding one strip or tile of a TIFF (tifffile's `TiffPage.decode` with
//! imagecodecs' codecs: design §5.3, ZSTD from T15, LZMA from P6-W4), the horizontal
//! predictor for bytes, and bringing decoded 8-bit samples to 8-bit RGB
//! (`_tiff_pixels`, imaging.py:489-517, with `to_rgb8`'s alpha step,
//! Appendix A.4). Other sample types are in `samples.rs`.

use std::mem::MaybeUninit;
use std::sync::{Mutex, MutexGuard};

use libz_rs_sys as z;

use super::lzw;
use crate::clib::lzma as lib;

/// The compressions read here (tifffile's codes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    /// 1: the bytes as they are.
    None,
    /// 5.
    Lzw,
    /// 8 (Adobe) and 32946: a zlib stream.
    Deflate,
    /// 32773.
    PackBits,
    /// 50000 (T15).
    Zstd,
    /// 34925: an .xz stream.
    Lzma,
    /// 7, and old-style 6 holding whole JPEG streams: each piece is decoded
    /// by `tiff::jpeg`, never by [`decode`] (and never named by `from_tiff`,
    /// so the whole-TIFF reader does not take it).
    Jpeg,
    /// 2, 3, 4 and 32771, and pictures of other formats (`inside.rs`; P6-F6).
    /// `inside::codec` names them.
    Fax(super::inside::FaxOf),
    Picture(super::inside::Picture),
}

impl Codec {
    pub fn from_tiff(compression: u64) -> Option<Codec> {
        Some(match compression {
            1 => Codec::None,
            5 => Codec::Lzw,
            8 | 32946 => Codec::Deflate,
            32773 => Codec::PackBits,
            // (34926: the number it had at first.)
            50000 | 34926 => Codec::Zstd,
            34925 => Codec::Lzma,
            _ => return None,
        })
    }
}

/// Decode a piece's bytes into `out` (room for the piece's samples, which
/// is imagecodecs' `out=` size); the answer is how many bytes were written.
/// What the data holds past that (rows below the picture in a last strip that
/// is written whole, padding) is not looked at, as in libtiff.
/// What is short of `out.len()` the caller fills with zeros, as tifffile pads
/// a strip that decodes short.
pub fn decode(codec: Codec, data: &[u8], out: &mut [u8]) -> Result<usize, String> {
    match codec {
        Codec::None => {
            // tifffile: more bytes than the piece holds are cut off.
            let n = data.len().min(out.len());
            out[..n].copy_from_slice(&data[..n]);
            Ok(n)
        }
        Codec::Lzw => lzw::decode(data, out).map_err(|e| e.to_string()),
        Codec::Deflate => inflate_zlib_into(data, out),
        Codec::PackBits => packbits_until(data, out, || false),
        Codec::Zstd => zstd(data, out),
        Codec::Lzma => lzma(data, out, Dictionaries::ANY),
        Codec::Jpeg => Err("JPEG pieces are decoded by tiff::jpeg".into()),
        Codec::Fax(_) | Codec::Picture(_) => Err("these pieces are decoded by tiff::inside".into()),
    }
}

/// How [`zstd`]'s error begins when libzstd might decode the data after
/// all.
pub const ZSTD_UNSURE: &str = "the ZSTD data's literals don't add up";

/// ZSTD frames into `out`, as imagecodecs' `zstd_decode(data, out=n)`
/// (libzstd's `ZSTD_decompress`): every byte must belong to a frame, and a
/// frame's content checksum, when it has one, must match. But frames that hold
/// more than `out.len()` bytes are no error (2026-12-22, P6-F6): some programs
/// write a last strip as long as the others, and the picture is all there.
/// Nothing is checked of such a one.
pub fn zstd(data: &[u8], out: &mut [u8]) -> Result<usize, String> {
    zstd_until(data, out, || false)
}

/// The same, asking `stop` before every MiB or so of output.
pub(super) fn zstd_until(mut data: &[u8], out: &mut [u8], stop: impl Fn() -> bool) -> Result<usize, String> {
    use ruzstd::decoding::errors::{FrameDecoderError, ReadFrameHeaderError::SkipFrame};
    use ruzstd::decoding::{BlockDecodingStrategy, FrameDecoder};
    use std::io::Read;
    let mut dec = FrameDecoder::new();
    // (`FrameDecoder::decode_all`, but for the question)
    let mut all = || {
        let mut n = 0;
        while !data.is_empty() && !stop() {
            if n > 0 && n == out.len() {
                break; // (padding, or another frame)
            }
            match dec.init(&mut data) {
                Err(FrameDecoderError::ReadFrameHeaderError(SkipFrame { length, .. })) => {
                    data = data.get(length as usize..).ok_or(FrameDecoderError::FailedToSkipFrame)?;
                    continue;
                }
                begun => begun?,
            }
            while !stop() {
                dec.decode_blocks(&mut data, BlockDecodingStrategy::UptoBytes(1 << 20))?;
                n += dec.read(&mut out[n..]).map_err(FrameDecoderError::FailedToDrainDecodebuffer)?;
                if dec.can_collect() != 0 {
                    return Ok((n, true));
                }
                if dec.is_finished() {
                    break;
                }
            }
        }
        Ok((n, false))
    };
    let (n, over) = all().map_err(zstd_words)?;
    if !over {
        zstd_sum(&dec)?;
    }
    Ok(n)
}

/// What is said of ZSTD data that can't be decoded.
pub(super) fn zstd_words(e: ruzstd::decoding::errors::FrameDecoderError) -> String {
    let e = e.to_string();
    if e.contains("DecodedLiteralCountMismatch") || (e.contains("DecompressLiteralsError") && e.contains("BitstreamReadMismatch")) {
        // ruzstd checks the literals' count and that their bit stream
        // ends where it should; libzstd (Python's imagecodecs) decodes
        // some such damaged blocks anyway, to wrong bytes and no error.
        // Seen on bit-flipped strips.
        format!("{ZSTD_UNSURE} ({e})")
    } else {
        format!("the ZSTD data can't be decoded ({e})")
    }
}

/// The last frame's checksum, when it has one.
pub(super) fn zstd_sum(dec: &ruzstd::decoding::FrameDecoder) -> Result<(), String> {
    if let (Some(said), Some(got)) = (dec.get_checksum_from_data(), dec.get_calculated_checksum()) {
        if said != got {
            return Err("the ZSTD data's checksum does not match".into());
        }
    }
    Ok(())
}

/// A piece's LZMA decoder takes the dictionary that the piece asks for at once,
/// up to 4 GB; `xz -9` asks for 65 MB. Those over this are decoded one at a time.
pub const LZMA_USUAL: u64 = 256 << 20;
static LZMA_HUGE: Mutex<()> = Mutex::new(());

/// What LZMA decoders may take.
#[derive(Clone, Copy, Debug)]
pub struct Dictionaries {
    /// Each of the threads, as the plan has counted it; those over it are
    /// decoded one at a time too.
    pub each: u64,
    /// One of them, of the memory told.
    pub most: u64,
}

impl Dictionaries {
    pub const ANY: Dictionaries = Dictionaries { each: LZMA_USUAL, most: u64::MAX };
}

/// What the decoders leave free of the memory that the system has: the other
/// threads' small needs, whose failure ends the program.
const SPARE: usize = 64 << 20;

/// An .xz stream into `out`, as imagecodecs' `lzma_decode(data, out=n)`:
/// what the stream holds past `out`, or the data past the stream, is not
/// looked at.
pub fn lzma(data: &[u8], out: &mut [u8], may: Dictionaries) -> Result<usize, String> {
    lzma_until(data, out, may, usize::MAX, || false)
}

/// The same, asking `stop` before every `step` bytes of output.
pub(super) fn lzma_until(data: &[u8], out: &mut [u8], may: Dictionaries, step: usize, stop: impl Fn() -> bool) -> Result<usize, String> {
    let mut stream = LzmaStream::new(data, may)?;
    let mut n = 0;
    for part in out.chunks_mut(step) {
        if stop() {
            return Err("stopped".into());
        }
        n += stream.read(part)?;
    }
    stream.end().map(|()| n)
}

/// An .xz stream that is decoded a part at a time.
pub struct LzmaStream<'a> {
    stream: Box<lib::Stream>,
    ended: bool,
    data: std::marker::PhantomData<&'a [u8]>,
    may: Dictionaries,
    /// Let go once the memory is (fields are dropped after `drop`).
    alone: Option<MutexGuard<'static, ()>>,
}

impl Drop for LzmaStream<'_> {
    fn drop(&mut self) {
        // SAFETY: set up by `new`, or all zero, which it takes too.
        unsafe { lib::lzma_end(&mut *self.stream) }
    }
}

impl<'a> LzmaStream<'a> {
    pub fn new(data: &'a [u8], may: Dictionaries) -> Result<LzmaStream<'a>, String> {
        // SAFETY: all zero is what liblzma wants of a new stream.
        let stream: Box<lib::Stream> = Box::new(unsafe { std::mem::zeroed() });
        let mut new = LzmaStream { stream, ended: false, data: std::marker::PhantomData, may, alone: None };
        new.begin(data).map(|()| new)
    }

    /// Goes to the start of the .xz stream `data`.
    fn begin(&mut self, data: &'a [u8]) -> Result<(), String> {
        (self.stream.next_in, self.stream.avail_in) = (data.as_ptr(), data.len());
        // SAFETY: all zero, or a stream before this one; it uses malloc, and
        // answers a null with LZMA_MEM_ERROR. (No memory allowed: `step` is
        // asked for all of it.)
        match unsafe { lib::lzma_stream_decoder(&mut *self.stream, 1, 0) } {
            lib::OK => Ok(()),
            status => Err(lzma_words(status)),
        }
    }

    /// Goes on, up to the end of the input, the output or the stream. Each of
    /// a stream's blocks names its own dictionary.
    fn step(&mut self) -> i32 {
        // SAFETY: the stream is set up, its input lives as long as `self`, and
        // the caller says where its output goes.
        let status = unsafe { lib::lzma_code(&mut *self.stream, lib::FINISH) };
        if status != lib::MEMLIMIT_ERROR {
            return status;
        }
        // SAFETY: as above.
        let takes = unsafe { lib::lzma_memusage(&*self.stream) };
        if takes > self.may.most {
            return lib::MEM_ERROR;
        }
        if takes > self.may.each.min(LZMA_USUAL) && self.alone.is_none() {
            self.alone = Some(LZMA_HUGE.lock().unwrap_or_else(|p| p.into_inner()));
        }
        if !crate::sys::room_for(takes as usize, SPARE) {
            return lib::MEM_ERROR;
        }
        // SAFETY: as above; the block's header is read again.
        unsafe { lib::lzma_memlimit_set(&mut *self.stream, takes) }
    }

    /// The next bytes, `out` full of them; fewer when the stream ends first.
    pub fn read(&mut self, out: &mut [u8]) -> Result<usize, String> {
        // (One stream may have ended just where the last part did.)
        if let (true, false, Some(next)) = (self.ended, out.is_empty(), self.after()) {
            self.begin(next)?;
            self.ended = false;
        }
        (self.stream.next_out, self.stream.avail_out) = (out.as_mut_ptr(), out.len());
        while self.stream.avail_out > 0 && !self.ended {
            match self.step() {
                lib::OK => {}
                lib::STREAM_END if self.stream.avail_out > 0 => match self.after() {
                    // (`xz` writes such, and its readers read on.)
                    Some(next) => self.begin(next)?,
                    None => self.ended = true,
                },
                lib::STREAM_END => self.ended = true,
                status => return Err(lzma_words(status)),
            }
        }
        Ok(out.len() - std::mem::take(&mut self.stream.avail_out))
    }

    /// The .xz stream that follows the one that has ended, after zeros or none.
    fn after(&self) -> Option<&'a [u8]> {
        // SAFETY: what is left of the data that `begin` was given.
        let rest = unsafe { std::slice::from_raw_parts(self.stream.next_in, self.stream.avail_in) };
        let zeros = rest.iter().position(|&b| b != 0)?;
        Some(&rest[zeros..]).filter(|next| next.starts_with(b"\xFD7zXZ\0"))
    }

    /// After the last `read`: what the stream says of its contents is checked,
    /// if nothing more is in it.
    pub fn end(mut self) -> Result<(), String> {
        while !self.ended {
            // (Without room for output.)
            match self.step() {
                lib::OK => {}
                // (More than was asked for: not looked at. When it is the data
                // that ends, no byte of it is left.)
                lib::BUF_ERROR if self.stream.avail_in > 0 => break,
                lib::STREAM_END => self.ended = true,
                status => return Err(lzma_words(status)),
            }
        }
        Ok(())
    }
}

fn lzma_words(status: i32) -> String {
    match status {
        lib::MEM_ERROR => super::jpeg::NO_ROOM.into(),
        status => format!("the LZMA data is damaged or cut short (liblzma: {status})"),
    }
}

/// The memory it takes to decode an .xz stream, by the header of its first
/// block; 0 when that can't be read.
pub fn lzma_memory(data: &[u8]) -> u64 {
    let (mut limit, mut used, mut made) = (1, 0, 0);
    // SAFETY: the pointers and sizes describe `data`, and no room for output;
    // without an allocator it uses malloc.
    let status = unsafe {
        lib::lzma_stream_buffer_decode(
            &mut limit,
            0,
            std::ptr::null(),
            data.as_ptr(),
            &mut used,
            data.len(),
            [].as_mut_ptr(),
            &mut made,
            0,
        )
    };
    if status == lib::MEMLIMIT_ERROR {
        limit
    } else {
        0
    }
}

/// PackBits as libtiff's `PackBitsDecode` decodes a strip for libvips (the
/// TIFFs Python reads with libvips, `tiff::vips`; P5-7): runs until `out` is
/// full, the rest of the data not looked at; a run with more than the room
/// left is cut to it, with the warning "Discarding N bytes to avoid buffer
/// overrun" (the first such one is put in `warn`); a run the data ends
/// inside ends the decode. The answer: the bytes written (libtiff's "Not
/// enough data" error when short of `out`). Checked against libvips 8.18 on
/// crafted strips (exact, trailing bytes, either run too long, either run
/// cut, no-op headers), 2026-12-21.
pub fn libtiff_packbits(data: &[u8], out: &mut [u8], warn: &mut Option<String>) -> usize {
    let (mut i, mut pos) = (0usize, 0usize);
    while i < data.len() && pos < out.len() {
        let n = data[i] as i8 as isize;
        i += 1;
        let occ = out.len() - pos;
        if n < 0 {
            if n == -128 {
                continue;
            }
            let mut run = (1 - n) as usize;
            if occ < run {
                warn.get_or_insert_with(|| discarding(run - occ));
                run = occ;
            }
            let Some(&b) = data.get(i) else { break };
            i += 1;
            out[pos..pos + run].fill(b);
            pos += run;
        } else {
            let mut run = n as usize + 1;
            if occ < run {
                warn.get_or_insert_with(|| discarding(run - occ));
                run = occ;
            }
            if data.len() - i < run {
                break;
            }
            out[pos..pos + run].copy_from_slice(&data[i..i + run]);
            i += run;
            pos += run;
        }
    }
    pos
}

/// libtiff's warning of a run that is longer than what is left of the strip.
pub(super) fn discarding(n: usize) -> String {
    format!("Discarding {n} bytes to avoid buffer overrun")
}

/// zlib data as libtiff's `ZIPDecode` inflates a strip for libvips: until
/// `out` is full (a stream that goes on past it, or whose checksum is not
/// there yet, is not looked at further) or the stream ends (short: the
/// caller's "Not enough data" error). Errors in libtiff's words: zlib's
/// message for damaged data (the caller adds "Decoding error at scanline
/// N, "), and "ZLib error: " with zlib's message (none) when the data runs
/// out or asks for a dictionary. Checked against libvips 8.18, 2026-12-21.
pub fn libtiff_inflate(data: &[u8], out: &mut [u8]) -> Result<usize, String> {
    let mut inf = Inflater::new()?;
    let (mut used, mut made) = (0usize, 0usize);
    loop {
        let r = inf.step(data, &mut used, out, &mut made);
        libtiff_inflated(&inf, r)?;
        if r == z::Z_STREAM_END || made == out.len() {
            return Ok(made);
        }
    }
}

/// What libtiff says when `r` was inflate's answer.
pub(super) fn libtiff_inflated(inf: &Inflater, r: i32) -> Result<(), String> {
    match r {
        z::Z_STREAM_END | z::Z_OK => Ok(()),
        z::Z_DATA_ERROR => Err(inf.msg()),
        _ => Err(format!("{LIBTIFF_ZLIB}{}", inf.msg()).trim_end().to_string()),
    }
}

/// How `libtiff_inflate`'s words begin when they are libtiff's whole words.
pub const LIBTIFF_ZLIB: &str = "ZLib error: ";

/// What is said of PackBits data that ends inside a run.
pub(super) const PACKBITS_CUT: &str = "the PackBits data is cut short inside a run";

/// PackBits as imagecodecs' `packbits_decode(data, out=n)`: a run that needs
/// bytes the data does not have is an error; output shorter than `out` is not.
/// More of it is an error too (a TIFF's pieces go by `packbits_until`).
pub fn packbits(data: &[u8], out: &mut [u8]) -> Result<usize, String> {
    packbits_runs(data, out, || false, false)
}

/// The same for a TIFF's piece, asking `stop` every 256 KiB of `data`: once
/// `out` is full, the rest is not looked at.
#[inline]
pub(super) fn packbits_until(data: &[u8], out: &mut [u8], stop: impl Fn() -> bool) -> Result<usize, String> {
    packbits_runs(data, out, stop, true)
}

#[inline]
fn packbits_runs(data: &[u8], out: &mut [u8], stop: impl Fn() -> bool, more: bool) -> Result<usize, String> {
    let (mut i, mut pos, mut ask) = (0usize, 0usize, 0usize);
    while i < data.len() {
        if more && pos == out.len() {
            break;
        }
        if i >= ask {
            if stop() {
                return Err("stopped".into());
            }
            ask = i + (256 << 10);
        }
        let n = data[i] as i8;
        i += 1;
        if n >= 0 {
            let mut run = n as usize + 1;
            if i + run > data.len() {
                if n == 0 && i == data.len() {
                    break; // imagecodecs: a last byte of 0 ends the data quietly
                }
                return Err(PACKBITS_CUT.into());
            }
            if pos + run > out.len() {
                if !more {
                    return Err("the PackBits data holds more than the piece".into());
                }
                run = out.len() - pos;
            }
            out[pos..pos + run].copy_from_slice(&data[i..i + run]);
            i += run;
            pos += run;
        } else if n != -128 {
            let mut run = (1 - n as isize) as usize;
            if i >= data.len() {
                return Err(PACKBITS_CUT.into());
            }
            if pos + run > out.len() {
                if !more {
                    return Err("the PackBits data holds more than the piece".into());
                }
                run = out.len() - pos;
            }
            out[pos..pos + run].fill(data[i]);
            i += 1;
            pos += run;
        }
    }
    Ok(pos)
}

/// A zlib inflate stream, ended when dropped.
pub(crate) struct Inflater {
    strm: Box<MaybeUninit<z::z_stream>>,
}

impl Inflater {
    pub(super) fn new() -> Result<Inflater, String> {
        Inflater::with_bits(15)
    }

    /// zlib's `windowBits`: 15 a zlib stream, 47 zlib or gzip by its header
    /// (Python's `zlib.decompressobj(47)`).
    pub(crate) fn with_bits(bits: i32) -> Result<Inflater, String> {
        // All-zero is a valid z_stream (null pointers, no allocator callbacks).
        let mut strm: Box<MaybeUninit<z::z_stream>> = Box::new(MaybeUninit::zeroed());
        // SAFETY: a zeroed, boxed stream, as zlib's init wants.
        let r = unsafe {
            z::inflateInit2_(strm.as_mut_ptr(), bits, z::zlibVersion(), std::mem::size_of::<z::z_stream>() as i32)
        };
        if r == z::Z_MEM_ERROR {
            // (Not every reader looks why.)
            crate::room::leave_out();
            return Err(super::jpeg::NO_ROOM.into());
        }
        if r != z::Z_OK {
            return Err(format!("inflateInit2 gave {r}"));
        }
        Ok(Inflater { strm })
    }

    /// zlib's message for the last error ("" when it set none).
    pub(crate) fn msg(&self) -> String {
        // SAFETY: initialised by inflateInit2_; `msg` is null or a static C string.
        let s = unsafe { &*self.strm.as_ptr() };
        if s.msg.is_null() {
            return String::new();
        }
        unsafe { std::ffi::CStr::from_ptr(s.msg) }.to_string_lossy().into_owned()
    }

    /// One inflate call on `input[*used..]` into `out[*made..]`; moves both on.
    pub(crate) fn step(&mut self, input: &[u8], used: &mut usize, out: &mut [u8], made: &mut usize) -> i32 {
        // SAFETY: initialised by inflateInit2_.
        let s = unsafe { &mut *self.strm.as_mut_ptr() };
        let ins = (input.len() - *used).min(u32::MAX as usize);
        let outs = (out.len() - *made).min(u32::MAX as usize);
        s.next_in = input[*used..].as_ptr() as *mut u8;
        s.avail_in = ins as u32;
        s.next_out = out[*made..].as_mut_ptr();
        s.avail_out = outs as u32;
        // SAFETY: the pointers and counts describe live parts of `input` and `out`.
        let r = unsafe { z::inflate(s, z::Z_NO_FLUSH) };
        *used += ins - s.avail_in as usize;
        *made += outs - s.avail_out as usize;
        if r == z::Z_MEM_ERROR {
            crate::room::leave_out();
        }
        r
    }
}

impl Drop for Inflater {
    fn drop(&mut self) {
        // SAFETY: the stream was set up by inflateInit2_.
        unsafe {
            z::inflateEnd(self.strm.as_mut_ptr());
        }
    }
}

/// A zlib stream into `out`, as imagecodecs' `deflate_decode(data, out=n)`
/// (libdeflate's `zlib_decompress`): the header must be valid, the stream
/// must end and its Adler-32 must match; bytes after its end are ignored, and
/// output shorter than `out` is fine. So is (2026-12-22, P6-F6) a stream that
/// holds more than `out.len()` bytes: see `zstd`.
pub fn inflate_zlib_into(data: &[u8], out: &mut [u8]) -> Result<usize, String> {
    inflate_until(data, out, usize::MAX, || false)
}

/// The same, asking `stop` before every `step` bytes of output.
pub(super) fn inflate_until(data: &[u8], out: &mut [u8], step: usize, stop: impl Fn() -> bool) -> Result<usize, String> {
    let mut inf = Inflater::new()?;
    let (mut used, mut made) = (0usize, 0usize);
    let mut spare = [0u8; 1];
    loop {
        if stop() {
            return Err("stopped".into());
        }
        let r = if made < out.len() {
            let before = (used, made);
            let end = made.saturating_add(step).min(out.len());
            let r = inf.step(data, &mut used, &mut out[..end], &mut made);
            inflated(r, (used, made) != before)?;
            r
        } else {
            // `out` is full: the stream ends here, or there are more rows in it.
            let (before, mut one) = (used, 0usize);
            let r = inf.step(data, &mut used, &mut spare, &mut one);
            if one > 0 {
                return Ok(made);
            }
            inflated(r, used != before)?;
            r
        };
        if r == z::Z_STREAM_END {
            return Ok(made);
        }
    }
}

/// What `inflate_until` says when `r` was inflate's answer; `went_on`: some of
/// the data was used, or some output made.
pub(super) fn inflated(r: i32, went_on: bool) -> Result<(), String> {
    match r {
        z::Z_STREAM_END => Ok(()),
        z::Z_OK | z::Z_BUF_ERROR if went_on => Ok(()),
        z::Z_OK | z::Z_BUF_ERROR => Err("the deflate data is cut short".into()),
        r => Err(zlib_words(r)),
    }
}

fn zlib_words(r: i32) -> String {
    match r {
        z::Z_DATA_ERROR => "the deflate data is damaged".into(),
        z::Z_NEED_DICT => "the deflate data asks for a preset dictionary".into(),
        z::Z_MEM_ERROR => "there is not enough memory to inflate the data".into(),
        _ => format!("inflate gave {r}"),
    }
}

/// Undo TIFF's horizontal predictor (2) for 8-bit samples, in place: `rows`
/// rows of `cols` pixels of `spp` samples, packed.
pub fn unpredict8(buf: &mut [u8], rows: usize, cols: usize, spp: usize) {
    let row = cols * spp;
    if row == 0 {
        return;
    }
    for r in buf.chunks_exact_mut(row).take(rows) {
        match spp {
            3 => {
                let (mut a, mut b, mut c) = (r[0], r[1], r[2]);
                for px in r[3..].chunks_exact_mut(3) {
                    a = a.wrapping_add(px[0]);
                    b = b.wrapping_add(px[1]);
                    c = c.wrapping_add(px[2]);
                    px[0] = a;
                    px[1] = b;
                    px[2] = c;
                }
            }
            1 => {
                let mut a = r[0];
                for v in r[1..].iter_mut() {
                    a = a.wrapping_add(*v);
                    *v = a;
                }
            }
            _ => {
                for i in spp..row {
                    r[i] = r[i].wrapping_add(r[i - spp]);
                }
            }
        }
    }
}

/// How decoded 8-bit samples become the picture's RGB (`_tiff_pixels` for
/// uint8, imaging.py:489-517).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pixels {
    /// Samples per pixel in the file.
    pub spp: usize,
    /// Colour samples: 1 (grey, spread over red, green and blue) or 3.
    pub colours: usize,
    /// Index of the alpha sample, laid on the page colour.
    pub alpha: Option<usize>,
    /// The colour is already multiplied by the alpha (ExtraSamples 1).
    pub premultiplied: bool,
}

impl Pixels {
    /// Whether the samples are the picture already (8-bit RGB, nothing more).
    pub fn plain(&self) -> bool {
        self.spp == 3 && self.colours == 3 && self.alpha.is_none()
    }

    /// One row: `src` holds `cols` pixels of `spp` samples, `dst` `cols` RGB pixels.
    pub fn row(&self, src: &[u8], dst: &mut [u8], cols: usize) {
        let spp = self.spp;
        let src = &src[..cols * spp];
        let dst = &mut dst[..cols * 3];
        match (self.colours, self.alpha) {
            (3, None) => {
                for (s, d) in src.chunks_exact(spp).zip(dst.chunks_exact_mut(3)) {
                    d.copy_from_slice(&s[..3]);
                }
            }
            (1, None) => {
                for (s, d) in src.chunks_exact(spp).zip(dst.chunks_exact_mut(3)) {
                    d.fill(s[0]);
                }
            }
            (c, Some(a)) => {
                let page = crate::PAGE;
                for (s, d) in src.chunks_exact(spp).zip(dst.chunks_exact_mut(3)) {
                    let al = s[a] as u32;
                    for k in 0..3 {
                        let ink = s[if c == 1 { 0 } else { k }] as u32;
                        let ink = if self.premultiplied { ink.min(al) * 255 } else { ink * al };
                        d[k] = ((ink + page[k] as u32 * (255 - al) + 127) / 255) as u8;
                    }
                }
            }
            _ => unreachable!("colours are 1 or 3"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A zlib stream of one stored block holding `data`.
    fn stored(data: &[u8]) -> Vec<u8> {
        let (mut a, mut b) = (1u32, 0u32);
        for &x in data {
            a = (a + x as u32) % 65521;
            b = (b + a) % 65521;
        }
        let n = data.len() as u16;
        let mut z = vec![0x78, 0x01, 0x01];
        z.extend_from_slice(&n.to_le_bytes());
        z.extend_from_slice(&(!n).to_le_bytes());
        z.extend_from_slice(data);
        z.extend_from_slice(&(b << 16 | a).to_be_bytes());
        z
    }

    #[test]
    fn inflate_as_libtiff() {
        let data: Vec<u8> = (0..40u8).collect();
        let z = stored(&data);
        let mut out = [0u8; 40];
        assert_eq!(libtiff_inflate(&z, &mut out), Ok(40));
        assert_eq!(&out[..], &data[..]);
        // The strip full: the checksum, cut or longer data are not looked at.
        assert_eq!(libtiff_inflate(&z[..z.len() - 2], &mut out), Ok(40));
        assert_eq!(libtiff_inflate(&z, &mut [0u8; 30]), Ok(30));
        // A wrong checksum is seen when the stream ends with the strip.
        let mut bad = z.clone();
        *bad.last_mut().unwrap() ^= 1;
        assert_eq!(libtiff_inflate(&bad, &mut out), Err("incorrect data check".into()));
        // The stream ends early: short, no error (the caller's "Not enough data").
        assert_eq!(libtiff_inflate(&z, &mut [0u8; 50]), Ok(40));
        // The data ends inside the stream, or asks for a dictionary.
        assert_eq!(libtiff_inflate(&z[..20], &mut out), Err("ZLib error:".into()));
        assert_eq!(libtiff_inflate(&[0x78, 0xBB, 0, 0, 0, 1], &mut out), Err("ZLib error:".into()));
        assert_eq!(libtiff_inflate(&[0xFF; 8], &mut out), Err("incorrect header check".into()));
    }

    #[test]
    fn packbits_as_libtiff() {
        let mut warn = None;
        let mut out = [0u8; 6];
        // Bytes after the full strip are not looked at.
        assert_eq!(libtiff_packbits(&[2, 1, 2, 3, 0xFE, 9, 0x7F, 0x7F], &mut out, &mut warn), 6);
        assert_eq!((out, warn.take()), ([1, 2, 3, 9, 9, 9], None));
        // A run longer than the room left is cut, with the warning.
        assert_eq!(libtiff_packbits(&[3, 1, 2, 3, 4, 0xFB, 7], &mut out, &mut warn), 6);
        assert_eq!((out, warn.take()), ([1, 2, 3, 4, 7, 7], Some("Discarding 4 bytes to avoid buffer overrun".into())));
        assert_eq!(libtiff_packbits(&[3, 1, 2, 3, 4, 3, 5, 6, 7, 8], &mut out, &mut warn), 6);
        assert_eq!(warn.take(), Some("Discarding 2 bytes to avoid buffer overrun".into()));
        // A run the data ends inside ends the decode; 0x80 is no run.
        assert_eq!(libtiff_packbits(&[0x80, 1, 5, 6, 2, 1, 2], &mut out, &mut warn), 2);
        assert_eq!(libtiff_packbits(&[1, 5, 6, 0xFE], &mut out, &mut warn), 2);
        assert_eq!(warn, None);
    }

    #[test]
    fn packbits_like_imagecodecs() {
        let mut out = [0u8; 8];
        assert_eq!(packbits(b"\x02abc\xfdz\x80", &mut out), Ok(7));
        assert_eq!(&out[..7], b"abczzzz");
        assert_eq!(packbits(b"", &mut out), Ok(0));
        assert!(packbits(b"\x05ab", &mut out).is_err()); // literal cut short
        assert!(packbits(b"\xfe", &mut out).is_err()); // repeat with no byte
        assert_eq!(packbits(b"\x00a\x00", &mut out), Ok(1)); // a last 0 is ignored ...
        assert!(packbits(b"\x00a\x01", &mut out).is_err()); // ... any other last header is not
        assert!(packbits(b"\x05", &mut out).is_err());
        let mut two = [0u8; 2];
        assert_eq!(packbits(b"\x01ab\x80", &mut two), Ok(2)); // a no-op after the end is fine
        assert!(packbits(b"\x01ab\x00c", &mut two).is_err()); // more than the piece
        assert!(packbits(b"\xfda", &mut two).is_err());
        // A TIFF's piece: what is past it is not looked at.
        for more in [&b"\x01ab\x00c"[..], b"\x01ab\0\0\0", b"\x01ab\x05", b"\x02abc", b"\x00a\xfdb"] {
            assert_eq!(decode(Codec::PackBits, more, &mut two), Ok(2), "{more:x?}");
            assert_eq!(two, *b"ab");
        }
        assert!(decode(Codec::PackBits, b"\x01a", &mut two).is_err());
    }

    #[test]
    fn lzma_like_imagecodecs() {
        // 32 x 20 x 3 bytes (tests/clib/make.py).
        let xz: &[u8] = include_bytes!("../../tests/clib/small.xz");
        let mut out = vec![0u8; 5000];
        assert_eq!(lzma(xz, &mut out, Dictionaries::ANY), Ok(1920));
        let whole = out[..1920].to_vec();
        // Room for less, or data after the stream: fine.
        let mut less = vec![0u8; 1000];
        assert_eq!(lzma(xz, &mut less, Dictionaries::ANY), Ok(1000));
        assert_eq!(less, whole[..1000]);
        assert_eq!(lzma(&[xz, b"junk"].concat(), &mut out, Dictionaries::ANY), Ok(1920));
        // Two streams, in parts of any size: also when one ends with a part.
        let two = [xz, &[0; 4], xz].concat();
        for step in [1920, 960, 1000, 1, 5000] {
            let mut both = vec![0u8; 3840];
            assert_eq!(lzma_until(&two, &mut both, Dictionaries::ANY, step, || false), Ok(3840), "{step}");
            assert_eq!(both, [&whole[..], &whole].concat(), "{step}");
        }
        // Cut, changed, or not an .xz stream: not.
        for bad in [&xz[..xz.len() / 2], &xz[1..], b""] {
            assert!(lzma(bad, &mut out, Dictionaries::ANY).is_err());
        }
        let mut flipped = xz.to_vec();
        flipped[xz.len() / 2] ^= 1;
        assert!(lzma(&flipped, &mut out, Dictionaries::ANY).is_err());
        assert!((1 << 20..LZMA_USUAL).contains(&lzma_memory(xz)), "{}", lzma_memory(xz));
        assert_eq!(lzma_memory(b"junk"), 0);
        // A dictionary of 4 GB: its size is the byte after the filter's number and length.
        let mut huge = xz.to_vec();
        let at = xz.windows(2).position(|w| w == [0x21, 1]).unwrap() + 2;
        let end = 12 + (xz[12] as usize + 1) * 4 - 4;
        huge[at] = 40;
        let sum = crc32(&huge[12..end]);
        huge[end..end + 4].copy_from_slice(&sum.to_le_bytes());
        assert!(lzma_memory(&huge) >= 4 << 30, "{}", lzma_memory(&huge));
        // (Taken, but not written to: this much is there or not.)
        out.fill(0);
        match lzma(&huge, &mut out, Dictionaries::ANY) {
            Ok(n) => assert_eq!(out[..n], whole),
            Err(e) => assert_eq!(e, super::super::jpeg::NO_ROOM),
        }
        let told = Dictionaries { each: 0, most: lzma_memory(xz) };
        assert_eq!(lzma(xz, &mut out, told), Ok(1920));
        assert_eq!(lzma(&huge, &mut out, told), Err(super::super::jpeg::NO_ROOM.into()));
    }

    fn crc32(data: &[u8]) -> u32 {
        !data.iter().fold(!0u32, |c, &b| {
            (0..8).fold(c ^ b as u32, |c, _| if c & 1 != 0 { c >> 1 ^ 0xEDB8_8320 } else { c >> 1 })
        })
    }

    #[test]
    fn predictor_rgb_grey_and_four() {
        let mut rgb = vec![10, 20, 30, 1, 2, 3, 255, 255, 255];
        unpredict8(&mut rgb, 1, 3, 3);
        assert_eq!(rgb, vec![10, 20, 30, 11, 22, 33, 10, 21, 32]);
        let mut grey = vec![5, 1, 1, 254, 9, 9];
        unpredict8(&mut grey, 2, 3, 1);
        assert_eq!(grey, vec![5, 6, 7, 254, 7, 16]);
        let mut four = vec![1, 2, 3, 4, 1, 1, 1, 1];
        unpredict8(&mut four, 1, 2, 4);
        assert_eq!(four, vec![1, 2, 3, 4, 2, 3, 4, 5]);
    }

    #[test]
    fn pixels_alpha_on_the_page() {
        // to_rgb8: (ink*a + 255*(255-a) + 127) // 255; premultiplied: min(ink, a)*255.
        let p = Pixels { spp: 4, colours: 3, alpha: Some(3), premultiplied: false };
        let mut d = [0u8; 3];
        p.row(&[100, 0, 255, 128], &mut d, 1);
        let f = |ink: u32, a: u32| ((ink * a + 255 * (255 - a) + 127) / 255) as u8;
        assert_eq!(d, [f(100, 128), f(0, 128), f(255, 128)]);
        let p = Pixels { premultiplied: true, ..p };
        p.row(&[200, 0, 50, 100], &mut d, 1);
        let g = |ink: u32, a: u32| ((ink.min(a) * 255 + 255 * (255 - a) + 127) / 255) as u8;
        assert_eq!(d, [g(200, 100), g(0, 100), g(50, 100)]);
        let grey_alpha = Pixels { spp: 2, colours: 1, alpha: Some(1), premultiplied: false };
        grey_alpha.row(&[40, 0], &mut d, 1);
        assert_eq!(d, [255, 255, 255]);
        let extra = Pixels { spp: 4, colours: 3, alpha: None, premultiplied: false };
        extra.row(&[1, 2, 3, 99], &mut d, 1);
        assert_eq!(d, [1, 2, 3]);
        let grey = Pixels { spp: 1, colours: 1, alpha: None, premultiplied: false };
        grey.row(&[77], &mut d, 1);
        assert_eq!(d, [77, 77, 77]);
    }

    #[test]
    fn zlib_like_libdeflate() {
        // A stored block: "hello", with its Adler-32.
        let data = b"hello";
        let mut stream = vec![0x78, 0x01, 0x01, 0x05, 0x00, 0xfa, 0xff];
        stream.extend_from_slice(data);
        let adler = {
            let (mut a, mut b) = (1u32, 0u32);
            for &c in data {
                a = (a + c as u32) % 65521;
                b = (b + a) % 65521;
            }
            (b << 16) | a
        };
        stream.extend_from_slice(&adler.to_be_bytes());
        let mut out = [0u8; 8];
        assert_eq!(inflate_zlib_into(&stream, &mut out), Ok(5));
        let mut exact = [0u8; 5];
        assert_eq!(inflate_zlib_into(&stream, &mut exact), Ok(5));
        let mut small = [0u8; 4];
        assert_eq!(inflate_zlib_into(&stream, &mut small), Ok(small.len())); // more than the piece
        let mut junk = stream.clone();
        junk.extend_from_slice(b"junk");
        assert_eq!(inflate_zlib_into(&junk, &mut out), Ok(5));
        assert!(inflate_zlib_into(&stream[..stream.len() - 4], &mut out).is_err()); // no Adler-32
        let mut bad = stream.clone();
        let n = bad.len();
        bad[n - 1] ^= 1;
        assert!(inflate_zlib_into(&bad, &mut out).is_err());
        assert!(inflate_zlib_into(&stream[..6], &mut out).is_err()); // cut
        assert!(inflate_zlib_into(b"", &mut out).is_err());
        assert!(inflate_zlib_into(&stream[2..], &mut out).is_err()); // no header
    }
}
