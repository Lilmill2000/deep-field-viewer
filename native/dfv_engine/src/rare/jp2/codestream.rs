//! A JPEG 2000 codestream as OpenJPEG reads it: the main header, then tile
//! after tile its packets, as lists of code blocks that nothing has decoded
//! yet (`third_party/shim/opj_shim.c`). The codestream is in memory.

use std::ffi::{c_char, c_int, c_void, CStr};
use std::marker::PhantomData;
use std::ops::Range;
use std::ptr::{null_mut, NonNull};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Mutex};

use super::needs::{Asked, HEAVY, SEGMENT};
use crate::clib::openjpeg::*;
use crate::mapped::Mapped;
use crate::work::spread;

/// Why OpenJPEG stopped.
#[derive(Clone, Debug, PartialEq)]
pub enum Trouble {
    Memory,
    /// It asks for more than the file can have use for.
    TooMuch,
    /// In OpenJPEG's words.
    Damaged(String),
}

/// Bytes a thread copies at once.
const PART: usize = 1 << 20;
/// Bytes OpenJPEG reads ahead for the headers (a tile's data it reads at once).
const AHEAD: usize = 1 << 10;
/// Bytes of lists that take OpenJPEG long, both to make and to free: a
/// `cancel` doesn't wait for that.
const LONG: u128 = 32 << 20;
/// One such work at a time: when loads are cancelled one after the other,
/// what they leave behind doesn't add up.
static ONE: Mutex<()> = Mutex::new(());

/// Where OpenJPEG reads.
struct Source {
    data: *const u8,
    len: usize,
    at: usize,
    workers: usize,
    cancel: *const AtomicI32,
    codec: *mut c_void,
    comps: usize,
    /// Work that markers may still ask for, in components (`HEAVY`).
    heavy: usize,
}

impl Source {
    /// Of `bytes` that headers may be in: whether what they ask for is still
    /// little enough. `COD`, `QCD` and `MCO` are a few bytes each and speak of
    /// every component; `TLM` has OpenJPEG copy a list, and there can be 256.
    fn bears(&mut self, bytes: &[u8]) -> bool {
        let asked = bytes.windows(2).filter(|b| b[0] == 0xFF).map(|b| match b[1] {
            0x52 | 0x5C | 0x77 => self.comps,
            0x55 => HEAVY / 256,
            _ => 0,
        });
        let asked = asked.sum::<usize>();
        // (Bytes that only look like it are few for the bytes there are.)
        self.heavy = (self.heavy + 2 * bytes.len()).saturating_sub(asked);
        self.heavy > 0
    }
}

unsafe extern "C" fn read(buffer: *mut c_void, len: usize, user: *mut c_void) -> usize {
    // SAFETY: `user` is the reader's `Source`, whose bytes outlive the stream;
    // OpenJPEG gives room for `len` bytes.
    unsafe {
        let source = &mut *(user as *mut Source);
        let n = len.min(source.len - source.at);
        if n == 0 || (*source.cancel).load(Ordering::Relaxed) != 0 {
            return usize::MAX;
        }
        if len <= AHEAD {
            dfv_opj_forget_markers(source.codec);
            if !source.bears(std::slice::from_raw_parts(source.data.add(source.at), n)) {
                return usize::MAX;
            }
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
struct Said {
    codec: *mut c_void,
    stream: *mut c_void,
    first: Option<String>,
    memory: bool,
    short: bool,
}

unsafe extern "C" fn error(text: *const c_char, user: *mut c_void) {
    // SAFETY: `user` is the reader's `Said`; the text ends with a null.
    let (said, text) = unsafe { (&mut *(user as *mut Said), CStr::from_ptr(text)) };
    // (Where there is no memory it says so, and none is asked for here to hear it.)
    let has = |word: &[u8]| text.to_bytes().windows(word.len()).any(|w| w.eq_ignore_ascii_case(word));
    said.memory |= has(b"memory") || has(b"allocat");
    if said.first.is_none() && !said.memory {
        said.first = Some(text.to_string_lossy().trim().to_string());
    }
}

unsafe extern "C" fn warning(text: *const c_char, user: *mut c_void) {
    // SAFETY: as `error`.
    let (said, text) = unsafe { (&mut *(user as *mut Said), CStr::from_ptr(text).to_string_lossy()) };
    // (It warns of much that is no harm to the picture as well.)
    said.short |= text.contains("segment too long");
    if text.contains("inconsistent with stream length") {
        said.short = true;
        // SAFETY: OpenJPEG says so while it reads that part with these two.
        unsafe { dfv_opj_cut_part(said.codec, said.stream) };
    }
}

unsafe extern "C" fn info(text: *const c_char, user: *mut c_void) {
    // SAFETY: as `error`; the main header has been read and is not in use.
    unsafe {
        if CStr::from_ptr(text).to_bytes().starts_with(b"Main header has been correctly decoded") {
            dfv_opj_drop_transforms((*(user as *mut Said)).codec);
        }
    }
}

/// OpenJPEG's handle, with what it speaks to.
struct Codec {
    raw: *mut c_void,
    said: NonNull<Said>,
}

// SAFETY: they belong to no thread, and whoever has the `Codec` is alone with them.
unsafe impl Send for Codec {}

impl Drop for Codec {
    fn drop(&mut self) {
        // SAFETY: made by `Reader::open`, used by nothing any more.
        unsafe {
            if !self.raw.is_null() {
                opj_destroy_codec(self.raw);
            }
            drop(Box::from_raw(self.said.as_ptr()));
        }
    }
}

/// A codestream whose header has been read.
pub struct Reader<'a> {
    /// (None after a `cancel`: another thread still makes its lists.)
    codec: Option<Codec>,
    stream: *mut c_void,
    image: *mut Image,
    source: NonNull<Source>,
    cancel: &'a AtomicI32,
    asked: Asked,
    limits: Limits,
    data: PhantomData<&'a [u8]>,
}

// SAFETY: OpenJPEG's handles belong to no thread, and only `&mut self` uses them.
unsafe impl Send for Reader<'_> {}

impl Drop for Reader<'_> {
    fn drop(&mut self) {
        let codec = self.codec.take();
        if self.asked.held() > LONG {
            // (Freed here when there can be no thread.)
            let _ = thread(move || {
                let _one = ONE.lock();
                drop(codec);
            });
        }
        // SAFETY: made by `open`, used by nothing any more; OpenJPEG takes null.
        unsafe {
            opj_image_destroy(self.image);
            if !self.stream.is_null() {
                opj_stream_destroy(self.stream);
            }
            drop(Box::from_raw(self.source.as_ptr()));
        }
    }
}

fn thread(f: impl FnOnce() + Send + 'static) -> std::io::Result<std::thread::JoinHandle<()>> {
    dfv_core::api::room_for_a_thread()?;
    std::thread::Builder::new().name("dfv jp2 lists".into()).spawn(f)
}

impl<'a> Reader<'a> {
    /// `workers`: threads that may copy; `comps`: the picture's components;
    /// `share`: bytes that OpenJPEG's lists may take. After a `cancel` the
    /// next tile is an error, or not whole.
    pub fn open(data: &'a [u8], comps: usize, share: u128, workers: usize, cancel: &'a AtomicI32) -> Result<Reader<'a>, Trouble> {
        let (at, codec, stream) = (data.as_ptr(), null_mut(), null_mut());
        let source = Box::new(Source { data: at, len: data.len(), at: 0, workers, cancel, codec, comps, heavy: HEAVY });
        let mut said = NonNull::from(Box::leak(Box::new(Said { codec, stream, first: None, memory: false, short: false })));
        let asked = Asked::new(data.len(), share);
        let limits = Limits { stop: cancel.as_ptr(), blocks: asked.blocks(), segments: (share / SEGMENT) as u64 };
        // SAFETY: the calls in the order openjpeg.h gives, their nulls
        // checked; what they are given lives in the reader.
        unsafe {
            let mut reader = Reader {
                codec: None,
                stream,
                image: null_mut(),
                source: NonNull::from(Box::leak(source)),
                cancel,
                asked,
                limits,
                data: PhantomData,
            };
            reader.stream = opj_stream_create(AHEAD, 1);
            let codec = opj_create_decompress(CODEC_J2K);
            reader.codec = Some(Codec { raw: codec, said });
            if reader.stream.is_null() || codec.is_null() {
                return Err(Trouble::Memory);
            }
            reader.source.as_mut().codec = codec;
            (said.as_mut().codec, said.as_mut().stream) = (codec, reader.stream);
            let user = reader.source.as_ptr() as *mut c_void;
            opj_stream_set_user_data(reader.stream, user, None);
            opj_stream_set_user_data_length(reader.stream, data.len() as u64);
            opj_stream_set_read_function(reader.stream, Some(read));
            opj_stream_set_skip_function(reader.stream, Some(skip));
            opj_stream_set_seek_function(reader.stream, Some(seek));
            let said = said.as_ptr() as *mut c_void;
            opj_set_error_handler(codec, Some(error), said);
            opj_set_warning_handler(codec, Some(warning), said);
            opj_set_info_handler(codec, Some(info), said);
            let mut parameters: Box<DecoderParameters> = Box::new(std::mem::zeroed());
            opj_set_default_decoder_parameters(&mut *parameters);
            if opj_setup_decoder(codec, &mut *parameters) == 0
                || opj_decoder_set_strict_mode(codec, 0) == 0
                || opj_read_header(reader.stream, codec, &mut reader.image) == 0
                || reader.image.is_null()
                || opj_set_decode_area(codec, reader.image, 0, 0, 0, 0) == 0
            {
                return Err(reader.trouble());
            }
            Ok(reader)
        }
    }

    fn said(&self) -> Option<&Said> {
        // SAFETY: only OpenJPEG's calls write there, and none is running.
        self.codec.as_ref().map(|c| unsafe { c.said.as_ref() })
    }

    fn trouble(&self) -> Trouble {
        if self.said().is_some_and(|s| s.memory) {
            return Trouble::Memory;
        }
        Trouble::Damaged(self.said().and_then(|s| s.first.clone()).unwrap_or_else(|| "OpenJPEG gave no reason".into()))
    }

    /// Whether something was missing so far (or more was asked of the walk
    /// over the packets than is sound): the file is cut short.
    pub fn short(&self) -> bool {
        self.limits.blocks == 0 || self.said().is_some_and(|s| s.short)
    }

    fn needs(&self, codec: *mut c_void, index: u32) -> Needs {
        let mut needs = Needs::default();
        // SAFETY: the header has been read, and has such a tile.
        unsafe { dfv_opj_count(codec, index, self.asked.len().min(u32::MAX as usize) as u32, &mut needs) };
        needs
    }

    /// Makes the lists of the next tile; false after a `cancel`, which finds
    /// no way into OpenJPEG: another thread ends that work, and frees it all.
    fn make_lists(&mut self, index: u32) -> Result<bool, Trouble> {
        let Some(codec) = &self.codec else { return Ok(false) };
        let (bytes, anew) = self.asked.take(&self.needs(codec.raw, index))?;
        // SAFETY: that tile's headers have been read, and between two tiles
        // nothing holds the old lists.
        let make = move |codec: &Codec| unsafe { dfv_opj_make_lists(codec.raw, index, anew as i32) } != 0;
        let made = if bytes > LONG || anew {
            let Some(codec) = self.codec.take() else { return Ok(false) };
            let (done, made) = std::sync::mpsc::channel();
            let wanted = Arc::new(());
            let still = wanted.clone();
            thread(move || {
                let _one = ONE.lock();
                if Arc::strong_count(&still) == 1 {
                    return drop(codec);
                }
                let made = make(&codec);
                let _ = done.send((codec, made));
            })
            .map_err(|_| Trouble::Memory)?;
            loop {
                match made.recv_timeout(std::time::Duration::from_millis(5)) {
                    Ok((codec, made)) => {
                        self.codec = Some(codec);
                        break made;
                    }
                    Err(RecvTimeoutError::Timeout) if self.cancel.load(Ordering::Relaxed) == 0 => {}
                    Err(_) => return Ok(false),
                }
            }
        } else {
            self.codec.as_ref().is_some_and(make)
        };
        if made { Ok(true) } else { Err(self.trouble()) }
    }

    /// Bytes of the lists of the largest tile, as the main header has the
    /// tiles, of which there are `across` by `down`: the first of a row or
    /// column may begin before the picture, the second one doesn't. An error
    /// when it asks for too much.
    pub fn largest(&self, (across, down): (u64, u64)) -> Result<u128, Trouble> {
        let mut most = 0;
        let Some(codec) = self.codec.as_ref().map(|c| c.raw) else { return Ok(0) };
        for (x, y) in [(0, 0), (1, 0), (0, 1), (1, 1)].into_iter().filter(|&(x, y)| x < across && y < down) {
            let mut asked = self.asked;
            most = most.max(asked.take(&self.needs(codec, (y * across + x) as u32))?.0);
        }
        Ok(most)
    }

    /// The next tile with its packets read; None after the last, or a
    /// `cancel`. After an error there is none.
    pub fn next_tile(&mut self) -> Result<Option<Tile>, Trouble> {
        let mut counts = TileCounts::default();
        let Some(codec) = self.codec.as_ref().map(|c| c.raw) else { return Ok(None) };
        // SAFETY: the header has been read; `counts` is the shim's to write.
        match unsafe { dfv_opj_next_tile(codec, self.stream, &mut counts) } {
            1 => {}
            0 => return Ok(None),
            _ => return Err(self.trouble()),
        }
        if counts.comps > 0 {
            if !self.make_lists(counts.index)? {
                return Ok(None);
            }
            // SAFETY: that tile's lists are there; `limits` points to the
            // `cancel` of `open`, an i32 that the shim reads as an atomic.
            if unsafe { dfv_opj_read_tile(codec, &mut self.limits, &mut counts) } == 0 {
                return Err(self.trouble());
            }
        }
        let mut tile = Tile {
            counts,
            comps: list(counts.comps)?,
            bands: list(counts.bands)?,
            blocks: list(counts.blocks)?,
            segments: list(counts.segments)?,
            chunks: list(counts.chunks)?,
            data: Data { at: null_mut(), len: 0 },
            lies: None,
            last: false,
        };
        // SAFETY: each list has the room the counts ask for, and the shim
        // writes just so many of them; then all of it is filled in. The data
        // becomes ours.
        unsafe {
            let on = dfv_opj_take_tile(
                codec,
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
    /// Where its bytes lie in the file, when it doesn't have them itself.
    pub lies: Option<Lies>,
    /// The codestream ends here, though more tiles were promised.
    pub last: bool,
}

/// A file, and of the runs of a tile's bytes in it where each begins among those
/// bytes and in the file.
pub struct Lies {
    pub file: Arc<Mapped>,
    pub runs: Vec<Range<usize>>,
}

impl Tile {
    fn data(&self) -> &[u8] {
        if self.data.at.is_null() {
            return &[];
        }
        // SAFETY: the shim gave the pointer with its length.
        unsafe { std::slice::from_raw_parts(self.data.at, self.data.len) }
    }

    /// The bytes of a chunk; None: they aren't there.
    pub fn bytes(&self, c: &Chunk) -> Option<&[u8]> {
        let (mut at, len) = (c.at as usize, c.len as usize);
        let Some(lies) = &self.lies else { return self.data().get(at..at + len) };
        for run in &lies.runs {
            if at < run.len() {
                // (No packet lies in two of them.)
                return lies.file.get(run.clone())?.get(at..at + len);
            }
            at -= run.len();
        }
        None
    }

    /// Have its bytes read from the file, if these `runs` of it are they.
    pub fn leave(&mut self, file: &Arc<Mapped>, runs: Vec<Range<usize>>) {
        let mut data = self.data();
        for run in &runs {
            let Some((own, rest)) = data.split_at_checked(run.len()) else { return };
            // (Their ends, and one in 64 KB.)
            let there = file.get(run.clone()).unwrap_or_default();
            let same = |i: usize| there.get(i) == own.get(i);
            if there.len() != own.len() || !(0..own.len()).step_by(1 << 16).chain(own.len().saturating_sub(32)..own.len()).all(same) {
                return;
            }
            data = rest;
        }
        if data.is_empty() {
            self.lies = Some(Lies { file: file.clone(), runs });
            self.data = Data { at: null_mut(), len: 0 };
        }
    }
}
