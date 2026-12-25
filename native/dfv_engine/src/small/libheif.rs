//! HEVC by the system's own libheif, loaded at run time where it is there
//! (PHASE6_DESIGN 5.1, rule 7): Linux' road to HEIC while no decoder comes with the
//! program, and the second one where ours does. Nothing of it is needed to start or
//! to build.
//!
//! It is asked for coded pictures only, as every decoder is: tiles, turns, colours
//! and transparency are ours (`heic.rs`, `heic_any.rs`), the same on every system.
//! Its functions take files, so a coded picture gets one around it ([`wrapped`]), 400
//! bytes that name its size and its parameter sets.

use std::ffi::{c_char, c_int, c_void, CStr};
use std::ptr::{null, null_mut};
use std::sync::atomic::AtomicI32;
use std::sync::OnceLock;

use super::heif::{paired, Coded, Failed, HeicFacts, Plane, Samples, Take};
use super::hevc::parameter_sets;
use super::hevc_decoder::Format;
use super::Decoded;
use crate::budget::Budget;
use crate::error::Error;
use crate::messages;
use crate::store::{Header, RowsDone};
use crate::sys::spare;

/// What `how` calls the reader of whole pictures: there is none.
pub(super) const NAME: &str = "libheif";

/// Linux has no codec that whole pictures are left to: libheif's part ends with the
/// coded pictures (`decodes_hevc`).
pub(super) fn ready() -> bool {
    false
}

pub(super) fn heic_into(_data: &[u8], _facts: &HeicFacts, _out: &mut [u8], _cancel: &AtomicI32, _rows: &dyn RowsDone) -> Result<(), Error> {
    Err(heic_unreadable(vec![]))
}

pub(super) fn heic_at_open(_data: &[u8], _header: &Header, _budget: Budget) -> Result<(Decoded, String), Error> {
    Err(heic_unreadable(vec![]))
}

/// Nobody could read a HEIC file: `said` has their words, if there was anybody.
pub(super) fn heic_unreadable(said: Vec<String>) -> Error {
    let nobody = !cfg!(feature = "bundled-hevc") && !decodes_hevc();
    let why = if nobody { messages::HEIC_NEEDS_LIBHEIF.to_string() } else { messages::unreadable_kind(Some("HEIC")) };
    Error::unreadable(why, said).final_()
}

// ---------------------------------------------------------------------------
// The library
// ---------------------------------------------------------------------------

/// `heif_error`, which comes back by value.
#[repr(C)]
struct HeifError {
    code: c_int,
    subcode: c_int,
    message: *const c_char,
}

/// The beginning of `heif_decoding_options`, up to version 3. Only the library makes
/// one, and what `version` doesn't cover isn't touched.
#[repr(C)]
struct Options {
    version: u8,
    ignore_transformations: u8,
    progress: [*const c_void; 4],
    convert_hdr_to_8bit: u8,
    strict_decoding: u8,
}

macro_rules! library {
    ($($field:ident: $name:literal = fn($($arg:ty),*) $(-> $ret:ty)?;)*) => {
        struct Library { $($field: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)* }

        impl Library {
            /// # Safety
            /// `lib` is libheif, opened.
            unsafe fn of(lib: *mut c_void) -> Option<Library> {
                Some(Library { $($field: {
                    // SAFETY: the name is one of libheif's functions, and this its type
                    // in every version (libheif/heif.h).
                    unsafe {
                        let f = libc::dlsym(lib, concat!($name, "\0").as_ptr().cast());
                        if f.is_null() {
                            return None;
                        }
                        std::mem::transmute::<*mut c_void, unsafe extern "C" fn($($arg),*) $(-> $ret)?>(f)
                    }
                },)* })
            }
        }
    };
}

// All since 1.6 (2019) or before.
library! {
    have_decoder: "heif_have_decoder_for_format" = fn(c_int) -> c_int;
    context: "heif_context_alloc" = fn() -> *mut c_void;
    context_free: "heif_context_free" = fn(*mut c_void);
    limit: "heif_context_set_maximum_image_size_limit" = fn(*mut c_void, c_int);
    read: "heif_context_read_from_memory_without_copy" = fn(*mut c_void, *const c_void, usize, *const c_void) -> HeifError;
    primary: "heif_context_get_primary_image_handle" = fn(*mut c_void, *mut *mut c_void) -> HeifError;
    handle_release: "heif_image_handle_release" = fn(*const c_void);
    options: "heif_decoding_options_alloc" = fn() -> *mut Options;
    options_free: "heif_decoding_options_free" = fn(*mut Options);
    decode: "heif_decode_image" = fn(*const c_void, *mut *mut c_void, c_int, c_int, *const Options) -> HeifError;
    width: "heif_image_get_width" = fn(*const c_void, c_int) -> c_int;
    height: "heif_image_get_height" = fn(*const c_void, c_int) -> c_int;
    bits: "heif_image_get_bits_per_pixel_range" = fn(*const c_void, c_int) -> c_int;
    plane: "heif_image_get_plane_readonly" = fn(*const c_void, c_int, *mut c_int) -> *const u8;
    image_release: "heif_image_release" = fn(*const c_void);
}

/// `heif_compression_HEVC`.
const HEVC: c_int = 1;

/// The library, if the system has it and it decodes HEVC: many a distribution
/// has libheif without that part. Looked for once (and again when it may only not
/// have come for want of memory).
fn library() -> Option<&'static Library> {
    static LIBRARY: OnceLock<Option<Library>> = OnceLock::new();
    if let Some(known) = LIBRARY.get() {
        return known.as_ref();
    }
    // SAFETY: a library of the system, by its name; `heif_init` takes no
    // parameters where it is null.
    let load = || unsafe {
        let lib = libc::dlopen(c"libheif.so.1".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
        if lib.is_null() {
            return None;
        }
        // (Since 1.13: it looks for its decoders then.)
        let init = libc::dlsym(lib, c"heif_init".as_ptr());
        if !init.is_null() {
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*const c_void) -> HeifError>(init)(null());
        }
        Library::of(lib).filter(|l| (l.have_decoder)(HEVC) != 0)
    };
    let found = load();
    if found.is_none() && (spare::short() || !crate::sys::has_addresses(32 << 20)) {
        return None;
    }
    LIBRARY.get_or_init(|| found).as_ref()
}

/// Whether this PC's libheif decodes HEVC.
pub(super) fn decodes_hevc() -> bool {
    library().is_some()
}

// ---------------------------------------------------------------------------
// One coded picture at a time
// ---------------------------------------------------------------------------

pub struct Decoder {
    lib: &'static Library,
    size: (u32, u32),
    format: Format,
    given: usize,
    file: Vec<u8>,
    nv12: Vec<u8>,
}

fn wrong(what: &str) -> Failed {
    Failed::NotPorted(format!("the system's libheif {what}"))
}

/// Something of libheif's, let go at the end.
struct Held(*mut c_void, unsafe extern "C" fn(*const c_void));

impl Drop for Held {
    fn drop(&mut self) {
        // SAFETY: got from libheif, and let go once.
        unsafe { (self.1)(self.0) }
    }
}

struct Context(&'static Library, *mut c_void);

impl Drop for Context {
    fn drop(&mut self) {
        // SAFETY: as above.
        unsafe { (self.0.context_free)(self.1) }
    }
}

struct Asked(&'static Library, *mut Options);

impl Drop for Asked {
    fn drop(&mut self) {
        // SAFETY: as above.
        unsafe { (self.0.options_free)(self.1) }
    }
}

/// # Safety
/// `e` was just returned by libheif.
unsafe fn check(e: HeifError) -> Result<(), Failed> {
    match e.code {
        0 => Ok(()),
        // heif_error_Memory_allocation_error
        6 => Err(Failed::Memory),
        code => {
            // SAFETY: a string of the library's, or null.
            let why = if e.message.is_null() { format!("error {code}") } else { unsafe { CStr::from_ptr(e.message) }.to_string_lossy().into_owned() };
            Err(Failed::NotPorted(format!("the system's libheif says: {why}")))
        }
    }
}

/// What decoding takes beside the pictures: libde265 has a thread of its own, and one
/// that can't be started for want of addresses (`ulimit -v`) it waits for, for ever
/// (1.0.15). They are its stack's, 8 MB mostly, of which it uses little.
pub(super) fn beside() -> u64 {
    crate::sys::thread_takes() as u64 + (1 << 20)
}

impl Decoder {
    pub fn new(size: (u32, u32), format: Format) -> Result<Decoder, Failed> {
        let lib = library().ok_or_else(|| wrong("is not there"))?;
        Ok(Decoder { lib, size, format, given: 0, file: Vec::new(), nv12: Vec::new() })
    }

    pub fn give(&mut self, head: &[u8], nals: &[&[u8]], take: &mut Take) -> Result<(), Failed> {
        let k = self.given;
        self.given += 1;
        wrapped(self.size, self.format, head, nals, &mut self.file)?;
        let (l, f) = (self.lib, self.format);
        // SAFETY: the functions as libheif's header has them, each thing used before
        // it is let go (in the order of the declarations, backwards), `file` longest.
        unsafe {
            let context = Context(l, (l.context)());
            if context.1.is_null() {
                return Err(Failed::Memory);
            }
            // (Its own limit is 32,768 a side.)
            (l.limit)(context.1, 1 << 16);
            check((l.read)(context.1, self.file.as_ptr().cast(), self.file.len(), null()))?;
            let mut handle = null_mut();
            check((l.primary)(context.1, &mut handle))?;
            let handle = Held(handle, l.handle_release);
            let options = Asked(l, (l.options)());
            if let Some(o) = options.1.as_mut() {
                o.ignore_transformations = 1;
                if o.version >= 3 {
                    // (Damage that libde265 notices is an error then. A picture that lacks whole
                    // slices comes back all the same, with anything in the gap and no
                    // word of it: libde265 1.0.15 in libheif 1.17.6. Which blocks a slice
                    // covers only decoding it tells, so nothing here can look before.)
                    o.strict_decoding = 1;
                }
            }
            if !crate::sys::has_addresses(beside() as usize) {
                return Err(Failed::Memory);
            }
            let (space, chroma) = if f.chroma == 0 { (2, 0) } else { (0, c_int::from(f.chroma)) };
            let mut image = null_mut();
            check((l.decode)(handle.0, &mut image, space, chroma, options.1))?;
            let image = Held(image, l.image_release);
            let planes = if f.chroma == 0 { 1 } else { 3 };
            let mut got = [Plane { samples: Samples::U8(&[]), stride: 0 }; 3];
            for (p, to) in got.iter_mut().enumerate().take(planes) {
                let halved = |n: u32, by: bool| if p > 0 && by { n.div_ceil(2) } else { n } as usize;
                let (w, h) = (halved(self.size.0, f.chroma < 3), halved(self.size.1, f.chroma == 1));
                let mut stride: c_int = 0;
                let at = (l.plane)(image.0, p as c_int, &mut stride);
                let is = [(l.width)(image.0, p as c_int), (l.height)(image.0, p as c_int), (l.bits)(image.0, p as c_int)];
                let bytes = if f.bits > 8 { 2 } else { 1 };
                if at.is_null() || is != [w as c_int, h as c_int, c_int::from(f.bits)] || (stride as i64) < (w * bytes) as i64 || stride as usize % bytes != 0 {
                    return Err(wrong("gave a picture of another size or kind"));
                }
                let stride = stride as usize / bytes;
                // SAFETY: a plane has `h` rows of `w` samples, `stride` apart; words lie
                // at even places (checked).
                *to = Plane {
                    stride,
                    samples: if bytes == 1 {
                        Samples::U8(std::slice::from_raw_parts(at, stride * (h - 1) + w))
                    } else if at as usize % 2 == 0 {
                        Samples::U16(std::slice::from_raw_parts(at.cast(), stride * (h - 1) + w))
                    } else {
                        return Err(wrong("laid a picture out in a way this reader does not know"));
                    },
                };
            }
            if let (Format::PLAIN, [Plane { samples: Samples::U8(y), stride: a }, Plane { samples: Samples::U8(u), stride: b }, Plane { samples: Samples::U8(v), stride: c }]) = (f, got) {
                let (w, h) = (self.size.0 as usize, self.size.1 as usize);
                let rows = [(y, a, w), (u, b, w.div_ceil(2)), (v, c, w.div_ceil(2))];
                let row = |p: usize, y: usize| &rows[p].0[y * rows[p].1..][..rows[p].2];
                return take(k, paired((w, h), row, &mut self.nv12)?);
            }
            take(k, Coded::Planes(got))
        }
    }
}

/// `file`: a HEIC with this one coded picture.
fn wrapped(size: (u32, u32), format: Format, head: &[u8], nals: &[&[u8]], file: &mut Vec<u8>) -> Result<(), Failed> {
    fn bx(kind: &[u8; 4], parts: &[&[u8]]) -> Vec<u8> {
        let body: usize = parts.iter().map(|p| p.len()).sum();
        [&(8 + body as u32).to_be_bytes()[..], kind, &parts.concat()].concat()
    }
    // The record of its parameter sets: each kind of NAL unit in an array.
    let bits = 0xF8 | (format.bits - 8);
    let mut record = vec![1, 1, 0x60, 0, 0, 0, 0x90, 0, 0, 0, 0, 0, 153, 0xF0, 0, 0xFC, 0xFC | format.chroma, bits, bits, 0, 0, 0x0F];
    let sets: Vec<&[u8]> = parameter_sets(head);
    record.push(sets.len() as u8);
    for n in &sets {
        let long = u16::try_from(n.len()).map_err(|_| wrong("can't be given parameter sets this long"))?;
        record.extend_from_slice(&[0x80 | (n[0] >> 1 & 63), 0, 1]);
        record.extend_from_slice(&long.to_be_bytes());
        record.extend_from_slice(n);
    }
    let long: usize = nals.iter().map(|n| n.len() + 4).sum();
    let ftyp = bx(b"ftyp", &[b"heic\0\0\0\0mif1heic"]);
    let whole = |iloc: &[u8]| {
        // (The colours are those libheif gives out by itself, whatever the stream says:
        // else it works the samples over into them.)
        let colr = bx(b"colr", &[b"nclx", &[0, 1, 0, 13, 0, 6, 0x80]]);
        let ipco = bx(b"ipco", &[&bx(b"hvcC", &[&record]), &bx(b"ispe", &[&[0; 4], &size.0.to_be_bytes(), &size.1.to_be_bytes()]), &colr]);
        let ipma = bx(b"ipma", &[&[0; 4], &[0, 0, 0, 1, 0, 1, 3, 0x81, 2, 3]]);
        bx(
            b"meta",
            &[
                &[0; 4],
                &bx(b"hdlr", &[&[0; 8], b"pict", &[0; 13]]),
                &bx(b"pitm", &[&[0; 4], &[0, 1]]),
                iloc,
                &bx(b"iinf", &[&[0; 4], &[0, 1], &bx(b"infe", &[&[2, 0, 0, 0], &[0, 1, 0, 0], b"hvc1\0"])]),
                &bx(b"iprp", &[&ipco, &ipma]),
            ],
        )
    };
    // (Version 0, offsets and lengths of 4 bytes, one item of one piece.)
    let iloc = |at: u32| bx(b"iloc", &[&[0; 4], &[0x44, 0], &[0, 1, 0, 1, 0, 0, 0, 1], &at.to_be_bytes(), &(long as u32).to_be_bytes()]);
    let at = ftyp.len() + whole(&iloc(0)).len() + 8;
    if u32::try_from(at + long).is_err() {
        return Err(wrong("can't take a picture of 4 GB"));
    }
    file.clear();
    file.try_reserve(at + long).map_err(|_| Failed::Memory)?;
    file.extend(ftyp);
    file.extend(whole(&iloc(at as u32)));
    file.extend((8 + long as u32).to_be_bytes());
    file.extend(b"mdat");
    for n in nals {
        file.extend((n.len() as u32).to_be_bytes());
        file.extend_from_slice(n);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::isobmff::Heif;

    #[test]
    fn a_coded_picture_gets_a_file_around_it() {
        let head = [&[0, 0, 0, 1, 0x40, 1, 7][..], &[0, 0, 0, 1, 0x42, 1, 8, 9], &[0, 0, 0, 1, 0x44, 1]].concat();
        let mut file = vec![1, 2, 3];
        wrapped((640, 48), Format { chroma: 2, bits: 10 }, &head, &[&[0x26, 1, 5], &[0x26, 1, 6, 7]], &mut file).unwrap();
        let h = Heif::parse(&file).unwrap();
        assert!(h.outside_meta.is_none() && h.primary == Some(1) && h.item(1).unwrap().kind == *b"hvc1");
        assert_eq!(h.ispe(1), Some((640, 48)));
        let c = h.hvcc(1).unwrap();
        assert_eq!((c.chroma_format, c.bit_depth_luma, c.bit_depth_chroma, c.length_size), (2, 10, 10, 4));
        let sets: Vec<&[u8]> = c.nal_units.iter().map(|&(at, len)| &file[at..at + len]).collect();
        assert_eq!(sets, [&[0x40, 1, 7][..], &[0x42, 1, 8, 9], &[0x44, 1]]);
        assert_eq!(h.item_data(1).unwrap(), [0, 0, 0, 3, 0x26, 1, 5, 0, 0, 0, 4, 0x26, 1, 6, 7]);
    }
}
