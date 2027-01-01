//! libjpeg-turbo 3.1.0 through TurboJPEG 3's API (`turbojpeg-sys` 1.2.0,
//! built from the source inside the crate: PHASE5_DESIGN 3.3 and 4.8, P5-7).
//! Python reads the JPEG kinds zune-jpeg does not take with libjpeg-turbo
//! too (libvips' for 8-bit arithmetic-coded and lossless files,
//! imagecodecs' for 12- and 16-bit ones and for a JPEG inside a BMP or a
//! TIFF), so the engine asks the same library.
//!
//! The decoder's settings are libjpeg's defaults, which libvips and
//! imagecodecs keep: the accurate integer IDCT (`JDCT_ISLOW`) and fancy
//! upsampling. Each decode gets an instance of its own, so that the first
//! warning of that decode is the one told (libjpeg tells only the first one
//! of an image, `emit_message`; TurboJPEG's error text is per thread).

use std::ffi::CStr;

use turbojpeg_sys as tj;

/// The TurboJPEG 3 functions used here, declared with C's own types.
/// turbojpeg-sys 1.2.0's pregenerated bindings were made on a 64-bit Unix,
/// where `size_t` is `unsigned long`: on Windows that is 32 bits, so every
/// `size_t` in them (a JPEG's length, `tj3Transform`'s output sizes) would
/// be passed or written at the wrong width. Here `size_t` is `usize`. The
/// constants and `tjtransform` (ints and pointers only) are the crate's.
mod ffi {
    use std::ffi::{c_char, c_int, c_void};
    use turbojpeg_sys::{tjregion, tjtransform};

    pub type Handle = *mut c_void;

    extern "C" {
        pub fn tj3Init(init_type: c_int) -> Handle;
        pub fn tj3Destroy(handle: Handle);
        pub fn tj3Get(handle: Handle, param: c_int) -> c_int;
        pub fn tj3Set(handle: Handle, param: c_int, value: c_int) -> c_int;
        pub fn tj3SetCroppingRegion(handle: Handle, region: tjregion) -> c_int;
        pub fn tj3DecompressHeader(handle: Handle, jpeg_buf: *const u8, jpeg_size: usize) -> c_int;
        pub fn tj3Decompress8(handle: Handle, jpeg_buf: *const u8, jpeg_size: usize, dst: *mut u8, pitch: c_int, pixel_format: c_int) -> c_int;
        pub fn tj3Decompress12(handle: Handle, jpeg_buf: *const u8, jpeg_size: usize, dst: *mut i16, pitch: c_int, pixel_format: c_int) -> c_int;
        pub fn tj3Decompress16(handle: Handle, jpeg_buf: *const u8, jpeg_size: usize, dst: *mut u16, pitch: c_int, pixel_format: c_int) -> c_int;
        pub fn tj3Transform(
            handle: Handle,
            jpeg_buf: *const u8,
            jpeg_size: usize,
            n: c_int,
            dst_bufs: *mut *mut u8,
            dst_sizes: *mut usize,
            transforms: *const tjtransform,
        ) -> c_int;
        pub fn tj3Free(buffer: *mut c_void);
        pub fn tj3GetErrorStr(handle: Handle) -> *mut c_char;
        pub fn tj3GetErrorCode(handle: Handle) -> c_int;
    }
}

/// The C runtime's own environment, from which libjpeg-turbo takes its SIMD
/// switches (`clib::set_c_env` changes it). On Windows the exe, the Rust code
/// and libjpeg-turbo all use the one msvcrt.dll (3.3's import check), which
/// already exports this to libjpeg-turbo.
mod crt {
    extern "C" {
        pub fn getenv(name: *const std::ffi::c_char) -> *const std::ffi::c_char;
    }
}

/// Whether this engine set `JSIMD_FORCESSE2` itself (so that lifting the cap
/// never removes a value the user gave).
static HELD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Hold libjpeg-turbo's SIMD to SSE2, or lift that hold (PHASE5_DESIGN 3.4:
/// the small PC's "no AVX2", `DFV_SIM_CPU`, by libjpeg-turbo's own switch
/// `JSIMD_FORCESSE2`; on x86-64 it has only SSE2 and AVX2 code). libjpeg-turbo
/// reads the switch once per thread, at that thread's first decode (its
/// `simd_support` is thread-local), so it holds for threads that have not
/// decoded with it yet: `budget::apply_sim_cpu` sets it before any decode.
pub fn hold_simd_to_sse2(hold: bool) {
    use std::sync::atomic::Ordering;
    if hold {
        crate::clib::set_c_env(c"JSIMD_FORCESSE2", c"1");
        HELD.store(true, Ordering::SeqCst);
    } else if HELD.swap(false, Ordering::SeqCst) {
        crate::clib::set_c_env(c"JSIMD_FORCESSE2", c"");
    }
}

/// Whether libjpeg-turbo, asking the C runtime, would find `JSIMD_FORCESSE2=1`.
pub fn simd_held_to_sse2() -> bool {
    // SAFETY: a NUL-terminated name; the answer is read before any other
    // call can change the environment on this thread.
    let p = unsafe { crt::getenv(c"JSIMD_FORCESSE2".as_ptr()) };
    !p.is_null() && unsafe { CStr::from_ptr(p) }.to_bytes() == b"1"
}

/// What a JPEG's headers say (`tj3DecompressHeader`, then `tj3Get`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Facts {
    pub width: u32,
    pub height: u32,
    /// Bits per sample (2 to 16).
    pub precision: u8,
    /// libjpeg's `jpeg_color_space`, as TurboJPEG names it (`TJCS_*`).
    pub colorspace: i32,
    /// A lossless (SOF3) file.
    pub lossless: bool,
}

/// The layout of the decoded pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    Grey,
    Rgb,
    /// The four samples as stored (CMYK, or YCCK turned into CMYK).
    Cmyk,
}

impl Layout {
    pub fn channels(self) -> usize {
        match self {
            Layout::Grey => 1,
            Layout::Rgb => 3,
            Layout::Cmyk => 4,
        }
    }

    fn pixel_format(self) -> CInt {
        (match self {
            Layout::Grey => tj::TJPF_TJPF_GRAY,
            Layout::Rgb => tj::TJPF_TJPF_RGB,
            Layout::Cmyk => tj::TJPF_TJPF_CMYK,
        }) as CInt
    }
}

type CInt = std::os::raw::c_int;

/// How a decode ended without an error: clean, or with libjpeg's first
/// warning (the picture is whole, and drawn as libjpeg drew it).
pub type Warned = Option<String>;

/// One TurboJPEG decompressor.
pub struct Turbo {
    handle: ffi::Handle,
}

// The handle is used by one thread at a time (`&mut self`).
unsafe impl Send for Turbo {}

impl Drop for Turbo {
    fn drop(&mut self) {
        // SAFETY: the handle came from tj3Init and is destroyed once.
        unsafe { ffi::tj3Destroy(self.handle) }
    }
}

/// The library's variables that each thread has of its own (its last error, the
/// CPU's kind) are made when a thread first uses one, and GCC's runtime on Windows
/// ends the program when there is no memory for them (P6-W5): so they are made here,
/// with memory that was there a moment ago. False if there wasn't. (`sys::guard`
/// has it do its first time in the process at the start.)
pub(crate) fn ready() -> bool {
    use std::cell::Cell;
    thread_local!(static READY: Cell<bool> = const { Cell::new(false) });
    if !READY.get() {
        let room = [(); 4].map(|()| crate::room::filled::<u8>(16 << 10));
        if room.iter().any(|r| r.is_err()) {
            return false;
        }
        drop(room);
        // SAFETY: with no handle it is the thread's own text that is asked for.
        unsafe { ffi::tj3GetErrorStr(std::ptr::null_mut()) };
        READY.set(true);
    }
    true
}

impl Turbo {
    /// A decompressor with libjpeg's default settings.
    pub fn new() -> Result<Turbo, String> {
        if !ready() {
            crate::room::leave_out();
            return Err("Memory allocation failure".into());
        }
        // SAFETY: plain FFI call; a null handle is an error.
        let handle = unsafe { ffi::tj3Init(tj::TJINIT_TJINIT_DECOMPRESS as CInt) };
        if handle.is_null() {
            // (Nothing else keeps it from one.)
            crate::room::leave_out();
            return Err(last_words(std::ptr::null_mut()));
        }
        Ok(Turbo { handle })
    }

    /// The headers of `data` (everything up to the first scan).
    pub fn header(&mut self, data: &[u8]) -> Result<Facts, String> {
        // SAFETY: the buffer and its length are valid for the call.
        let rc = unsafe { ffi::tj3DecompressHeader(self.handle, data.as_ptr(), data.len()) };
        if rc != 0 && self.fatal() {
            return Err(last_words(self.handle));
        }
        let f = self.facts();
        if f.width == 0 || f.height == 0 {
            // TurboJPEG reads the headers with `require_image` off: a stream
            // that ends (or holds only tables) before any frame is a success
            // with no size (`JPEG_HEADER_TABLES_ONLY`; the instance's size is
            // still its first -1). libjpeg's other callers (libvips,
            // imagecodecs) ask for an image, and libjpeg stops them here.
            return Err(NO_IMAGE.to_string());
        }
        Ok(f)
    }

    /// What the last header read set (also when TurboJPEG then refused the
    /// file for a colour space it has no name for: two components, say).
    pub fn facts(&self) -> Facts {
        // SAFETY: plain FFI calls on a live handle.
        let get = |p: tj::TJPARAM| unsafe { ffi::tj3Get(self.handle, p as CInt) };
        Facts {
            width: get(tj::TJPARAM_TJPARAM_JPEGWIDTH).max(0) as u32,
            height: get(tj::TJPARAM_TJPARAM_JPEGHEIGHT).max(0) as u32,
            precision: get(tj::TJPARAM_TJPARAM_PRECISION).clamp(0, 255) as u8,
            colorspace: get(tj::TJPARAM_TJPARAM_COLORSPACE),
            lossless: get(tj::TJPARAM_TJPARAM_LOSSLESS) == 1,
        }
    }

    /// Decode 2- to 8-bit samples into `out` (`pitch` bytes a row).
    pub fn decode8(&mut self, data: &[u8], out: &mut [u8], pitch: usize, layout: Layout) -> Result<Warned, String> {
        let f = self.header(data)?;
        check_room(out.len(), pitch, f, layout)?;
        // SAFETY: `out` holds `height` rows of `pitch` bytes (checked above).
        let rc = unsafe {
            ffi::tj3Decompress8(self.handle, data.as_ptr(), data.len(), out.as_mut_ptr(), pitch as CInt, layout.pixel_format())
        };
        self.ended(rc)
    }

    /// The first `rows` rows of the picture into `out` (`pitch` bytes a
    /// row), as a reader gets them that asks libjpeg for no row past them
    /// and then drops the picture (libtiff, for a last strip coded taller
    /// than its rows): what libjpeg says of the data after those rows is not
    /// heard. TurboJPEG always goes through to the end (`tj3Decompress8`
    /// skips the rows it is told to leave out, which reads their data), so
    /// when it says anything, where it said it is found by decoding again:
    /// the last row wanted has been written, or not, by then. None: TurboJPEG
    /// can't leave rows out of this one (a lossless file, or a subsampling
    /// it has no name for).
    pub fn decode8_top(&mut self, data: &[u8], out: &mut [u8], pitch: usize, layout: Layout, rows: usize) -> Result<Option<Warned>, String> {
        let f = self.header(data)?;
        if rows == 0 || rows > f.height as usize {
            return Err(format!("{rows} rows of a picture of {}", f.height));
        }
        check_room(out.len(), pitch, Facts { height: rows as u32, ..f }, layout)?;
        let region = tj::tjregion { x: 0, y: 0, w: 0, h: rows as CInt };
        // SAFETY: a plain struct on a live handle whose header was read.
        if unsafe { ffi::tj3SetCroppingRegion(self.handle, region) } != 0 {
            return Ok(None);
        }
        let done = self.top_rows(data, out, pitch, layout, rows);
        let all = tj::tjregion { x: 0, y: 0, w: 0, h: 0 };
        // SAFETY: as above (all zeros: the whole picture again).
        unsafe {
            ffi::tj3SetCroppingRegion(self.handle, all);
            ffi::tj3Set(self.handle, tj::TJPARAM_TJPARAM_STOPONWARNING as CInt, 0);
        }
        done.map(Some)
    }

    fn top_rows(&mut self, data: &[u8], out: &mut [u8], pitch: usize, layout: Layout, rows: usize) -> Result<Warned, String> {
        let row = self.facts().width as usize * layout.channels();
        let last = (rows - 1) * pitch..(rows - 1) * pitch + row;
        // One decode, ending at the first warning when `stop`. Gives how it
        // ended, and whether the last row was written before that.
        let mut run = |stop: bool| -> (Result<Warned, String>, bool) {
            let mut ended = Ok(None);
            // Written: the row does not keep what it was filled with, one
            // way or the other (a black or a white row equals one filling).
            for fill in [0x00u8, 0xFF] {
                out[last.clone()].fill(fill);
                // SAFETY: `out` holds `rows` rows of `pitch` bytes (checked
                // by the caller), which is all the cropping region writes.
                let rc = unsafe {
                    ffi::tj3Set(self.handle, tj::TJPARAM_TJPARAM_STOPONWARNING as CInt, stop as CInt);
                    ffi::tj3Decompress8(self.handle, data.as_ptr(), data.len(), out.as_mut_ptr(), pitch as CInt, layout.pixel_format())
                };
                ended = self.ended(rc);
                if ended == Ok(None) || out[last.clone()].iter().any(|&b| b != fill) {
                    return (ended, true);
                }
            }
            (ended, false)
        };
        let (ended, written) = run(false);
        let heard = match ended {
            Ok(None) => return Ok(None),
            Err(words) if !written => return Err(words),
            _ => match run(true) {
                // Heard only after the last row: libtiff has stopped by then.
                (_, true) => None,
                (Ok(first), false) => first,
                (Err(words), false) => Some(words),
            },
        };
        // The decode that stopped early left the last row filled: once more.
        if heard.is_some() {
            let _ = run(false);
        }
        Ok(heard)
    }

    /// Decode 9- to 12-bit samples into `out` (`pitch` samples a row).
    pub fn decode12(&mut self, data: &[u8], out: &mut [i16], pitch: usize, layout: Layout) -> Result<Warned, String> {
        let f = self.header(data)?;
        check_room(out.len(), pitch, f, layout)?;
        // SAFETY: as decode8, in samples.
        let rc = unsafe {
            ffi::tj3Decompress12(self.handle, data.as_ptr(), data.len(), out.as_mut_ptr(), pitch as CInt, layout.pixel_format())
        };
        self.ended(rc)
    }

    /// Decode 13- to 16-bit samples (lossless only) into `out` (`pitch`
    /// samples a row).
    pub fn decode16(&mut self, data: &[u8], out: &mut [u16], pitch: usize, layout: Layout) -> Result<Warned, String> {
        let f = self.header(data)?;
        check_room(out.len(), pitch, f, layout)?;
        // SAFETY: as decode8, in samples.
        let rc = unsafe {
            ffi::tj3Decompress16(self.handle, data.as_ptr(), data.len(), out.as_mut_ptr(), pitch as CInt, layout.pixel_format())
        };
        self.ended(rc)
    }

    /// Whether the last call failed for good (not a warning). TurboJPEG's
    /// code says "warning" whenever a warning came first, also when an error
    /// then stopped the call (`tj3GetErrorCode` reads only `jerr.warning`);
    /// libjpeg writes out its first warning only, and an error after it, so
    /// the words left say which it was.
    fn fatal(&self) -> bool {
        // SAFETY: plain FFI call on a live handle.
        let code = unsafe { ffi::tj3GetErrorCode(self.handle) };
        code != tj::TJERR_TJERR_WARNING as CInt || !warning_words(&last_words(self.handle))
    }

    /// A decode's answer: `rc` 0 is clean; -1 with a warning is a whole
    /// picture and libjpeg's first warning; else the error's words.
    fn ended(&mut self, rc: CInt) -> Result<Warned, String> {
        if rc == 0 {
            return Ok(None);
        }
        let words = last_words(self.handle);
        if self.fatal() {
            Err(words)
        } else {
            Ok(Some(words))
        }
    }
}

/// Each row of 8 x 8 blocks of component `ci` as libjpeg reads them
/// (`jpeg_read_coefficients`, through TurboJPEG's lossless transform with no
/// output and a custom filter): `each(block_row, blocks)`, the row's blocks
/// one after another, 64 quantised coefficients each in natural order. The
/// whole component is read, padding blocks included. Gives libjpeg's first
/// warning, if any.
pub fn component_blocks(data: &[u8], ci: usize, each: &mut dyn FnMut(usize, &[i16])) -> Result<Warned, String> {
    struct State<'a> {
        ci: CInt,
        each: &'a mut dyn FnMut(usize, &[i16]),
        failed: bool,
    }
    unsafe extern "C" fn filter(
        coeffs: *mut std::os::raw::c_short,
        array: tj::tjregion,
        _plane: tj::tjregion,
        ci: CInt,
        _ti: CInt,
        t: *mut tj::tjtransform,
    ) -> CInt {
        // SAFETY: `data` is the State this call's caller set, alive for the
        // whole transform; `coeffs` holds `array.w / 8` blocks of 64.
        let st = unsafe { &mut *((*t).data as *mut State<'_>) };
        if ci != st.ci {
            return 0;
        }
        if array.w < 0 || array.y < 0 || coeffs.is_null() {
            st.failed = true;
            return -1;
        }
        let blocks = unsafe { std::slice::from_raw_parts(coeffs as *const i16, array.w as usize / 8 * 64) };
        let row = array.y as usize / 8;
        let each = &mut st.each;
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| each(row, blocks))).is_err() {
            st.failed = true;
            return -1;
        }
        0
    }
    // SAFETY: plain FFI call; a null handle is an error.
    let handle = unsafe { ffi::tj3Init(tj::TJINIT_TJINIT_TRANSFORM as CInt) };
    if handle.is_null() {
        return Err(last_words(std::ptr::null_mut()));
    }
    let t = Turbo { handle };
    let mut st = State { ci: ci as CInt, each, failed: false };
    // SAFETY: an all-zero tjtransform is "no operation, no options".
    let mut x: tj::tjtransform = unsafe { std::mem::zeroed() };
    x.op = tj::TJXOP_TJXOP_NONE as CInt;
    x.options = (tj::TJXOPT_NOOUTPUT | tj::TJXOPT_COPYNONE) as CInt;
    x.data = &mut st as *mut State<'_> as *mut std::ffi::c_void;
    x.customFilter = Some(filter);
    let mut dst: *mut u8 = std::ptr::null_mut();
    let mut size: usize = 0;
    // SAFETY: one transform, its destination pointer and size; `st` outlives the call.
    let rc = unsafe { ffi::tj3Transform(t.handle, data.as_ptr(), data.len(), 1, &mut dst, &mut size, &x) };
    if !dst.is_null() {
        // SAFETY: a buffer TurboJPEG allocated.
        unsafe { ffi::tj3Free(dst as *mut std::ffi::c_void) };
    }
    if st.failed {
        return Err("the coefficients could not be taken".into());
    }
    let mut t = t;
    t.ended(rc)
}

/// `out` must hold the picture: `height` rows of `pitch` units, each row at
/// least `width * channels` of them.
fn check_room(len: usize, pitch: usize, f: Facts, layout: Layout) -> Result<(), String> {
    let (w, h) = (f.width as usize, f.height as usize);
    if w == 0 || h == 0 {
        return Err("the JPEG's header gives no size".into());
    }
    let row = w.checked_mul(layout.channels()).ok_or("the picture is too wide")?;
    if pitch < row || pitch.checked_mul(h - 1).and_then(|n| n.checked_add(row)).is_none_or(|n| n > len) {
        return Err(format!("a buffer of {len} for a {w} x {h} picture"));
    }
    if pitch > CInt::MAX as usize {
        return Err("the picture's rows are too long".into());
    }
    Ok(())
}

/// libjpeg's JERR_NO_IMAGE.
pub const NO_IMAGE: &str = "JPEG datastream contains no image";

/// libjpeg's JWRN_JPEG_EOF, which its memory source says each time it is
/// asked for bytes past the end (and hands over a made-up end marker).
const RAN_OUT: &str = "Premature end of JPEG file";

/// Whether libjpeg's source ran out while it read the headers of `data`,
/// before anything else made it warn: TurboJPEG asked to stop at the first
/// warning (`TJPARAM_STOPONWARNING`), and that warning is JWRN_JPEG_EOF. A
/// source that runs out after another warning (extra bytes before a marker)
/// is not seen: libjpeg says only its first warning.
pub fn header_ran_out(data: &[u8]) -> bool {
    let Ok(t) = Turbo::new() else { return false };
    // SAFETY: plain FFI calls on a live handle; the buffer and its length are
    // valid for the call.
    unsafe {
        ffi::tj3Set(t.handle, tj::TJPARAM_TJPARAM_STOPONWARNING as CInt, 1);
        if ffi::tj3DecompressHeader(t.handle, data.as_ptr(), data.len()) == 0 {
            return false;
        }
        ffi::tj3GetErrorCode(t.handle) == tj::TJERR_TJERR_WARNING as CInt && last_words(t.handle).starts_with(RAN_OUT)
    }
}

/// Whether `words` are one of libjpeg's warnings (the `JWRN_` messages of
/// libjpeg-turbo 3.1.0's jerror.h); no error message starts like these.
pub(crate) fn warning_words(words: &str) -> bool {
    [
        "Unknown Adobe color transform code ",
        "Corrupt JPEG data: ",
        "Inconsistent progression sequence for component ",
        "Warning: unknown JFIF revision number ",
        RAN_OUT,
        "Invalid SOS parameters for sequential JPEG",
        "Application transferred too many scanlines",
    ]
    .iter()
    .any(|w| words.starts_with(w))
}

/// Whether `words` say that libjpeg (JERR_OUT_OF_MEMORY) or TurboJPEG was refused
/// memory.
pub(crate) fn no_memory(words: &str) -> bool {
    words.starts_with("Insufficient memory") || words.contains("Memory allocation failure")
}

/// The text of the last error or warning (`tj3GetErrorStr`). One for want of memory
/// is no fault of the file, whatever the caller takes it for (P6-W5).
fn last_words(handle: ffi::Handle) -> String {
    // SAFETY: TurboJPEG returns a NUL-terminated string it owns (per thread,
    // or per instance), valid until the next call on this thread.
    unsafe {
        let p = ffi::tj3GetErrorStr(handle);
        if p.is_null() {
            return String::new();
        }
        let words = CStr::from_ptr(p).to_string_lossy().into_owned();
        if no_memory(&words) {
            crate::room::leave_out();
        }
        words
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn libjpeg_words_come_through() {
        let mut t = Turbo::new().unwrap();
        let err = t.header(&[0x00, 0x00, 0xFF, 0xD8]).unwrap_err();
        assert_eq!(err, "Not a JPEG file: starts with 0x00 0x00");
        let mut out = vec![0u8; 16];
        let err = t.decode8(&[0xFF, 0xD8, 0xFF, 0xD9], &mut out, 4, Layout::Rgb).unwrap_err();
        assert!(!err.is_empty());
    }

    #[test]
    fn a_stream_with_no_frame_is_no_image_and_a_cut_one_ran_out() {
        // An end marker before any frame, and a JFIF segment cut short (the
        // source runs out; libjpeg makes up an end marker): as libvips and
        // imagecodecs are told (checked with pyvips and imagecodecs).
        let eoi = [0xFF, 0xD8, 0xFF, 0xD9];
        let cut = [0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00];
        for data in [&eoi[..], &cut[..]] {
            assert_eq!(Turbo::new().unwrap().header(data).unwrap_err(), NO_IMAGE);
        }
        assert!(!header_ran_out(&eoi));
        assert!(header_ran_out(&cut));
    }
}
