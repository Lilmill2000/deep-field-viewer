//! A JPEG 2000 codestream as OpenJPEG reads it: the main header, then tile
//! after tile its packets, as lists of code blocks that nothing has decoded
//! yet (`third_party/shim/opj_shim.c`). The codestream is in memory.

use std::ffi::{c_char, c_int, c_void, CStr};
use std::marker::PhantomData;
use std::ptr::{null_mut, NonNull};
use std::sync::atomic::AtomicI32;

use crate::clib::openjpeg::*;
use crate::work::spread;

/// Why OpenJPEG stopped.
#[derive(Clone, Debug, PartialEq)]
pub enum Trouble {
    Memory,
    /// In OpenJPEG's words.
    Damaged(String),
}

/// Bytes a thread copies at once.
const PART: usize = 1 << 20;

/// Where OpenJPEG reads.
struct Source {
    data: *const u8,
    len: usize,
    at: usize,
    workers: usize,
}

unsafe extern "C" fn read(buffer: *mut c_void, len: usize, user: *mut c_void) -> usize {
    // SAFETY: `user` is the reader's `Source`, whose bytes outlive the stream;
    // OpenJPEG gives room for `len` bytes.
    unsafe {
        let source = &mut *(user as *mut Source);
        let n = len.min(source.len - source.at);
        if n == 0 {
            return usize::MAX;
        }
        // (A tile's bytes, all of them at once: a big one's come from the disk
        // and go into memory the system has yet to provide, a page at a time.)
        let (from, to) = (source.data.add(source.at) as usize, buffer as usize);
        let part = |i: usize| {
            let at = i * PART;
            std::ptr::copy_nonoverlapping((from + at) as *const u8, (to + at) as *mut u8, PART.min(n - at));
        };
        spread(n.div_ceil(PART), source.workers, part);
        source.at += n;
        n
    }
}

unsafe extern "C" fn skip(len: i64, user: *mut c_void) -> i64 {
    // SAFETY: as `read`.
    let source = unsafe { &mut *(user as *mut Source) };
    let n = (len.max(0) as u64).min((source.len - source.at) as u64);
    if n == 0 {
        return -1;
    }
    source.at += n as usize;
    n as i64
}

unsafe extern "C" fn seek(to: i64, user: *mut c_void) -> c_int {
    // SAFETY: as `read`.
    let source = unsafe { &mut *(user as *mut Source) };
    if to < 0 || to as u64 > source.len as u64 {
        return 0;
    }
    source.at = to as usize;
    1
}

/// Keeps the first error, whether one spoke of memory, and whether there was
/// less of the picture than was promised.
#[derive(Default)]
struct Said {
    first: Option<String>,
    memory: bool,
    short: bool,
}

unsafe extern "C" fn error(text: *const c_char, user: *mut c_void) {
    // SAFETY: `user` is the reader's `Said`; the text ends with a null.
    let (said, text) = unsafe { (&mut *(user as *mut Said), CStr::from_ptr(text).to_string_lossy()) };
    let lower = text.to_ascii_lowercase();
    said.memory |= lower.contains("memory") || lower.contains("allocat");
    if said.first.is_none() {
        said.first = Some(text.trim().to_string());
    }
}

unsafe extern "C" fn warning(text: *const c_char, user: *mut c_void) {
    // SAFETY: as `error`.
    let (said, text) = unsafe { (&mut *(user as *mut Said), CStr::from_ptr(text).to_string_lossy()) };
    // (It warns of much that is no harm to the picture as well.)
    said.short |= text.contains("inconsistent with stream length") || text.contains("segment too long");
}

unsafe extern "C" fn info(_: *const c_char, _: *mut c_void) {}

/// A codestream whose header has been read.
pub struct Reader<'a> {
    codec: *mut c_void,
    stream: *mut c_void,
    image: *mut Image,
    source: NonNull<Source>,
    said: NonNull<Said>,
    data: PhantomData<&'a [u8]>,
}

// SAFETY: OpenJPEG's handles belong to no thread, and only `&mut self` uses them.
unsafe impl Send for Reader<'_> {}

impl Drop for Reader<'_> {
    fn drop(&mut self) {
        // SAFETY: made by `open`, used by nothing any more; OpenJPEG takes null.
        unsafe {
            opj_image_destroy(self.image);
            if !self.codec.is_null() {
                opj_destroy_codec(self.codec);
            }
            if !self.stream.is_null() {
                opj_stream_destroy(self.stream);
            }
            drop(Box::from_raw(self.source.as_ptr()));
            drop(Box::from_raw(self.said.as_ptr()));
        }
    }
}

impl<'a> Reader<'a> {
    /// `workers`: threads that may copy.
    pub fn open(data: &'a [u8], workers: usize) -> Result<Reader<'a>, Trouble> {
        let source = Box::new(Source { data: data.as_ptr(), len: data.len(), at: 0, workers });
        // SAFETY: the calls in the order openjpeg.h gives, their nulls
        // checked; what they are given lives in the reader.
        unsafe {
            let mut reader = Reader {
                codec: null_mut(),
                stream: null_mut(),
                image: null_mut(),
                source: NonNull::from(Box::leak(source)),
                said: NonNull::from(Box::leak(Box::<Said>::default())),
                data: PhantomData,
            };
            reader.stream = opj_stream_create(64 << 10, 1);
            reader.codec = opj_create_decompress(CODEC_J2K);
            if reader.stream.is_null() || reader.codec.is_null() {
                return Err(Trouble::Memory);
            }
            let user = reader.source.as_ptr() as *mut c_void;
            opj_stream_set_user_data(reader.stream, user, None);
            opj_stream_set_user_data_length(reader.stream, data.len() as u64);
            opj_stream_set_read_function(reader.stream, Some(read));
            opj_stream_set_skip_function(reader.stream, Some(skip));
            opj_stream_set_seek_function(reader.stream, Some(seek));
            let said = reader.said.as_ptr() as *mut c_void;
            opj_set_error_handler(reader.codec, Some(error), said);
            opj_set_warning_handler(reader.codec, Some(warning), said);
            opj_set_info_handler(reader.codec, Some(info), said);
            let mut parameters: Box<DecoderParameters> = Box::new(std::mem::zeroed());
            opj_set_default_decoder_parameters(&mut *parameters);
            if opj_setup_decoder(reader.codec, &mut *parameters) == 0
                || opj_decoder_set_strict_mode(reader.codec, 0) == 0
                || opj_read_header(reader.stream, reader.codec, &mut reader.image) == 0
                || reader.image.is_null()
                || opj_set_decode_area(reader.codec, reader.image, 0, 0, 0, 0) == 0
            {
                return Err(reader.trouble());
            }
            Ok(reader)
        }
    }

    fn trouble(&self) -> Trouble {
        // SAFETY: only OpenJPEG's calls write there, and none is running.
        let said = unsafe { self.said.as_ref() };
        if said.memory {
            Trouble::Memory
        } else {
            Trouble::Damaged(said.first.clone().unwrap_or_else(|| "OpenJPEG gave no reason".into()))
        }
    }

    /// Whether something was missing so far: the file is cut short.
    pub fn short(&self) -> bool {
        // SAFETY: as `trouble`.
        unsafe { self.said.as_ref().short }
    }

    /// The next tile with its packets read; None after the last. After an
    /// error there is none. After a `cancel` the tile isn't whole.
    pub fn next_tile(&mut self, cancel: &AtomicI32) -> Result<Option<Tile>, Trouble> {
        let mut counts = TileCounts::default();
        // SAFETY: the header has been read; `counts` is the shim's to write,
        // and `cancel` an i32 that it reads as an atomic.
        match unsafe { dfv_opj_next_tile(self.codec, self.stream, cancel.as_ptr(), &mut counts) } {
            1 => {}
            0 => return Ok(None),
            _ => return Err(self.trouble()),
        }
        let mut tile = Tile {
            counts,
            comps: list(counts.comps)?,
            bands: list(counts.bands)?,
            blocks: list(counts.blocks)?,
            segments: list(counts.segments)?,
            chunks: list(counts.chunks)?,
            data: Data { at: null_mut(), len: 0 },
            last: false,
        };
        // SAFETY: each list has the room the counts ask for, and the shim
        // writes just so many of them; then all of it is filled in. The data
        // becomes ours.
        unsafe {
            let on = dfv_opj_take_tile(
                self.codec,
                self.stream,
                &counts,
                tile.comps.as_mut_ptr(),
                tile.bands.as_mut_ptr(),
                tile.blocks.as_mut_ptr(),
                tile.segments.as_mut_ptr(),
                tile.chunks.as_mut_ptr(),
                &mut tile.data.at,
                &mut tile.data.len,
            );
            tile.last = on == 0;
        }
        Ok(Some(tile))
    }
}

fn list<T: Default + Clone>(count: u32) -> Result<Vec<T>, Trouble> {
    let mut v = Vec::new();
    v.try_reserve_exact(count as usize).map_err(|_| Trouble::Memory)?;
    v.resize(count as usize, T::default());
    Ok(v)
}

/// Bytes OpenJPEG has allocated.
struct Data {
    at: *mut u8,
    len: usize,
}

// SAFETY: they are ours alone, and only read.
unsafe impl Send for Data {}
unsafe impl Sync for Data {}

impl Drop for Data {
    fn drop(&mut self) {
        // SAFETY: OpenJPEG's own allocation, or null.
        unsafe { dfv_opj_free(self.at.cast()) }
    }
}

/// A tile, its code blocks not decoded yet: the blocks lie band after band,
/// the bands resolution after resolution, component after component.
pub struct Tile {
    pub counts: TileCounts,
    pub comps: Vec<TileComponent>,
    pub bands: Vec<Band>,
    pub blocks: Vec<CodeBlock>,
    pub segments: Vec<Segment>,
    pub chunks: Vec<Chunk>,
    data: Data,
    /// The codestream ends here, though more tiles were promised.
    pub last: bool,
}

impl Tile {
    pub fn data(&self) -> &[u8] {
        if self.data.at.is_null() {
            return &[];
        }
        // SAFETY: the shim gave the pointer with its length.
        unsafe { std::slice::from_raw_parts(self.data.at, self.data.len) }
    }
}
