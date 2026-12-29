//! macOS' own HEVC decoder, VideoToolbox, driven as `mf.rs` drives Windows': a coded
//! picture in, NV12 out, or P010 where it has 10 bits (PHASE6_DESIGN 5.1, P6-N3e). It
//! works on the machine's decoder where there is one for the picture, else on the CPU;
//! that is its choice. What it refuses `heif.rs` leaves to ImageIO (`apple.rs`).
//!
//! The frameworks are opened with the first HEIC, never at start-up, and each function is
//! looked up by its name: one that a macOS hadn't would cost this road, not the program.
//!
//! **One session, many pictures in work.** A session takes 30 to 130 ms to make, and
//! decodes the faster the more it has been given (bench/ci/heic_ways.py). So all decoders of a
//! picture share one, each gives it a few coded pictures ahead ([`ahead`]) and converts
//! those that came back; and a session of tiles is kept for the next picture with the
//! same parameter sets (all photos of a phone, all rows of a picture read by rows).
//!
//! **Nothing here can be outlived.** A picture in work is known by a number, not by an
//! address: [`told`], which VideoToolbox calls on a thread of its own, looks the number up
//! in [`FLYING`], and goes nowhere if nobody waits for it any more or it comes twice. What was given
//! in belongs to its sample buffer, what comes back is held until it is converted. A session
//! ends when all it was given has come back; one that says nothing is never waited for twice
//! ([`patience`]).
//!
//! **Nor does any call here have to come back** (P6-N3h). To make a session, to give it a picture and to end it are messages to
//! the service that never answered ImageIO, so each is done by a thread of `waited.rs`, with what it needs for its own: whoever asked waits for
//! as long as [`patience`] says, and while the picture is wanted. (All others stay in this process: descriptions, buffers, and
//! the memory of a picture that has come back.)
//!
//! All of it but Apple's functions themselves runs in the tests on Windows too, against
//! functions made up there around Windows' decoder (`videotoolbox/made_up.rs`).

use std::ffi::{c_int, c_void};
use std::mem::ManuallyDrop;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use super::heif::{Coded, Failed, Nv12, Take};
use super::hevc;
use super::hevc_decoder::Format;
use super::waited::{self, Desk, Not, Road};

#[cfg(windows)]
mod made_up;
#[cfg(windows)]
use made_up::calls;
#[cfg(windows)]
pub(super) use made_up::alone;

/// Any object of Core Foundation's kind.
type Ref = *const c_void;

/// `CMTime`: 24 bytes, laid out on 4.
#[repr(C, packed(4))]
#[derive(Clone, Copy)]
struct Time {
    value: i64,
    scale: i32,
    flags: u32,
    epoch: i64,
}

/// `VTDecompressionOutputCallback`.
type Told = unsafe extern "C" fn(*mut c_void, *mut c_void, i32, u32, Ref, Time, Time);

/// `VTDecompressionOutputCallbackRecord`.
#[repr(C, packed(4))]
struct Tell {
    call: Told,
    with: *mut c_void,
}

const _: () = assert!(size_of::<Time>() == 24 && size_of::<Tell>() == 16 && size_of::<usize>() == 8);

/// Where the functions are.
#[cfg(target_os = "macos")]
const LIBRARIES: [&std::ffi::CStr; 5] = [
    c"/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation",
    c"/System/Library/Frameworks/CoreMedia.framework/CoreMedia",
    c"/System/Library/Frameworks/CoreVideo.framework/CoreVideo",
    c"/System/Library/Frameworks/VideoToolbox.framework/VideoToolbox",
    c"/usr/lib/libobjc.A.dylib",
];

macro_rules! calls {
    ($($field:ident: $library:literal $name:literal = $kind:ty;)*) => {
        struct Calls { $($field: $kind,)* }

        #[cfg(target_os = "macos")]
        impl Calls {
            fn load() -> Result<Calls, &'static str> {
                // SAFETY: libraries of the system, which stay; the names are Apple's, and
                // these their types by its headers (what was read of them: PHASE6_DESIGN 5.1).
                unsafe {
                    let mut open = [null_mut(); LIBRARIES.len()];
                    for (to, name) in open.iter_mut().zip(LIBRARIES) {
                        *to = libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
                        if to.is_null() {
                            return Err("a framework");
                        }
                    }
                    Ok(Calls { $($field: {
                        let at = libc::dlsym(open[$library], concat!($name, "\0").as_ptr().cast());
                        if at.is_null() {
                            return Err($name);
                        }
                        std::mem::transmute::<*mut c_void, $kind>(at)
                    },)* })
                }
            }
        }
    };
}

// All since macOS 10.13 or before. Those that "create" hand over what they give.
calls! {
    release: 0 "CFRelease" = unsafe extern "C" fn(Ref);
    retain: 0 "CFRetain" = unsafe extern "C" fn(Ref) -> Ref;
    number: 0 "CFNumberCreate" = unsafe extern "C" fn(Ref, isize, *const c_void) -> Ref;
    dictionary: 0 "CFDictionaryCreate" = unsafe extern "C" fn(Ref, *const Ref, *const Ref, isize, *const c_void, *const c_void) -> Ref;
    of_keys: 0 "kCFTypeDictionaryKeyCallBacks" = *const c_void;
    of_values: 0 "kCFTypeDictionaryValueCallBacks" = *const c_void;
    describe: 1 "CMVideoFormatDescriptionCreateFromHEVCParameterSets" = unsafe extern "C" fn(Ref, usize, *const *const u8, *const usize, c_int, Ref, *mut Ref) -> i32;
    block: 1 "CMBlockBufferCreateWithMemoryBlock" = unsafe extern "C" fn(Ref, *mut c_void, usize, Ref, *const c_void, usize, usize, u32, *mut Ref) -> i32;
    inside: 1 "CMBlockBufferGetDataPointer" = unsafe extern "C" fn(Ref, usize, *mut usize, *mut usize, *mut *mut u8) -> i32;
    sample: 1 "CMSampleBufferCreateReady" = unsafe extern "C" fn(Ref, Ref, Ref, isize, isize, *const c_void, isize, *const usize, *mut Ref) -> i32;
    pixel_format: 2 "kCVPixelBufferPixelFormatTypeKey" = *const Ref;
    format_of: 2 "CVPixelBufferGetPixelFormatType" = unsafe extern "C" fn(Ref) -> u32;
    width_of: 2 "CVPixelBufferGetWidth" = unsafe extern "C" fn(Ref) -> usize;
    height_of: 2 "CVPixelBufferGetHeight" = unsafe extern "C" fn(Ref) -> usize;
    planes_of: 2 "CVPixelBufferGetPlaneCount" = unsafe extern "C" fn(Ref) -> usize;
    rows_of: 2 "CVPixelBufferGetHeightOfPlane" = unsafe extern "C" fn(Ref, usize) -> usize;
    stride_of: 2 "CVPixelBufferGetBytesPerRowOfPlane" = unsafe extern "C" fn(Ref, usize) -> usize;
    plane_of: 2 "CVPixelBufferGetBaseAddressOfPlane" = unsafe extern "C" fn(Ref, usize) -> *const u8;
    lock: 2 "CVPixelBufferLockBaseAddress" = unsafe extern "C" fn(Ref, u64) -> i32;
    unlock: 2 "CVPixelBufferUnlockBaseAddress" = unsafe extern "C" fn(Ref, u64) -> i32;
    create: 3 "VTDecompressionSessionCreate" = unsafe extern "C" fn(Ref, Ref, Ref, Ref, *const Tell, *mut Ref) -> i32;
    decode: 3 "VTDecompressionSessionDecodeFrame" = unsafe extern "C" fn(Ref, Ref, u32, *mut c_void, *mut u32) -> i32;
    wait: 3 "VTDecompressionSessionWaitForAsynchronousFrames" = unsafe extern "C" fn(Ref) -> i32;
    invalidate: 3 "VTDecompressionSessionInvalidate" = unsafe extern "C" fn(Ref);
    push: 4 "objc_autoreleasePoolPush" = unsafe extern "C" fn() -> *mut c_void;
    pop: 4 "objc_autoreleasePoolPop" = unsafe extern "C" fn(*mut c_void);
}

// SAFETY: functions, and constants that nobody writes.
unsafe impl Send for Calls {}
unsafe impl Sync for Calls {}

/// The functions, or what of them this macOS hasn't.
#[cfg(target_os = "macos")]
fn calls() -> Result<&'static Calls, &'static str> {
    static CALLS: std::sync::OnceLock<Result<Calls, &'static str>> = std::sync::OnceLock::new();
    CALLS.get_or_init(Calls::load).as_ref().map_err(|&what| what)
}

/// `kCFNumberSInt32Type`.
const INT_32: isize = 3;
/// `kCMBlockBufferAssureMemoryNowFlag`.
const MEMORY_NOW: u32 = 1;
/// `kVTDecodeFrame_EnableAsynchronousDecompression`.
const MAY_COME_LATER: u32 = 1;
/// `kVTDecodeInfo_FrameDropped`.
const DROPPED: u32 = 1 << 1;
/// `kCVPixelBufferLock_ReadOnly`.
const ONLY_READ: u64 = 1;
/// `kVTCouldNotFindVideoDecoderErr`.
const NO_DECODER: i32 = -12906;
/// `kVTInvalidSessionErr`, `kVTVideoDecoderMalfunctionErr`, `kVTVideoDecoderRemovedErr`,
/// `kVTSessionMalfunctionErr`: what a session that was kept may say when it is stale.
const STALE: [i32; 4] = [-12903, -12911, -17690, -17691];
/// Ours, for a picture that didn't come though nothing was wrong.
const NO_PICTURE: i32 = 1;

/// For how long a session that was given coded pictures of `pixels` pixels may say nothing at all before it is
/// given up: it is left as it is then, as waiting for it, too, might never end, and nobody asks for its
/// like again ([`MISSING`]). A processor alone decodes some 50 megapixels a second (the Intel runner).
fn patience(pixels: u64) -> Duration {
    Duration::from_millis(if cfg!(test) { 2_000 } else { 10_000 } + pixels.min(1 << 28) / 1000)
}

/// The threads in one of its calls, and with how many of them hanging there nobody is asked any more.
static LEFT: Road = Road::new();
const HANGING: usize = 4;

/// The words for a picture that it can't make anything of.
pub(super) const DAMAGED: &str = "can't decode the picture data";
/// `kVTVideoDecoderUnsupportedDataFormatErr`: said of a sound picture, too, as are `STALE` and `NO_DECODER`.
const UNSUPPORTED: i32 = -12910;

/// So often whoever waits looks whether its picture is still wanted.
const LOOK: Duration = Duration::from_millis(50);
/// For how long the end of a session is waited for by whoever used it last; then by a thread of its own.
const SOON: Duration = Duration::from_millis(250);

/// Sessions kept for the next picture, at most, and the pixels of a coded picture
/// up to which one is: its buffers are kept with it.
const KEPT: usize = 4;
const SMALL: u64 = 1 << 20;

/// What tests ask for (`fails`) and look at (`Counts`).
static FAILS: AtomicU8 = AtomicU8::new(0);
static MADE: AtomicUsize = AtomicUsize::new(0);
static OPEN: AtomicUsize = AtomicUsize::new(0);
static HELD: AtomicUsize = AtomicUsize::new(0);
static PICTURES: AtomicUsize = AtomicUsize::new(0);
static MAKING: AtomicU64 = AtomicU64::new(0);

/// For tests: how this road has been used by the process so far.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Counts {
    /// Sessions made, those there are now, and the microseconds that making them took.
    pub sessions: usize,
    pub open: usize,
    pub making: u64,
    /// Coded pictures that came back sound, and pictures held now.
    pub pictures: usize,
    pub held: usize,
    /// HEIC pictures, and parts of such, that ImageIO was asked for instead.
    pub by_imageio: usize,
}

pub(super) fn counts() -> Counts {
    let of = |n: &AtomicUsize| n.load(Ordering::Acquire);
    #[cfg(target_os = "macos")]
    let by_imageio = of(&super::apple::ASKED);
    #[cfg(not(target_os = "macos"))]
    let by_imageio = 0;
    Counts { sessions: of(&MADE), open: of(&OPEN), making: MAKING.load(Ordering::Acquire), pictures: of(&PICTURES), held: of(&HELD), by_imageio }
}

/// For tests: 1 as if there were no decoder, 2 as if every picture were damaged, 0 as it
/// is. Forgets who was missing or there, the sessions that are kept, and the threads that were left.
pub(super) fn fails(how: u8) {
    FAILS.store(how, Ordering::Release);
    LEFT.forget();
    #[cfg(target_os = "macos")]
    super::apple::forget();
    MISSING.store(0, Ordering::Release);
    THERE.store(0, Ordering::Release);
    let kept = std::mem::take(&mut *lock(&IDLE));
    drop(kept);
}

/// The depths for which there is no decoder here, or one that didn't answer, found out by a picture: 1 for 8
/// bits, 2 for 10. Nobody asks for them any more.
static MISSING: AtomicU8 = AtomicU8::new(0);
/// Those for which there has been a session: "no decoder" is said of the picture then.
static THERE: AtomicU8 = AtomicU8::new(0);

/// The parameter sets of a picture that nothing is odd about, of 8 bits and of 10 (256 x 256, by x265:
/// `tests/heic_streams/wide.heic`, `wide_deep.heic`).
const KNOWN: [[&[u8]; 3]; 2] = [
    [
        b"\x40\x01\x0c\x01\xff\xff\x04\x08\x00\x00\x03\x00\x9f\xa8\x00\x00\x03\x00\x00\xff\xba\x02\x40",
        b"\x42\x01\x01\x04\x08\x00\x00\x03\x00\x9f\xa8\x00\x00\x03\x00\x00\xff\xa0\x08\x08\x04\x05\x96\xea\x49\x32\xb9\xa0\x20\x00\x00\x03\x00\x20\x00\x00\x03\x00\x21",
        b"\x44\x01\xc1\x71\x8b\x12",
    ],
    [
        b"\x40\x01\x0c\x01\xff\xff\x04\x08\x00\x00\x03\x00\x9d\xa8\x00\x00\x03\x00\x00\xff\xba\x02\x40",
        b"\x42\x01\x01\x04\x08\x00\x00\x03\x00\x9d\xa8\x00\x00\x03\x00\x00\xff\xa0\x08\x08\x04\x04\xd9\x6e\xa4\x93\x2b\x9a\x02\x00\x00\x03\x00\x02\x00\x00\x03\x00\x02\x10",
        b"\x44\x01\xc1\x71\x8b\x12",
    ],
];

fn bit(format: Format) -> u8 {
    if format.bits > 8 { 2 } else { 1 }
}

/// Whether it may be asked for pictures of `format`. (Grey, 4:2:2 and 4:4:4 stay ImageIO's, as they
/// are Windows' codec's there.)
pub(super) fn takes(format: Format) -> bool {
    format.chroma == 1 && matches!(format.bits, 8 | 10) && MISSING.load(Ordering::Acquire) & bit(format) == 0 && LEFT.hanging() < HANGING
}

/// Bytes that decoding pictures of `pixels` pixels takes by `decoders` decoders: those in work and waiting, a
/// few of the session's own, and 8 MB. (Reckoned, not measured.)
pub(super) fn holds(pixels: u64, format: Format, decoders: usize) -> u64 {
    let one = pixels.saturating_mul(3) / 2 * u64::from(bit(format));
    one.saturating_mul((decoders.max(1) * ahead(pixels, format) + 4) as u64) + (8 << 20)
}

/// How many coded pictures of `pixels` pixels one decoder gives in before it waits for the first.
fn ahead(pixels: u64, format: Format) -> usize {
    let one = pixels.saturating_mul(3) / 2 * u64::from(bit(format));
    ((24 << 20) / one.max(1)).clamp(1, 4) as usize
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

fn wrong(what: &str) -> Failed {
    Failed::NotPorted(format!("macOS' HEVC decoder {what}"))
}

/// `status` of a step that is to give 0.
fn check(what: &str, status: i32) -> Result<(), Failed> {
    match status {
        0 => Ok(()),
        // (No word of memory here even where it says so: ImageIO is still to be asked, and
        // knows better.)
        NO_PICTURE => Err(wrong("left a picture out")),
        s => Err(wrong(&format!("{what} (error {s})"))),
    }
}

// ---------------------------------------------------------------------------
// What needs nothing of Apple's
// ---------------------------------------------------------------------------

/// The NAL units of `head` that a format description takes: the three kinds of parameter
/// sets, each of which there must be, and SEI.
fn described(head: &[u8]) -> Option<Vec<&[u8]>> {
    let kind = |n: &[u8]| n[0] >> 1 & 63;
    let mut sets = hevc::parameter_sets(head);
    sets.retain(|n| matches!(kind(n), 32..=34 | 39 | 40));
    (32..=34).all(|k| sets.iter().any(|n| kind(n) == k)).then_some(sets)
}

/// The layout asked for: the one that the stream's samples have already, so that nobody works them over.
/// It goes by what the stream says of its range (nothing means limited, H.265 E.3.1): that is what the decoder
/// knows of, whatever the file's boxes say.
fn layout(format: Format, full_range: Option<bool>) -> u32 {
    u32::from_be_bytes(*match (format.bits > 8, full_range == Some(true)) {
        (false, false) => b"420v",
        (false, true) => b"420f",
        (true, false) => b"x420",
        (true, true) => b"xf20",
    })
}

/// `nals`, each behind its length of 4 bytes.
fn with_lengths(nals: &[&[u8]], mut to: &mut [u8]) {
    for n in nals {
        let (own, rest) = to.split_at_mut(4 + n.len());
        own[..4].copy_from_slice(&(n.len() as u32).to_be_bytes());
        own[4..].copy_from_slice(n);
        to = rest;
    }
}

/// A plane as it lies in memory: `stride` bytes from row to row.
#[derive(Clone, Copy)]
struct Rows<'a>(&'a [u8], usize);

/// Brightness and colours of `w` x `h` pixels, `wide` bytes a sample, as one [`Nv12`],
/// which has one stride for both: where they have two, the colours are copied into `to`.
fn joined<'b>(y: Rows<'b>, uv: Rows<'b>, (w, h): (usize, usize), wide: usize, to: &'b mut Vec<u8>) -> Result<Nv12<'b>, Failed> {
    let (row, pairs, rows) = (w * wide, 2 * w.div_ceil(2) * wide, h.div_ceil(2));
    let there = |p: Rows, row: usize, rows: usize| p.1 >= row && rows > 0 && p.0.len() >= p.1 * (rows - 1) + row;
    if !there(y, row, h) || !there(uv, pairs, rows) || y.1 < pairs {
        return Err(wrong("lays its pictures out in a way this reader does not know"));
    }
    if y.1 == uv.1 {
        return Ok(Nv12 { y: y.0, uv: uv.0, stride: y.1 });
    }
    to.clear();
    to.try_reserve_exact(y.1 * rows).map_err(|_| Failed::Memory)?;
    for from in uv.0.chunks(uv.1).take(rows) {
        to.extend_from_slice(&from[..pairs]);
        to.resize(to.len() + y.1 - pairs, 0);
    }
    Ok(Nv12 { y: y.0, uv: to, stride: y.1 })
}

// ---------------------------------------------------------------------------
// Pictures in work
// ---------------------------------------------------------------------------

/// A decoded picture, or the status it failed with, and its number with its decoder.
type Back = (usize, Result<Image, i32>);

/// What came back for one decoder.
#[derive(Default)]
struct Mail {
    got: Mutex<Vec<Back>>,
    rang: Condvar,
}

/// A picture in work: its number in the process, whose it is, with its number there, if anybody waits
/// for it, and the session that owes it.
struct Flying(usize, Option<(Arc<Mail>, usize)>, #[allow(dead_code)] Due);

static FLYING: Mutex<Vec<Flying>> = Mutex::new(Vec::new());

/// Picture `id` is in work no more; whose it was.
fn landed(id: usize) -> Option<Flying> {
    let mut all = lock(&FLYING);
    let i = all.iter().position(|f| f.0 == id)?;
    Some(all.swap_remove(i))
}

/// Nobody waits for picture `id` any more.
fn unwanted(id: usize) {
    let of = lock(&FLYING).iter_mut().find(|f| f.0 == id).and_then(|f| f.1.take());
    drop(of);
}

/// Picture `.0` is being given to a session: it is in work no more when this goes, but for one that was taken (`.1`). So nobody has to
/// know how far the giving got: it may not have begun, or its thread may come back when all others have gone.
struct Giving(usize, bool);

impl Drop for Giving {
    fn drop(&mut self) {
        if !self.1 {
            landed(self.0);
        }
    }
}

/// How many pictures a session owes, and when it last gave one or was given the first.
struct Owed(Mutex<(usize, Instant)>, Condvar);

/// One of them.
struct Due(Arc<Owed>);

impl Due {
    fn new(to: &Arc<Owed>) -> Due {
        let mut owed = lock(&to.0);
        if owed.0 == 0 {
            owed.1 = Instant::now();
        }
        owed.0 += 1;
        Due(Arc::clone(to))
    }
}

impl Drop for Due {
    fn drop(&mut self) {
        let mut owed = lock(&self.0 .0);
        *owed = (owed.0 - 1, Instant::now());
        self.0 .1.notify_all();
    }
}

impl Owed {
    /// For how long it has said nothing.
    fn silent(&self) -> Duration {
        lock(&self.0).1.elapsed()
    }

    /// Whether it owes nothing any more: waits until it does, or has said nothing for `most`, or that
    /// `in_all` is over.
    fn paid(&self, most: Duration, in_all: bool) -> bool {
        let began = Instant::now();
        let mut owed = lock(&self.0);
        while owed.0 > 0 {
            let left = most.saturating_sub(if in_all { began.elapsed() } else { owed.1.elapsed() });
            if left.is_zero() {
                return false;
            }
            owed = self.1.wait_timeout(owed, left).unwrap_or_else(|p| p.into_inner()).0;
        }
        true
    }
}

/// VideoToolbox gives a picture, on any thread, perhaps before `decode` is back. (It takes no memory: [`Decoder::submit`]
/// has made the room.)
unsafe extern "C" fn told(_: *mut c_void, frame: *mut c_void, status: i32, flags: u32, image: Ref, _: Time, _: Time) {
    // (`_due` last: once the session owes nothing it may be ended.)
    let Some(Flying(_, to, _due)) = landed(frame as usize) else { return };
    let (Some((mail, k)), Ok(calls)) = (to, calls()) else { return };
    let got = match status {
        0 if image.is_null() || flags & DROPPED != 0 => Err(NO_PICTURE),
        0 => {
            HELD.fetch_add(1, Ordering::AcqRel);
            // SAFETY: there while this runs; so it is held for longer.
            Ok(Image(Held(unsafe { (calls.retain)(image) }, calls)))
        }
        s => Err(s),
    };
    lock(&mail.got).push((k, got));
    mail.rang.notify_one();
}

/// An object that is ours, let go at the end.
struct Held(Ref, &'static Calls);

// SAFETY: Core Foundation counts its objects' owners on any thread, and what is held
// here is used by one thread at a time or only read.
unsafe impl Send for Held {}
unsafe impl Sync for Held {}

impl Drop for Held {
    fn drop(&mut self) {
        // SAFETY: made or retained for this, and let go once.
        unsafe { (self.1.release)(self.0) }
    }
}

/// A decoded picture (`CVPixelBuffer`).
struct Image(Held);

impl Drop for Image {
    fn drop(&mut self) {
        HELD.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Image {
    /// Its samples, if it is laid out as `layout` and has `size` pixels at least, to `take`, in place.
    fn show(&self, layout: u32, (w, h): (u32, u32), spare: &mut Vec<u8>, take: &mut dyn FnMut(Coded) -> Result<(), Failed>) -> Result<(), Failed> {
        struct Locked<'a>(&'a Held);
        impl Drop for Locked<'_> {
            fn drop(&mut self) {
                // SAFETY: locked in the same way.
                unsafe { (self.0 .1.unlock)(self.0 .0, ONLY_READ) };
            }
        }
        let (of, c) = (self.0 .0, self.0 .1);
        let (w, h) = (w as usize, h as usize);
        // SAFETY: a pixel buffer that is held; its planes are read while it is locked, and no
        // further than their rows and strides say.
        unsafe {
            if (c.format_of)(of) != layout || (c.planes_of)(of) != 2 {
                return Err(wrong("does not give the layout this reader knows"));
            }
            if (c.width_of)(of) < w || (c.height_of)(of) < h {
                return Err(wrong("gave a picture of another size"));
            }
            check("doesn't let its picture be read", (c.lock)(of, ONLY_READ))?;
            let _locked = Locked(&self.0);
            let plane = |k: usize| {
                let (at, stride, rows) = ((c.plane_of)(of, k), (c.stride_of)(of, k), (c.rows_of)(of, k));
                if at.is_null() || rows == 0 { Rows(&[], 0) } else { Rows(std::slice::from_raw_parts(at, stride * rows), stride) }
            };
            let deep = layout == self::layout(Format { chroma: 1, bits: 10 }, None) || layout == self::layout(Format { chroma: 1, bits: 10 }, Some(true));
            let px = joined(plane(0), plane(1), (w, h), if deep { 2 } else { 1 }, spare)?;
            take(if deep { Coded::P010(px) } else { Coded::Nv12(px) })
        }
    }
}

/// What Apple's functions leave to be let go "later" on this thread goes with this. (The threads
/// here have no such place of their own, and live long.)
struct Pool(&'static Calls, *mut c_void);

impl Pool {
    fn new(calls: &'static Calls) -> Pool {
        // SAFETY: `drop` ends it, on this thread, those begun later having ended before.
        Pool(calls, unsafe { (calls.push)() })
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        // SAFETY: as above.
        unsafe { (self.0.pop)(self.1) }
    }
}

// ---------------------------------------------------------------------------
// Sessions
// ---------------------------------------------------------------------------

/// A session of VideoToolbox's, for one set of parameter sets.
struct Vt {
    /// The session and its pictures' description; never let go when it is `stuck`.
    session: ManuallyDrop<Held>,
    form: ManuallyDrop<Held>,
    calls: &'static Calls,
    head: Vec<u8>,
    layout: u32,
    pixels: u64,
    /// `MISSING`'s.
    bit: u8,
    owed: Arc<Owed>,
    /// One picture is given at a time: nothing says that several threads may.
    giving: Mutex<()>,
    /// It was kept from an earlier picture.
    old: AtomicBool,
    /// Something went wrong in it, or it wasn't waited for: it isn't kept.
    spent: AtomicBool,
    /// It didn't answer.
    stuck: AtomicBool,
}

/// Those that wait for the next picture.
static IDLE: Mutex<Vec<Arc<Vt>>> = Mutex::new(Vec::new());

/// What a call of its gives, that may never come back: no longer waited for than a picture of `pixels` pixels may take, nor
/// when `stop` says so. (After an error `call` may never have begun, or may still run.)
fn called<T: Send + 'static>(calls: &'static Calls, pixels: u64, format: u8, stop: &dyn Fn() -> bool, call: impl FnOnce() -> T + Send + 'static) -> Result<T, Failed> {
    let work = move |_: &Desk<()>| {
        let _pool = Pool::new(calls);
        call()
    };
    match waited::ask(&LEFT, HANGING, patience(pixels), stop, work, &mut |()| Ok::<(), ()>(())) {
        Ok(Ok(got)) => Ok(got),
        Err(Not::Cancelled) => Err(wrong("was told to stop")),
        Err(Not::TooLong) => {
            MISSING.fetch_or(format, Ordering::AcqRel);
            Err(wrong("doesn't answer"))
        }
        Err(Not::TooMany) => Err(wrong("isn't asked, as it hasn't answered before")),
        // (No word of memory: `check`.)
        Err(Not::NoThread) => Err(wrong("has no thread to work on")),
        Ok(Err(())) | Err(Not::Panicked(_)) => Err(wrong("stopped for a reason of its own")),
    }
}

/// A session just made, and its pictures' description. If nobody takes it, as whoever asked has gone, it ends.
struct Started(Option<[Held; 2]>);

impl Drop for Started {
    fn drop(&mut self) {
        // (On the thread that was left for it.)
        self.0.take().map(ended);
    }
}

/// The description of pictures with these parameter `sets`, and a session for them that gives `layout`; None: there
/// is no decoder for such, it is said.
fn begun(calls: &'static Calls, sets: &[&[u8]], layout: u32, format: u8, stop: &dyn Fn() -> bool) -> Result<Option<[Held; 2]>, Failed> {
    // SAFETY: Apple's functions as its headers have them; all that is pointed to is there while they
    // run (what `create` needs is its thread's own), and what they hand over is held.
    unsafe {
        let given = |at: Ref, what: &str| if at.is_null() { Err(wrong(what)) } else { Ok(Held(at, calls)) };
        let (at, long): (Vec<*const u8>, Vec<usize>) = sets.iter().map(|n| (n.as_ptr(), n.len())).unzip();
        let mut form = null();
        check("can't read the parameter sets", (calls.describe)(null(), sets.len(), at.as_ptr(), long.as_ptr(), 4, null(), &mut form))?;
        let form = given(form, "can't read the parameter sets")?;
        let number = given((calls.number)(null(), INT_32, (&raw const layout).cast()), "can't be asked")?;
        let asked = given((calls.dictionary)(null(), calls.pixel_format, &number.0, 1, calls.of_keys, calls.of_values), "can't be asked")?;
        if FAILS.load(Ordering::Acquire) == 1 {
            return Ok(None);
        }
        let create = move || {
            let asked = asked;
            let mut session = null();
            let tell = Tell { call: told, with: null_mut() };
            let status = (calls.create)(null(), form.0, null(), asked.0, &tell, &mut session);
            let made = status == 0 && !session.is_null();
            (status, Started(made.then(|| [form, Held(session, calls)])))
        };
        let (status, mut started) = called(calls, 0, format, stop, create)?;
        if status == NO_DECODER {
            return Ok(None);
        }
        check("doesn't start", status)?;
        started.0.take().map(Some).ok_or_else(|| wrong("doesn't start"))
    }
}

/// End a session that owes nothing, and let it go. (What it still does is waited for first. On a thread of `waited.rs`.)
fn ended([form, session]: [Held; 2]) {
    let c = session.1;
    let _pool = Pool::new(c);
    // SAFETY: ours, and used by nobody any more.
    unsafe {
        (c.wait)(session.0);
        (c.invalidate)(session.0);
    }
    drop((session, form));
}

/// VideoToolbox said that it has no decoder for a picture of `format`: is that so of all of its depth? One that is odd
/// (its level, its size, a damaged stream) mustn't cost all others theirs, so where there has been no
/// session yet one is asked for whose pictures are as plain as can be.
fn look_for_a_decoder(calls: &'static Calls, format: Format, stop: &dyn Fn() -> bool) {
    if THERE.load(Ordering::Acquire) & bit(format) != 0 {
        return;
    }
    match begun(calls, &KNOWN[usize::from(format.bits > 8)], layout(format, None), bit(format), stop) {
        Ok(None) => _ = MISSING.fetch_or(bit(format), Ordering::AcqRel),
        Ok(Some(both)) => {
            THERE.fetch_or(bit(format), Ordering::AcqRel);
            // (Without a thread for it, it is left as it is: here its end would be waited for.)
            let both = ManuallyDrop::new(both);
            waited::last(&LEFT, SOON, patience(0), move || ended(ManuallyDrop::into_inner(both)));
        }
        Err(_) => {}
    }
}

impl Vt {
    fn new(calls: &'static Calls, head: &[u8], size: (u32, u32), format: Format, stop: &dyn Fn() -> bool) -> Result<Vt, Failed> {
        let began = Instant::now();
        let unread = || wrong("can't be given these parameter sets");
        let sets = described(head).ok_or_else(unread)?;
        let sps = sets.iter().find_map(|n| hevc::sps(n)).ok_or_else(unread)?;
        if (sps.chroma_format, sps.bit_depth_luma, sps.bit_depth_chroma) != (u32::from(format.chroma), u32::from(format.bits), u32::from(format.bits)) {
            return Err(wrong("was asked for a picture of another kind"));
        }
        // (A stream that would have next to nothing shown of what it unpacks is damaged.)
        let (pixels, shown) = (u64::from(sps.width) * u64::from(sps.height), u64::from(size.0) * u64::from(size.1));
        if pixels > 4 * shown + (16 << 20) {
            return Err(unread());
        }
        let layout = layout(format, sps.full_range);
        let _pool = Pool::new(calls);
        let Some([form, session]) = begun(calls, &sets, layout, bit(format), stop)? else {
            look_for_a_decoder(calls, format, stop);
            return check("is not there for a picture like this one", NO_DECODER).and(Err(unread()));
        };
        THERE.fetch_or(bit(format), Ordering::AcqRel);
        MADE.fetch_add(1, Ordering::AcqRel);
        OPEN.fetch_add(1, Ordering::AcqRel);
        MAKING.fetch_add(began.elapsed().as_micros() as u64, Ordering::AcqRel);
        Ok(Vt {
            session: ManuallyDrop::new(session),
            form: ManuallyDrop::new(form),
            calls,
            head: head.to_vec(),
            layout,
            pixels,
            bit: bit(format),
            owed: Arc::new(Owed(Mutex::new((0, began)), Condvar::new())),
            giving: Mutex::new(()),
            old: AtomicBool::new(false),
            spent: AtomicBool::new(false),
            stuck: AtomicBool::new(false),
        })
    }

    /// Give it a coded picture, whose number is `id`: 0, or why it doesn't take it. (After an error it may still.)
    fn decode(self: &Arc<Vt>, nals: &[&[u8]], id: usize, stop: &dyn Fn() -> bool) -> Result<i32, Failed> {
        let giving = Giving(id, false);
        let sample = self.sample(nals)?;
        // (One that has it for long goes when its picture isn't wanted, or its time is over.)
        let _one = lock(&self.giving);
        if self.stuck.load(Ordering::Acquire) {
            return Err(wrong("doesn't answer"));
        }
        // (Its thread holds the session: so that isn't ended while the call runs, whoever has gone.)
        let (vt, c) = (Arc::clone(self), self.calls);
        let call = move || {
            let (vt, sample, mut giving) = (vt, sample, giving);
            // SAFETY: Apple's function as its header has it, of a session and a sample that are held; `id` is only a number.
            let status = unsafe { (c.decode)(vt.session.0, sample.0, MAY_COME_LATER, id as *mut c_void, null_mut()) };
            // (If it isn't, nothing comes for it, which nobody else may be there to see.)
            giving.1 = status == 0;
            status
        };
        let got = called(c, self.pixels, self.bit, stop, call);
        if got.is_err() && MISSING.load(Ordering::Acquire) & self.bit != 0 {
            self.stuck.store(true, Ordering::Release);
        }
        got
    }

    /// The coded picture `nals` as it takes it.
    fn sample(&self, nals: &[&[u8]]) -> Result<Held, Failed> {
        let c = self.calls;
        let size: usize = nals.iter().map(|n| n.len() + 4).sum();
        // SAFETY: as in `begun`; the block has `size` bytes in one piece (looked at), its own.
        unsafe {
            let given = |at: Ref| if at.is_null() { Err(wrong("can't be given a picture")) } else { Ok(Held(at, c)) };
            let mut block = null();
            check("can't be given a picture", (c.block)(null(), null_mut(), size, null(), null(), 0, size, MEMORY_NOW, &mut block))?;
            let block = given(block)?;
            let (mut there, mut to) = (0, null_mut());
            check("can't be given a picture", (c.inside)(block.0, 0, &mut there, null_mut(), &mut to))?;
            if to.is_null() || there < size {
                return Err(wrong("was given too small a buffer"));
            }
            with_lengths(nals, std::slice::from_raw_parts_mut(to, size));
            let mut sample = null();
            check("can't be given a picture", (c.sample)(null(), block.0, self.form.0, 1, 0, null(), 1, &size, &mut sample))?;
            given(sample)
        }
    }
}

impl Drop for Vt {
    fn drop(&mut self) {
        // SAFETY: taken once. (Not let go unless `ended` does it: with pictures in work that might never come back.)
        let both = ManuallyDrop::new(unsafe { [ManuallyDrop::take(&mut self.form), ManuallyDrop::take(&mut self.session)] });
        if *self.stuck.get_mut() {
            OPEN.fetch_sub(1, Ordering::AcqRel);
            return;
        }
        // (After a cancel, or a failure, it may still have pictures in work, and nobody is to wait long for them, nor for its
        // end. Without a thread for it, it is left as it is.)
        let (owed, long, bit) = (Arc::clone(&self.owed), patience(self.pixels), self.bit);
        let later = move || {
            if owed.paid(long, false) {
                ended(ManuallyDrop::into_inner(both));
            } else {
                MISSING.fetch_or(bit, Ordering::AcqRel);
            }
            OPEN.fetch_sub(1, Ordering::AcqRel);
        };
        if !waited::last(&LEFT, SOON, 2 * long, later) {
            OPEN.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

/// VideoToolbox for one picture: for all the threads that decode it.
pub struct Session<'a> {
    calls: &'static Calls,
    using: Mutex<Vec<Arc<Vt>>>,
    /// The picture isn't wanted any more; one of its decoders has failed.
    cancel: &'a AtomicI32,
    halted: AtomicBool,
}

impl<'a> Session<'a> {
    pub fn start(cancel: &'a AtomicI32) -> Result<Session<'a>, Failed> {
        let calls = calls().map_err(|what| {
            MISSING.store(!0, Ordering::Release);
            wrong(&format!("can't be asked: this system lacks {what}"))
        })?;
        Ok(Session { calls, using: Mutex::default(), cancel, halted: AtomicBool::new(false) })
    }

    /// Whoever waits is to stop.
    pub fn halt(&self) {
        self.halted.store(true, Ordering::Release);
    }

    pub fn decoder(&self, size: (u32, u32), format: Format) -> Decoder<'_> {
        let most = ahead(u64::from(size.0) * u64::from(size.1), format);
        Decoder { session: self, vt: None, size, format, most, mail: Arc::default(), given: 0, flying: Vec::new(), chroma: Vec::new() }
    }

    /// The session for pictures with the parameter sets `head`: this picture's, one that was
    /// kept, or a new one. (Whoever needs it meanwhile waits here.)
    fn of(&self, head: &[u8], size: (u32, u32), format: Format) -> Result<Arc<Vt>, Failed> {
        let mut using = lock(&self.using);
        if let Some(vt) = using.iter().find(|vt| vt.head == head) {
            return Ok(Arc::clone(vt));
        }
        let kept = {
            let mut idle = lock(&IDLE);
            idle.iter().rposition(|vt| vt.head == head).map(|i| idle.remove(i))
        };
        let vt = match kept {
            Some(vt) => vt,
            // (Another thread of this picture's has waited for it in vain.)
            None if MISSING.load(Ordering::Acquire) & bit(format) != 0 => return Err(wrong("doesn't answer, or is missing")),
            None => Arc::new(Vt::new(self.calls, head, size, format, &|| self.over())?),
        };
        // (A file may have parameter sets of its own for each tile.)
        if using.len() >= 8 {
            using.remove(0);
        }
        using.push(Arc::clone(&vt));
        Ok(vt)
    }

    /// Whether whoever waits is to stop.
    fn over(&self) -> bool {
        self.halted.load(Ordering::Acquire) || self.cancel.load(Ordering::Acquire) != 0
    }

    /// `vt` is of no more use.
    fn leave(&self, vt: &Arc<Vt>) {
        vt.spent.store(true, Ordering::Release);
        lock(&self.using).retain(|other| !Arc::ptr_eq(vt, other));
    }
}

impl Drop for Session<'_> {
    fn drop(&mut self) {
        for vt in std::mem::take(&mut *lock(&self.using)) {
            if vt.spent.load(Ordering::Acquire) || vt.pixels > SMALL {
                continue;
            }
            vt.old.store(true, Ordering::Release);
            let mut idle = lock(&IDLE);
            idle.push(vt);
            let one = (idle.len() > KEPT).then(|| idle.remove(0));
            drop(idle);
            drop(one);
        }
    }
}

/// One thread's way to a session.
pub struct Decoder<'a> {
    session: &'a Session<'a>,
    vt: Option<Arc<Vt>>,
    size: (u32, u32),
    format: Format,
    /// It has at most so many pictures in work.
    most: usize,
    mail: Arc<Mail>,
    /// Pictures given to it so far.
    given: usize,
    /// Those that haven't been handed out: their numbers in the process and here, and in whose work.
    flying: Vec<(usize, usize, Arc<Vt>)>,
    /// `joined`'s.
    chroma: Vec<u8>,
}

impl Decoder<'_> {
    /// As `mf::Decoder::give`: `take` gets those that are ready.
    pub fn give(&mut self, head: &[u8], nals: &[&[u8]], take: &mut Take) -> Result<(), Failed> {
        let _pool = Pool::new(self.session.calls);
        let k = self.given;
        self.given += 1;
        self.submit(head, nals, k)?;
        let full = self.flying.len() >= self.most;
        self.hand_out(full, take)
    }

    /// No more pictures come: hand out those still in work.
    pub fn finish(&mut self, take: &mut Take) -> Result<(), Failed> {
        let _pool = Pool::new(self.session.calls);
        while !self.flying.is_empty() {
            self.hand_out(true, take)?;
        }
        Ok(())
    }

    fn submit(&mut self, head: &[u8], nals: &[&[u8]], k: usize) -> Result<(), Failed> {
        static IDS: AtomicUsize = AtomicUsize::new(1);
        for again in [false, true] {
            let vt = match &self.vt {
                Some(vt) if vt.head == head => Arc::clone(vt),
                _ => self.session.of(head, self.size, self.format)?,
            };
            self.vt = Some(Arc::clone(&vt));
            let id = IDS.fetch_add(1, Ordering::Relaxed);
            // Room first for all that `told` puts somewhere.
            self.flying.try_reserve(1).map_err(|_| Failed::Memory)?;
            lock(&self.mail.got).try_reserve(self.flying.len() + 1).map_err(|_| Failed::Memory)?;
            {
                let mut all = lock(&FLYING);
                all.try_reserve(1).map_err(|_| Failed::Memory)?;
                all.push(Flying(id, Some((Arc::clone(&self.mail), k)), Due::new(&vt.owed)));
            }
            self.flying.push((id, k, Arc::clone(&vt)));
            let status = vt.decode(nals, id, &|| self.session.over());
            if matches!(status, Ok(0)) {
                return Ok(());
            }
            // Nothing comes for it, says Apple; and if something did, it is passed over. (Of a call that still
            // runs it may: the session owes it, until that call is back.)
            self.flying.pop();
            unwanted(id);
            lock(&self.mail.got).retain(|b| b.0 != k);
            self.session.leave(&vt);
            self.vt = None;
            let status = status?;
            if again || !vt.old.load(Ordering::Acquire) || !STALE.contains(&status) {
                return check("doesn't take the picture data", status);
            }
            // (The others that were kept will be no better.)
            let kept = std::mem::take(&mut *lock(&IDLE));
            drop(kept);
        }
        Ok(())
    }

    /// The pictures that are back to `take`, waiting for one if `wait`.
    fn hand_out(&mut self, mut wait: bool, take: &mut Take) -> Result<(), Failed> {
        while let Some((k, got)) = self.next(wait)? {
            wait = false;
            let Some(at) = self.flying.iter().position(|f| f.1 == k) else { continue };
            let vt = self.flying.remove(at).2;
            let got = if FAILS.load(Ordering::Acquire) == 2 { Err(-12909) } else { got };
            let image = match got {
                Ok(image) => image,
                Err(status) => {
                    vt.spent.store(true, Ordering::Release);
                    // (`heif::after` goes by these words.)
                    let sound = matches!(status, NO_PICTURE | UNSUPPORTED | NO_DECODER) || STALE.contains(&status);
                    return check(if sound { "failed on a picture" } else { DAMAGED }, status);
                }
            };
            image.show(vt.layout, self.size, &mut self.chroma, &mut |px| take(k, px))?;
            PICTURES.fetch_add(1, Ordering::AcqRel);
        }
        Ok(())
    }

    fn next(&self, wait: bool) -> Result<Option<Back>, Failed> {
        let mut got = lock(&self.mail.got);
        while got.is_empty() && wait {
            if self.session.over() {
                return Err(wrong("was told to stop"));
            }
            // (Of the time since it last gave anybody a picture: many wait for one session.)
            let silent = self.flying.iter().map(|f| f.2.owed.silent()).min().unwrap_or_default();
            let long = patience(u64::from(self.size.0) * u64::from(self.size.1));
            if silent >= long {
                MISSING.fetch_or(bit(self.format), Ordering::AcqRel);
                for (_, _, vt) in &self.flying {
                    vt.stuck.store(true, Ordering::Release);
                    self.session.leave(vt);
                }
                return Err(wrong("doesn't answer"));
            }
            got = self.mail.rang.wait_timeout(got, LOOK.min(long - silent)).unwrap_or_else(|p| p.into_inner()).0;
        }
        Ok((!got.is_empty()).then(|| got.remove(0)))
    }
}

impl Drop for Decoder<'_> {
    fn drop(&mut self) {
        // (A cancel, or a failure: whoever is still in work comes back to nobody. The session
        // has them to end first, so the next picture had better have another.)
        for (id, _, vt) in self.flying.drain(..) {
            vt.spent.store(true, Ordering::Release);
            unwanted(id);
        }
    }
}
