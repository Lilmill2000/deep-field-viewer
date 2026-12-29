//! JPEG XL, read with libjxl (PHASE5_DESIGN 4.4, P5-4), as Python reads it
//! (`_codec_jxl`, formats.py:536-566, through imagecodecs' libjxl of the same
//! version): every kind of file, lossless and lossy.
//!
//! The header, the size and the colours are read at open; the pixels are
//! decoded at load, straight into the frame. libjxl gives them in runs of one
//! row from the decode pool's threads ([`Canvas`]): 8-bit colour is copied,
//! everything else (grey, transparency, other sample types) brought to 8-bit
//! RGB on the way by `formats.to_rgb8`'s rules (`rare/tone.rs`), so no second
//! picture is held. The bands are marked as their last pixel lands.
//!
//! Colours: a lossy file is kept in the format's own colour space (XYB), and
//! libjxl gives it in any other: sRGB is asked for, whatever the file was made
//! from. A lossless one keeps its numbers: linear light goes through the
//! display curve, any other colours but sRGB keep their ICC profile. HDR (PQ,
//! HLG) comes in its own numbers either way, 16 bits of them, and goes through
//! the one tone curve (`colour::nclx::Light`; PHASE6_DESIGN 5.1, F23). So do
//! the colours of a lossy file that are multiplied by their opacity, unless they
//! are sRGB's: libjxl divides them last, which is right in their own numbers only.
//!
//! The first frame of an animation is shown; all of them are `frames.rs`'s.
//! libjxl turns the picture upright.

pub(crate) mod frames;
mod rich;
pub(crate) mod rows;

use std::cell::Cell;
use std::collections::VecDeque;
use std::ffi::{c_int, c_void};
use std::mem::{size_of, zeroed};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::budget::{or_with_fewer, Budget};
use crate::clib::jxl::{self as lib, *};
use crate::colour::nclx::{self, Curve, Light};
use crate::error::{Error, ErrorKind};
use crate::mapped::Mapped;
use crate::messages;
use crate::rare::tone::{self, Array, Tone, Values};
use crate::rich::Got;
use crate::small::{fits_room, slurp, Refused};
use crate::store::{holding, Header, Opaque, Plan, RowsDone, Whole};
use crate::{BAND, PAGE, RAM_SHARE};

pub(crate) mod samples;

/// How messages name the file.
const NAME: &str = "JPEG XL";

/// `_plan_array` for a JPEG XL file: the header here, the pixels at load.
pub(crate) fn plan(mut header: Header, budget: Budget) -> Result<(Header, Plan), Error> {
    let refused = |r: Refused| match r {
        Refused::Error(e) => e,
        Refused::Said(why) => unreadable(&why),
        Refused::Unidentified => Error::internal("unidentified"),
    };
    let data = slurp(&header.file, budget, NAME, true).map_err(refused)?;
    let (head, frames) = frames::counted(&data, budget, 2)?;
    header.moves = frames > 1;
    // The frame is all that this reader holds itself: libjxl's own memory is
    // counted while it works (`Memory`).
    if let Err(r) = fits_room(head.width as usize, head.height as usize, 3, budget, NAME) {
        // (One that can't come by its rows takes far more than the frame.)
        return Err(if rows::ByRows::never(&Arc::new(data), &head, budget.ram) { head.unpacked(budget.ram).final_() } else { refused(r) });
    }
    // (It may, for one with loss: 4 bytes a pixel, most of them for what lies along the
    // edges of its groups. Where they don't fit beside the picture it comes by its rows,
    // whose groups hold those of two rows of them alone.)
    let whole = head.width as u64 * head.height as u64 * 7;
    if holding() && whole as f64 > budget.ram as f64 * RAM_SHARE {
        // (No room on the disk for that: whole it may do.)
        if let Ok(Some(planned)) = crate::big::plan(&header.path, header.kind, budget, true) {
            return Ok(planned);
        }
    }
    header.width = head.width;
    header.height = head.height;
    header.bits = head.shown_bits;
    header.grey = head.grey;
    header.alpha = head.alpha;
    header.icc = head.icc.as_deref().map(crate::room::profile);
    header.ppi = None;
    header.band_h = BAND;
    header.how = "JPEG XL via imagecodecs".to_string();
    header.more = rich::more(&head);
    let opaque = header.opaque.clone();
    Ok((header, Plan::Whole { decode: Box::new(JxlWhole { data, head, ram: budget.ram, opaque }), scratch: 0 }))
}

/// Whether the file is an animation.
pub(crate) fn animated(data: &[u8]) -> bool {
    let read = |memory: &Arc<Memory>| {
        let dec = Decoder::new(data, DEC_BASIC_INFO, memory.clone(), None)?;
        dec.expect(DEC_BASIC_INFO)?;
        Ok(dec.basic_info()?.have_animation != 0)
    };
    with_memory(64 << 20, read).unwrap_or(false)
}

/// Python's answer for a file libjxl does not read (`_unreadable`).
fn unreadable(why: &str) -> Error {
    Error::unreadable(messages::unreadable_kind(Some(NAME)), [format!("imagecodecs: {why}")]).final_()
}

// ---- the header ----------------------------------------------------------------------------

/// The samples asked of libjxl: imagecodecs' choice for the file's own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sample {
    U8,
    U16,
    F16,
    F32,
}

impl Sample {
    fn of(exponent: u32, bits: u32) -> Sample {
        match (exponent, bits) {
            (0, 0..=8) => Sample::U8,
            (0, 9..=16) => Sample::U16,
            (1.., 16) => Sample::F16,
            _ => Sample::F32,
        }
    }

    /// libjxl's number for it.
    fn data_type(self) -> c_int {
        match self {
            Sample::U8 => TYPE_UINT8,
            Sample::U16 => TYPE_UINT16,
            Sample::F16 => TYPE_FLOAT16,
            Sample::F32 => TYPE_FLOAT,
        }
    }
}

/// What the file says about its picture.
#[derive(Clone, Debug)]
struct Head {
    /// Upright, as libjxl gives it.
    width: u32,
    height: u32,
    grey: bool,
    alpha: bool,
    sample: Sample,
    /// Bits a whole number uses (1 to 16).
    depth: u32,
    /// The file's samples are whole numbers.
    whole: bool,
    /// The colours to ask for: of a lossy picture, unless it is sRGB's.
    ask: Option<ColorEncoding>,
    /// The samples are to fill their type, whatever the file says of their bits.
    filled: bool,
    /// HDR, or a lossy file's colours divided by their opacity in their own numbers: 16 bits,
    /// what red, green, blue and white are, and the curve. They become sRGB's here.
    own: Option<(nclx::Corners, Curve)>,
    /// Light of other primaries than sRGB's (F32 samples): what brings it to them.
    across: Option<[[f32; 3]; 3]>,
    /// Bits of the file's samples, as the status line shows them.
    shown_bits: u8,
    /// The pixels count light.
    linear: bool,
    icc: Option<Vec<u8>>,
    /// It is an animation, and how that goes (`BasicInfo::animation`).
    moves: bool,
    animation: [u32; 4],
}

impl Head {
    fn read(data: &[u8], memory: &Arc<Memory>) -> Result<Head, Failed> {
        let dec = Decoder::new(data, DEC_BASIC_INFO | DEC_COLOR_ENCODING, memory.clone(), None)?;
        dec.expect(DEC_BASIC_INFO)?;
        let info = dec.basic_info()?;
        dec.expect(DEC_COLOR_ENCODING)?;
        let grey = info.num_color_channels == 1;
        let color = dec.color();
        let srgb = color.as_ref().is_some_and(|c| {
            c.transfer_function == TRANSFER_SRGB && (grey || (c.primaries == PRIMARIES_SRGB && c.white_point == WHITE_D65))
        });
        let xyb = info.uses_original_profile == 0;
        let light = color.is_some_and(|c| c.transfer_function == TRANSFER_LINEAR);
        // (Light that was multiplied by the opacity has to be divided by it as light, and
        // libjxl divides last: so it gives light then, and the curve is put on here.)
        let multiplied = info.alpha_premultiplied != 0;
        let linear = light && (!xyb || multiplied);
        // (And colours of another curve or other primaries in those, not in sRGB's.)
        let own = color.filter(|c| matches!(c.transfer_function, TRANSFER_PQ | TRANSFER_HLG) || xyb && multiplied && !srgb && !light);
        let own = own.and_then(|c| Some((corners(&c), curve(&c)?)));
        let icc = if own.is_some() || xyb || srgb || linear { None } else { dec.icc() };
        let icc = icc.filter(|icc| icc.get(16..20) == Some(if grey { b"GRAY" } else { b"RGB " }));
        // (Light of 8 bits has too few dark levels: a lossy file has more.)
        let bits = if linear && xyb { info.bits_per_sample.max(16) } else { info.bits_per_sample };
        let sample = Sample::of(info.exponent_bits_per_sample, bits);
        let shown_bits = shown_bits(sample, bits, linear);
        let (sample, bits) = if own.is_some() { (Sample::U16, 16) } else { (sample, bits) };
        // (Of a lossy file libjxl gives light in sRGB's primaries.)
        let across = color.filter(|_| linear && !xyb && !grey).and_then(|c| nclx::to_srgb(corners(&c)));
        Ok(Head {
            width: info.xsize,
            height: info.ysize,
            grey,
            alpha: info.alpha_bits > 0,
            sample: if across.is_some() { Sample::F32 } else { sample },
            depth: bits,
            whole: info.exponent_bits_per_sample == 0,
            ask: if !xyb || srgb { None } else if own.is_some() { color } else { Some(srgb_encoding(grey, linear)) },
            filled: own.is_some() || xyb && linear,
            own,
            across,
            shown_bits,
            linear,
            icc,
            moves: info.have_animation != 0,
            animation: info.animation,
        })
    }

    /// What a very large picture that can't come by its rows (`rows.rs`) takes, the frame too:
    /// libjxl holds each of its samples as 4 bytes, and once more as it puts them together.
    /// (Measured at 80 megapixels: 19 bytes a pixel in three channels, 33 in four.)
    fn unpacked_takes(&self) -> u64 {
        let channels = if self.grey { 1 } else { 3 } + self.alpha as u64;
        (u64::from(self.width) * u64::from(self.height)).saturating_mul(channels * 7 + 3)
    }

    /// The refusal that says so.
    fn unpacked(&self, spare: u64) -> Error {
        Error::too_big(messages::unpacked_whole(self.width.into(), self.height.into(), self.unpacked_takes() as f64, spare as f64))
    }

    /// `to_rgb8`'s settings. The alpha is divided out by libjxl where the
    /// colours come multiplied by it.
    fn tone(&self) -> Tone {
        Tone { depth: Some(self.depth), linear: Some(self.linear), ..Tone::default() }
    }
}

/// Bits a sample, as the status line shows them.
fn shown_bits(sample: Sample, depth: u32, linear: bool) -> u8 {
    let values = match sample {
        Sample::U8 => Values::U8(Vec::new()),
        Sample::U16 => Values::U16(Vec::new()),
        Sample::F16 => Values::F16(Vec::new()),
        Sample::F32 => Values::F32(Vec::new()),
    };
    tone::bits_of(&Array { width: 0, height: 0, channels: 1, values }, Tone { depth: Some(depth), linear: Some(linear), ..Tone::default() })
}

/// sRGB, or its light.
fn srgb_encoding(grey: bool, light: bool) -> ColorEncoding {
    // SAFETY: plain numbers, which the call sets.
    let mut srgb = unsafe {
        let mut srgb: ColorEncoding = zeroed();
        JxlColorEncodingSetToSRGB(&mut srgb, grey as c_int);
        srgb
    };
    if light {
        srgb.transfer_function = TRANSFER_LINEAR;
    }
    srgb
}

/// Where a file's red, green, blue and white lie. (libjxl fills the numbers in,
/// also of those that have a name; a grey picture has a white alone.)
fn corners(c: &ColorEncoding) -> nclx::Corners {
    let [white, red, green, blue] = [c.white_point_xy, c.primaries_red_xy, c.primaries_green_xy, c.primaries_blue_xy].map(|[x, y]| (x, y));
    if c.color_space == SPACE_GRAY { nclx::SRGB_CORNERS } else { [red, green, blue, white] }
}

/// A file's curve; None: libjxl knows none.
fn curve(c: &ColorEncoding) -> Option<Curve> {
    match c.transfer_function {
        TRANSFER_GAMMA if c.gamma > 0.0 => Some(Curve::Power(1.0 / c.gamma)),
        // (libjxl's white is 1 here, not the cinema's 48 of 52.37 nits.)
        TRANSFER_DCI => Some(Curve::Power(2.6)),
        TRANSFER_709 | TRANSFER_LINEAR | TRANSFER_SRGB | TRANSFER_PQ | TRANSFER_HLG => Some(Curve::Named(c.transfer_function as u16)),
        _ => None,
    }
}

// ---- the decoder ---------------------------------------------------------------------------

/// Why libjxl gave no picture.
enum Failed {
    /// Its words, as imagecodecs puts them.
    Said(String),
    Memory,
}

impl Failed {
    fn error(self) -> Error {
        match self {
            Failed::Said(why) => unreadable(&why),
            Failed::Memory => Error::memory(messages::NO_MEMORY_TO_READ),
        }
    }
}

/// `work` with libjxl held to `left` bytes. libjxl calls a file damaged when
/// it is memory that it lacks; here that is a memory error.
fn with_memory<T>(left: usize, work: impl FnOnce(&Arc<Memory>) -> Result<T, Failed>) -> Result<T, Error> {
    judged(&Arc::new(Memory::new(left)), work)
}

/// `with_memory` with one that stays.
fn judged<T>(memory: &Arc<Memory>, work: impl FnOnce(&Arc<Memory>) -> Result<T, Failed>) -> Result<T, Error> {
    // SAFETY: reads a counter.
    let thrown = || unsafe { dfv_jxl_caught() };
    let before = thrown();
    // (What libjxl throws is std::bad_alloc.)
    work(memory).map_err(|f| if memory.refused() || thrown() != before { Failed::Memory.error() } else { f.error() })
}

/// imagecodecs' words for a call that did not go well.
fn returned(call: &str, status: c_int) -> Failed {
    let status = match status {
        DEC_SUCCESS => "JXL_DEC_SUCCESS",
        DEC_ERROR => "JXL_DEC_ERROR",
        DEC_NEED_MORE_INPUT => "JXL_DEC_NEED_MORE_INPUT",
        _ => return Failed::Said(format!("{call} returned status {status}")),
    };
    Failed::Said(format!("{call} returned {status}"))
}

/// libjxl's decoder over a whole file, let go with it. What it was given (the
/// file, the runner, a canvas) must live as long as it is used.
struct Decoder<'a> {
    dec: Held,
    _given: std::marker::PhantomData<&'a [u8]>,
}

/// The decoder itself, with the memory it takes from. Letting it go uses
/// nothing else it was given: libjxl then only gives its buffers back, and
/// calls `canvas_destroy`, which does nothing.
struct Held {
    dec: *mut c_void,
    _memory: Arc<Memory>,
}

// SAFETY: a libjxl decoder may be used on any thread, one at a time.
unsafe impl Send for Held {}

impl Drop for Held {
    fn drop(&mut self) {
        // SAFETY: made by JxlDecoderCreate, and nothing uses it any more.
        unsafe { JxlDecoderDestroy(self.dec) }
    }
}

impl<'a> Decoder<'a> {
    /// The input is not closed: a file that ends too soon asks for more, and
    /// is refused in Python's words.
    fn new(data: &'a [u8], events: c_int, memory: Arc<Memory>, runner: Option<&'a Runner>) -> Result<Decoder<'a>, Failed> {
        let ok = |status: c_int, call: &str| if status == DEC_SUCCESS { Ok(()) } else { Err(returned(call, status)) };
        // SAFETY: libjxl's calls before the first event, in decode.h's order;
        // `data` and `runner` live as long as the decoder ('a), and it holds
        // `memory`. libjxl copies the manager.
        unsafe {
            let dec = JxlDecoderCreate(&memory.manager());
            if dec.is_null() {
                return Err(Failed::Memory);
            }
            let this = Decoder { dec: Held { dec, _memory: memory }, _given: std::marker::PhantomData };
            if let Some(runner) = runner {
                ok(JxlDecoderSetParallelRunner(dec, runner), "JxlDecoderSetParallelRunner")?;
            }
            ok(JxlDecoderSetUnpremultiplyAlpha(dec, 1), "JxlDecoderSetUnpremultiplyAlpha")?;
            ok(JxlDecoderSubscribeEvents(dec, events), "JxlDecoderSubscribeEvents")?;
            ok(JxlDecoderSetInput(dec, data.as_ptr(), data.len()), "JxlDecoderSetInput")?;
            Ok(this)
        }
    }

    /// Lets the decoder go on a pool thread, when one is free: giving 90 MB
    /// back to Windows takes 6 of the 34 ms an 18 MP picture takes.
    fn let_go(self, workers: usize) {
        let lease = (workers > 1).then(|| dfv_core::api::pool_for(1)).filter(|l| l.free() > 0);
        if let Some(lease) = lease {
            let held = self.dec;
            dfv_core::api::pool().spawn(move || {
                drop(held);
                drop(lease);
            });
        }
    }

    /// Goes on until `event`: any other answer is an error.
    fn expect(&self, event: c_int) -> Result<(), Failed> {
        match self.go_on() {
            got if got == event => Ok(()),
            got => Err(returned("JxlDecoderProcessInput", got)),
        }
    }

    /// What comes next.
    fn go_on(&self) -> c_int {
        // SAFETY: a live decoder with its input set.
        unsafe { JxlDecoderProcessInput(self.dec.dec) }
    }

    /// At DEC_FRAME: how long the frame is shown.
    fn ticks(&self) -> Result<u32, Failed> {
        // SAFETY: plain numbers, for which zeros will do; a live decoder.
        unsafe {
            let mut frame: FrameHeader = zeroed();
            match JxlDecoderGetFrameHeader(self.dec.dec, &mut frame) {
                DEC_SUCCESS => Ok(frame.duration),
                got => Err(returned("JxlDecoderGetFrameHeader", got)),
            }
        }
    }

    /// From the start to the pictures: they are to come as `head` says.
    fn begin(&self, head: &Head) -> Result<(), Failed> {
        self.expect(DEC_BASIC_INFO)?;
        let info = self.basic_info()?;
        if (info.xsize, info.ysize) != (head.width, head.height) {
            return Err(Failed::Said("the file has changed since it was opened".to_string()));
        }
        self.colours(head)
    }

    /// `begin` from the size on.
    fn colours(&self, head: &Head) -> Result<(), Failed> {
        self.expect(DEC_COLOR_ENCODING)?;
        if let Some(ask) = &head.ask {
            // SAFETY: a live decoder. A libjxl that won't gives the colours the
            // file describes, as in Python.
            unsafe { JxlDecoderSetPreferredColorProfile(self.dec.dec, ask) };
        }
        Ok(())
    }

    /// The next picture to `taker`.
    ///
    /// # Safety
    /// As `JxlWhole::decode`.
    unsafe fn image(&self, head: &Head, taker: &Taker) -> Result<(), Failed> {
        // SAFETY: the caller's word.
        unsafe { self.to(head, taker)? };
        self.expect(DEC_FULL_IMAGE)
    }

    /// Up to the next picture, which is to go to `taker`.
    ///
    /// # Safety
    /// As `JxlWhole::decode`.
    unsafe fn to(&self, head: &Head, taker: &Taker) -> Result<(), Failed> {
        self.expect(DEC_NEED_IMAGE_OUT_BUFFER)?;
        let format = lib::PixelFormat { num_channels: taker.channels as u32, data_type: taker.sample.data_type(), endianness: 0, align: 0 };
        // SAFETY: a live decoder; what the taker uses outlives the call, and its
        // callbacks are safe on any thread (the caller's word).
        unsafe {
            let status = JxlDecoderSetMultithreadedImageOutCallback(self.dec.dec, &format, canvas_init, taker.run, canvas_destroy, taker.user);
            if status != DEC_SUCCESS {
                return Err(returned("JxlDecoderSetMultithreadedImageOutCallback", status));
            }
            if matches!(taker.sample, Sample::U8 | Sample::U16) {
                // (`Head::read` asks for more bits than the file says it has of a lossy one's light, and of `Head::own`.)
                let kind = if head.filled { BIT_DEPTH_FROM_PIXEL_FORMAT } else { BIT_DEPTH_FROM_CODESTREAM };
                let depth = lib::BitDepth { kind, bits_per_sample: 0, exponent_bits_per_sample: 0 };
                let status = JxlDecoderSetImageOutBitDepth(self.dec.dec, &depth);
                if status != DEC_SUCCESS {
                    return Err(returned("JxlDecoderSetImageOutBitDepth", status));
                }
            }
        }
        Ok(())
    }

    fn basic_info(&self) -> Result<BasicInfo, Failed> {
        // SAFETY: plain numbers, for which zeros will do; a live decoder.
        unsafe {
            let mut info: BasicInfo = zeroed();
            match JxlDecoderGetBasicInfo(self.dec.dec, &mut info) {
                DEC_SUCCESS => Ok(info),
                got => Err(returned("JxlDecoderGetBasicInfo", got)),
            }
        }
    }

    /// The file's colours, unless it has them as an ICC profile.
    fn color(&self) -> Option<ColorEncoding> {
        // SAFETY: as `basic_info`.
        unsafe {
            let mut color: ColorEncoding = zeroed();
            (JxlDecoderGetColorAsEncodedProfile(self.dec.dec, PROFILE_ORIGINAL, &mut color) == DEC_SUCCESS).then_some(color)
        }
    }

    /// The file's colours as an ICC profile: its own, or one libjxl writes.
    fn icc(&self) -> Option<Vec<u8>> {
        let mut size = 0;
        // SAFETY: a live decoder; the buffer has the size it said.
        unsafe {
            if JxlDecoderGetICCProfileSize(self.dec.dec, PROFILE_ORIGINAL, &mut size) != DEC_SUCCESS {
                return None;
            }
            let mut icc = crate::room::or_left_out(crate::room::filled::<u8>(size))?;
            (JxlDecoderGetColorAsICCProfile(self.dec.dec, PROFILE_ORIGINAL, icc.as_mut_ptr(), size) == DEC_SUCCESS).then_some(icc)
        }
    }
}

// ---- its memory ----------------------------------------------------------------------------

/// What libjxl may take for its buffers: `left`, and never the last of what
/// the system has ([`SPARE`]). Over it an allocation fails, libjxl gives up, and
/// the picture is refused for want of memory rather than the PC brought to its
/// knees. (libjxl itself does not say that memory was what it lacked, its
/// encoder neither: `refused`.)
///
/// A large buffer that libjxl gives back is kept for the next of its size,
/// until the picture is done. It asks for the same few sizes over and over,
/// on every thread, and fresh memory comes from Windows page by page, each
/// cleared first: with 28 threads the kernel had a third of an export's CPU
/// time.
pub(crate) struct Memory {
    left: AtomicUsize,
    refused: AtomicBool,
    /// It was refused for what it was to have at the most, not for what there is.
    capped: AtomicBool,
    /// There was no room when it was made.
    none: bool,
    kept: Mutex<Kept>,
}

/// The buffers given back, the oldest first.
#[derive(Default)]
struct Kept {
    blocks: VecDeque<Block>,
    bytes: usize,
}

/// A buffer given back: where it starts, and its size with [`SIZE_ROOM`].
struct Block(*mut u8, usize);

// SAFETY: memory that nobody uses, freed or handed out once by whoever takes
// it off the list.
unsafe impl Send for Block {}

/// libjxl's C++ side is no better at the last byte than Rust: a throw takes
/// memory itself, and a stack that can't grow ends the program (jxl_shim.cc).
/// So so much is always left, for that and for the rest of the program.
const SPARE: usize = 64 << 20;
/// How much libjxl takes, on all threads and for all pictures together, before
/// it is looked at again.
const LOOK_EVERY: usize = 4 << 20;

/// Whether libjxl may take `size` more bytes. (`operator new` asks too, and
/// libwebp and libaom: `third_party/shim/mem.h`.)
pub(crate) extern "C" fn has_room(size: usize) -> bool {
    static TAKEN: AtomicUsize = AtomicUsize::new(0);
    let before = TAKEN.fetch_add(size, Ordering::Relaxed);
    let has = before / LOOK_EVERY == before.wrapping_add(size) / LOOK_EVERY || crate::sys::room_for(size, SPARE);
    if !has {
        // (Not taken: whoever asks next has it looked at again.)
        TAKEN.fetch_sub(size, Ordering::Relaxed);
    }
    has
}

/// Whether `size` bytes can be taken now and [`SPARE`] be left.
pub(crate) fn leaves_room(size: usize) -> bool {
    crate::sys::room_for(size, SPARE)
}

/// To be called on every thread before libjxl works on it.
fn ready() {
    thread_local!(static READY: Cell<bool> = const { Cell::new(false) });
    if !READY.replace(true) {
        // SAFETY: needs 128 KB of the thread's stack, of 2 MB.
        unsafe { dfv_jxl_ready() }
    }
}

/// Each allocation has its size before it, in as many bytes as keep it aligned.
const SIZE_ROOM: usize = 16;
/// From this size on a buffer is kept (the heap itself is quick below it).
const KEPT_FROM: usize = 32 << 10;
/// And so many bytes in all. photo.jpg's export (18 MP), lossy and lossless:
/// 591 and 416 ms with none kept, 503 and 354 with this, 505 and 313 with
/// all; it holds 57 MB more at its peak than with none, against 240.
const MOST_KEPT: usize = 128 << 20;

fn layout(size: usize) -> std::alloc::Layout {
    // SAFETY: a power of two, and only sizes that `Memory::take` checked.
    unsafe { std::alloc::Layout::from_size_align_unchecked(size, SIZE_ROOM) }
}

impl Memory {
    /// With `left` bytes to give, as far as the system has them. To be made
    /// on the thread that libjxl is called on.
    pub(crate) fn new(left: usize) -> Memory {
        // SAFETY: only sets whom to ask.
        unsafe { dfv_jxl_set_room(has_room) };
        let none = !crate::sys::room_for(0, SPARE);
        let left = if none { 0 } else { left };
        ready();
        Memory { left: AtomicUsize::new(left), refused: AtomicBool::new(false), capped: AtomicBool::new(false), none, kept: Mutex::default() }
    }

    /// Whether an allocation failed.
    pub(crate) fn refused(&self) -> bool {
        self.refused.load(Ordering::Relaxed)
    }

    /// Whether it is this one's cap that work ended at, and more memory would be no help.
    fn capped(&self) -> bool {
        !self.none && self.capped.load(Ordering::Relaxed)
    }

    /// It must outlive what it is handed to.
    pub(crate) fn manager(&self) -> MemoryManager {
        MemoryManager { user: self as *const Memory as *mut c_void, alloc: jxl_alloc, free: jxl_free }
    }

    fn kept(&self) -> std::sync::MutexGuard<'_, Kept> {
        self.kept.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `size` bytes (with [`SIZE_ROOM`]): a kept buffer, or fresh memory.
    fn take(&self, size: usize) -> Option<Block> {
        std::alloc::Layout::from_size_align(size, SIZE_ROOM).ok()?;
        if size >= KEPT_FROM {
            let mut kept = self.kept();
            // (The last one given back is likeliest still in the CPU's cache.)
            if let Some(i) = kept.blocks.iter().rposition(|b| b.1 == size) {
                kept.bytes -= size;
                return kept.blocks.remove(i);
            }
        }
        self.fresh(size).or_else(|| {
            // What is kept in other sizes may be the memory that lacks.
            self.let_go();
            self.fresh(size)
        })
    }

    fn fresh(&self, size: usize) -> Option<Block> {
        self.left.try_update(Ordering::Relaxed, Ordering::Relaxed, |left| left.checked_sub(size)).ok()?;
        // SAFETY: not of size 0: SIZE_ROOM is in it.
        let p = if has_room(size) { unsafe { std::alloc::alloc(layout(size)) } } else { std::ptr::null_mut() };
        if p.is_null() {
            self.left.fetch_add(size, Ordering::Relaxed);
            return None;
        }
        Some(Block(p, size))
    }

    fn give_back(&self, block: Block) {
        if block.1 >= KEPT_FROM {
            let mut kept = self.kept();
            if kept.blocks.try_reserve(1).is_ok() {
                kept.bytes += block.1;
                kept.blocks.push_back(block);
                while kept.bytes > MOST_KEPT {
                    let Some(oldest) = kept.blocks.pop_front() else { break };
                    kept.bytes -= oldest.1;
                    self.free(oldest);
                }
                return;
            }
        }
        self.free(block);
    }

    fn free(&self, block: Block) {
        // SAFETY: from `fresh`, with this size, and off the list.
        unsafe { std::alloc::dealloc(block.0, layout(block.1)) };
        self.left.fetch_add(block.1, Ordering::Relaxed);
    }

    /// Free what is kept.
    fn let_go(&self) {
        let kept = std::mem::take(&mut *self.kept());
        kept.blocks.into_iter().for_each(|b| self.free(b));
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        self.let_go();
    }
}

unsafe extern "C" fn jxl_alloc(user: *mut c_void, size: usize) -> *mut c_void {
    // SAFETY: `user` is the `Memory` the manager was made from, which
    // outlives the coder.
    let memory = unsafe { &*(user as *const Memory) };
    match size.checked_add(SIZE_ROOM).and_then(|size| memory.take(size)) {
        // SAFETY: SIZE_ROOM bytes of the block hold its size, the rest is libjxl's.
        Some(Block(p, size)) => unsafe {
            (p as *mut usize).write(size);
            p.add(SIZE_ROOM) as *mut c_void
        },
        None => {
            if memory.left.load(Ordering::Relaxed) < size.saturating_add(SIZE_ROOM) {
                memory.capped.store(true, Ordering::Relaxed);
            }
            memory.refused.store(true, Ordering::Relaxed);
            std::ptr::null_mut()
        }
    }
}

unsafe extern "C" fn jxl_free(user: *mut c_void, address: *mut c_void) {
    if address.is_null() {
        return;
    }
    // SAFETY: `address` came from `jxl_alloc` of the same `Memory`, with its
    // size before it.
    unsafe {
        let p = (address as *mut u8).sub(SIZE_ROOM);
        (*(user as *const Memory)).give_back(Block(p, (p as *const usize).read()));
    }
}

// ---- its threads ---------------------------------------------------------------------------

/// How libjxl's parallel steps run: on the calling thread, and on as many of
/// the decode pool's threads as no other picture holds (`work::spread`'s
/// rule), so that a step never waits for another picture's. Between two
/// values the load can be cancelled.
pub(crate) struct Workers<'a> {
    pub(crate) most: usize,
    pub(crate) cancel: &'a AtomicI32,
    /// Told of every value done, on whichever thread it was.
    pub(crate) done: Option<&'a (dyn Fn() + Sync)>,
    /// On threads of its own, not the pool's: whoever holds something that the pool's
    /// threads may be waiting for can't wait for them.
    pub(crate) own: bool,
}

impl Workers<'_> {
    pub(crate) fn runner(&self) -> Runner {
        Runner { run: on_the_pool, user: self as *const Workers as *mut c_void }
    }
}

/// `JxlParallelRunner` for [`Workers`]. Not 0 when cancelled.
unsafe extern "C" fn on_the_pool(user: *mut c_void, opaque: *mut c_void, init: RunInit, run: RunFunction, start: u32, end: u32) -> c_int {
    // SAFETY: `user` is the `Workers` the runner was made from. As
    // parallel_runner.h asks: `init` once, then every value once (unless the
    // step is given up), each task with its own thread number below the count
    // `init` was given, and all of them over when this returns.
    unsafe {
        let workers = &*(user as *const Workers);
        let count = (end.saturating_sub(start)) as usize;
        let lease = (workers.most.min(count) > 1 && !workers.own).then(|| dfv_core::api::pool_if(workers.most.min(count) - 1)).flatten();
        let helpers = lease.as_ref().map_or(0, |l| l.free().min(workers.most.min(count) - 1));
        let helpers = if workers.own { workers.most.min(count).saturating_sub(1) } else { helpers };
        let status = init(opaque, helpers + 1);
        if status != 0 {
            return status;
        }
        let (next, step) = (AtomicU32::new(start), opaque as usize);
        let cancelled = || workers.cancel.load(Ordering::Acquire) != 0;
        let work = |thread: usize| {
            ready();
            while !cancelled() {
                let value = next.fetch_add(1, Ordering::Relaxed);
                if value >= end {
                    break;
                }
                run(step as *mut c_void, value, thread);
                if let Some(done) = workers.done {
                    done();
                }
            }
        };
        match lease {
            Some(lease) if helpers > 0 => lease.in_place_scope(|s| {
                for thread in 1..=helpers {
                    let work = &work;
                    s.spawn(move |_| work(thread));
                }
                work(0);
            }),
            None if helpers > 0 => std::thread::scope(|s| {
                for thread in 1..=helpers {
                    let work = &work;
                    // (One that can't be had is done without.)
                    let _ = dfv_core::api::room_for_a_helper().and_then(|()| std::thread::Builder::new().spawn_scoped(s, move || work(thread)));
                }
                work(0);
            }),
            _ => work(0),
        }
        cancelled() as c_int
    }
}

// ---- the pixels ----------------------------------------------------------------------------

/// A sample's display byte.
enum Ink {
    Same,
    /// By the sample's number, or a half float's bits.
    Table(Vec<u8>),
    /// A float; true: it counts light.
    Float(bool),
    /// `Head::own`, three colours of 16 bits together.
    Own(Box<Light>),
    /// Light of other primaries, three floats together.
    Across([[f32; 3]; 3]),
}

/// Light by the matrix `m`.
#[inline(always)]
fn across(m: &[[f32; 3]; 3], v: [f32; 3]) -> [f32; 3] {
    m.map(|m| m[0] * v[0] + m[1] * v[1] + m[2] * v[2])
}

impl Ink {
    /// `to_rgb8`'s answer for every value a sample can have.
    fn of(head: &Head, tone: Tone) -> Ink {
        let values = match head.sample {
            Sample::U8 if head.depth == 8 && tone.linear == Some(false) => return Ink::Same,
            Sample::F32 => return Ink::Float(tone.linear == Some(true)),
            Sample::U8 => Values::U8((0..=u8::MAX).collect()),
            Sample::U16 => Values::U16((0..=u16::MAX).collect()),
            Sample::F16 => Values::F16((0..=u16::MAX).collect()),
        };
        let width = if head.sample == Sample::U8 { 256 } else { 65536 };
        let (rgb, _) = tone::to_rgb8(&Array { width, height: 1, channels: 1, values }, tone);
        Ink::Table(rgb.chunks_exact(3).map(|p| p[0]).collect())
    }

    /// The colours', and the transparency's, which never counts light.
    fn both(head: &Head) -> [Ink; 2] {
        let cover = if head.alpha { Ink::of(head, Tone { linear: Some(false), ..head.tone() }) } else { Ink::Same };
        let colours = match (&head.own, head.across) {
            (Some((corners, curve)), _) => Ink::Own(Box::new(Light::between(*corners, *curve))),
            (_, Some(m)) => Ink::Across(m),
            _ => Ink::of(head, head.tone()),
        };
        [colours, cover]
    }
}

/// Where the runs go: the frame, `width * PX` bytes a row, and its bands. RGB
/// on the page, or RGBA.
struct Canvas<'a, const PX: usize> {
    out: *mut u8,
    width: usize,
    height: usize,
    /// The row of the picture that is its first.
    top: usize,
    sample: Sample,
    channels: usize,
    inks: &'a [Ink; 2],
    /// Pixels still to come in each band.
    left: Vec<AtomicUsize>,
    /// Bands done from the top.
    done: Mutex<usize>,
    rows: &'a dyn RowsDone,
    /// Something can be seen through.
    through: AtomicBool,
}

impl<'a, const PX: usize> Canvas<'a, PX> {
    fn new(head: &Head, inks: &'a [Ink; 2], out: &mut [u8], rows: &'a dyn RowsDone) -> Canvas<'a, PX> {
        let (width, height, band) = (head.width as usize, head.height as usize, BAND as usize);
        Canvas {
            out: out.as_mut_ptr(),
            width,
            height,
            top: 0,
            sample: head.sample,
            channels: if head.grey { 1 } else { 3 } + head.alpha as usize,
            inks,
            left: (0..height.div_ceil(band)).map(|b| AtomicUsize::new((height - b * band).min(band) * width)).collect(),
            done: Mutex::new(0),
            rows,
            through: AtomicBool::new(false),
        }
    }

    /// One for some rows at a time (`rows.rs`), which are given to it later. It says
    /// nothing of its bands.
    fn strip(head: &Head, inks: &'a [Ink; 2]) -> Canvas<'a, PX> {
        Canvas { left: Vec::new(), height: 0, ..Canvas::new(head, inks, &mut [], &NoRows) }
    }

    /// `count` pixels of row `y` have landed.
    fn landed(&self, y: usize, count: usize) {
        if self.left.get(y / BAND as usize).is_none_or(|left| left.fetch_sub(count, Ordering::AcqRel) != count) {
            return;
        }
        let mut done = self.done.lock().unwrap_or_else(|p| p.into_inner());
        let from = *done;
        while self.left.get(*done).is_some_and(|left| left.load(Ordering::Acquire) == 0) {
            *done += 1;
        }
        if *done > from {
            self.rows.rows_done((*done * BAND as usize).min(self.height) as u32);
        }
    }
}

unsafe extern "C" fn canvas_init(user: *mut c_void, _threads: usize, _longest: usize) -> *mut c_void {
    user
}

unsafe extern "C" fn canvas_destroy(_run: *mut c_void) {}

/// One run of `count` pixels from (`x`, `y`) on.
unsafe extern "C" fn canvas_run<const PX: usize>(run: *mut c_void, _thread: usize, x: usize, y: usize, count: usize, pixels: *const c_void) {
    // SAFETY: `run` is the `Canvas` given with the callback. libjxl gives
    // `count` pixels of the format asked for, each pixel of the picture once:
    // no two runs share bytes of the frame, whose size `decode` has checked,
    // and none lies outside it (looked at here once more).
    unsafe {
        let canvas = &*(run as *const Canvas<PX>);
        let y = y.wrapping_sub(canvas.top);
        if y >= canvas.height || x >= canvas.width || count > canvas.width - x {
            return;
        }
        let out = std::slice::from_raw_parts_mut(canvas.out.add((y * canvas.width + x) * PX), count * PX);
        let samples = count * canvas.channels;
        match canvas.sample {
            Sample::U8 => {
                let v = std::slice::from_raw_parts(pixels as *const u8, samples);
                match (&canvas.inks[0], canvas.channels) {
                    (Ink::Same, 3) if PX == 3 => out.copy_from_slice(v),
                    _ => lay(canvas, v, out, |v| v as usize, |v, _| v),
                }
            }
            Sample::U16 | Sample::F16 => {
                let v = std::slice::from_raw_parts(pixels as *const u16, samples);
                match &canvas.inks[0] {
                    Ink::Own(light) => lay_whole(canvas, v, out, |v| light.one(v), |v| v as usize, |_, _| 0),
                    _ => lay(canvas, v, out, |v| v as usize, |_, _| 0),
                }
            }
            Sample::F32 => {
                let v = std::slice::from_raw_parts(pixels as *const f32, samples);
                match &canvas.inks[0] {
                    Ink::Across(m) => lay_whole(canvas, v, out, |v| across(m, v).map(|v| tone::float_byte(v, true)), |_| 0, tone::float_byte),
                    _ => lay(canvas, v, out, |_| 0, tone::float_byte),
                }
            }
        }
        canvas.landed(y, count);
    }
}

/// The samples `v` as RGB on PAGE, or as RGBA: `index` is a sample's place in a table,
/// `direct` its byte where there is none (true: it counts light).
#[inline(always)]
fn lay<T: Copy, const PX: usize>(canvas: &Canvas<PX>, v: &[T], out: &mut [u8], index: impl Fn(T) -> usize, direct: impl Fn(T, bool) -> u8) {
    let ink = &canvas.inks[0];
    lay_whole(canvas, v, out, |v| v.map(|v| byte(ink, v, &index, &direct)), &index, &direct);
}

/// A sample's byte, as `lay` has it.
#[inline(always)]
fn byte<T: Copy>(ink: &Ink, v: T, index: impl Fn(T) -> usize, direct: impl Fn(T, bool) -> u8) -> u8 {
    match ink {
        Ink::Table(t) => t[index(v)],
        Ink::Float(light) => direct(v, *light),
        _ => direct(v, false),
    }
}

/// `lay` with `colour` for the three colours together.
#[inline(always)]
fn lay_whole<T: Copy, const PX: usize>(canvas: &Canvas<PX>, v: &[T], out: &mut [u8], colour: impl Fn([T; 3]) -> [u8; 3], index: impl Fn(T) -> usize, direct: impl Fn(T, bool) -> u8) {
    let colours = canvas.channels - (1 - canvas.channels % 2);
    let mut least = 255;
    for (p, out) in v.chunks_exact(canvas.channels).zip(out.chunks_exact_mut(PX)) {
        out[..3].copy_from_slice(&colour(if colours == 1 { [p[0]; 3] } else { [p[0], p[1], p[2]] }));
        let mut a = 255;
        if colours < canvas.channels {
            a = byte(&canvas.inks[1], p[colours], &index, &direct) as u32;
            least = a.min(least);
            if a < 255 && PX == 3 {
                for (o, page) in out.iter_mut().zip(PAGE) {
                    *o = ((*o as u32 * a + page as u32 * (255 - a) + 127) / 255) as u8;
                }
            }
        }
        if PX == 4 {
            out[3] = a as u8;
        }
    }
    if least < 255 {
        canvas.through.store(true, Ordering::Relaxed);
    }
}

// ---- the load ------------------------------------------------------------------------------

/// A JPEG XL file to decode at load.
struct JxlWhole {
    data: Mapped,
    head: Head,
    ram: u64,
    opaque: Opaque,
}

/// Who takes the pixels, a run of one row at a time (`OutRun`).
struct Taker {
    /// Samples a pixel, and what they are.
    channels: usize,
    sample: Sample,
    run: OutRun,
    user: *mut c_void,
}

/// Holds a `RowsDone` that is not told anything (a plain `decode`).
struct NoRows;

impl RowsDone for NoRows {
    fn rows_done(&self, _upto: u32) {}
    fn again(&self) {}
}

impl Whole for JxlWhole {
    fn decode(&self, out: &mut [u8], cancel: &AtomicI32, workers: usize) -> Result<Option<String>, Error> {
        self.decode_marking(out, cancel, workers, &NoRows)
    }

    fn decode_marking(&self, out: &mut [u8], cancel: &AtomicI32, workers: usize, rows: &dyn RowsDone) -> Result<Option<String>, Error> {
        if out.len() != self.head.width as usize * self.head.height as usize * 3 {
            return Err(Error::internal("the frame and the picture differ in size"));
        }
        let left = self.left(out.len(), out.len());
        let inks = Ink::both(&self.head);
        let read = |workers| {
            let canvas = Canvas::<3>::new(&self.head, &inks, out, rows);
            let taker = Taker { channels: canvas.channels, sample: self.head.sample, run: canvas_run::<3>, user: &canvas as *const Canvas<3> as *mut c_void };
            // SAFETY: the canvas outlives the call, and its callback is safe on any thread.
            unsafe { self.decode(&taker, left, cancel, workers) }.map(|()| canvas.through.into_inner())
        };
        if !or_with_fewer(workers, cancel, read, || rows.again()).map_err(|e| self.named(e))? {
            self.opaque.tell();
        }
        Ok(None)
    }

    fn rich(&self, floats: bool, budget: Budget, cancel: &AtomicI32) -> Option<Result<Got, Error>> {
        rich::more(&self.head).map(|more| rich::read(self, more, floats, budget, cancel))
    }
}

impl JxlWhole {
    /// The bytes libjxl may take for a picture that takes `frame` as 8-bit
    /// RGB, beside the `held` ones it is decoded into: what is free, and in any
    /// case what a sound one asks for, though it is more: what is free may be much
    /// less than what there can be, and pictures that open well were refused.
    /// (Measured, on 28 threads: up to 5.3 times the frame and 110 MB, before
    /// libjxl stopped taking the planes of a picture whose groups stand alone;
    /// 11 times for one laid over others, with an opacity.)
    fn left(&self, frame: usize, held: usize) -> usize {
        let asks = frame.saturating_mul(12).saturating_add(256 << 20);
        (self.ram as usize).saturating_sub(held).max(asks)
    }

    /// No memory, with how much it takes where that is more than there is.
    fn named(&self, e: Error) -> Error {
        if e.kind != ErrorKind::Memory || self.head.unpacked_takes() <= self.ram {
            return e;
        }
        self.head.unpacked(self.ram)
    }

    /// The file's first frame to `taker`, with `left` bytes for libjxl.
    ///
    /// # Safety
    /// `taker`'s callback may be called on any thread, with its `user`.
    unsafe fn decode(&self, taker: &Taker, left: usize, cancel: &AtomicI32, workers: usize) -> Result<(), Error> {
        let workers = Workers { most: workers, cancel, done: None, own: false };
        // SAFETY: the caller's word.
        let got = with_memory(left, |memory| unsafe { decode(&self.data, &self.head, taker, memory, &workers) });
        if cancel.load(Ordering::Acquire) != 0 {
            return Err(Error::cancelled());
        }
        got
    }
}

/// The file's first frame to `taker`.
///
/// # Safety
/// As `JxlWhole::decode`.
unsafe fn decode(data: &[u8], head: &Head, taker: &Taker, memory: &Arc<Memory>, workers: &Workers) -> Result<(), Failed> {
    let runner = workers.runner();
    let dec = Decoder::new(data, DEC_BASIC_INFO | DEC_COLOR_ENCODING | DEC_FULL_IMAGE, memory.clone(), Some(&runner))?;
    dec.begin(head)?;
    // SAFETY: the caller's word.
    unsafe { dec.image(head, taker)? };
    dec.let_go(workers.most);
    Ok(())
}

const _: () = assert!(SIZE_ROOM >= size_of::<usize>());

#[cfg(test)]
mod tests {
    use super::*;

    #[link(name = "dfv_probe_jxl", kind = "static")]
    unsafe extern "C" {
        /// Work for the runner that throws at the value `at` (probe_jxl.cc).
        fn dfv_probe_jxl_throws(runner: *const Runner, at: c_int, done: *mut c_int) -> c_int;
    }

    /// At open and at load alike: libjxl only says JXL_DEC_ERROR.
    #[test]
    fn a_lack_of_memory_is_not_called_damage() {
        let says = |left, work: &dyn Fn(&Arc<Memory>)| {
            let got = with_memory(left, |memory| {
                work(memory);
                Err::<(), _>(returned("JxlDecoderProcessInput", DEC_ERROR))
            });
            got.unwrap_err().kind
        };
        assert_eq!(says(1000, &|_| ()), ErrorKind::Unreadable);
        // Its own `new` threw std::bad_alloc.
        let never = AtomicI32::new(0);
        let runner = Workers { most: 2, cancel: &never, done: None, own: false };
        // SAFETY: the runner and the number outlive the call.
        let throw = |_: &Arc<Memory>| assert_eq!(unsafe { dfv_probe_jxl_throws(&runner.runner(), 0, &mut 0) }, -1);
        assert_eq!(says(1000, &throw), ErrorKind::Memory);
        // It asked for more than there is.
        // SAFETY: the manager's own `Memory`; nothing was given.
        let ask = |memory: &Arc<Memory>| assert!(unsafe { jxl_alloc(memory.manager().user, 1000) }.is_null());
        assert_eq!(says(1000, &ask), ErrorKind::Memory);
    }

    /// A file with loss of `size` pixels of light, multiplied by their opacity.
    fn light_on_opacity(size: (u32, u32), px: &[f32], bits: (u32, u32)) -> Vec<u8> {
        // SAFETY: the calls in the order encode.h gives; the pixels and the room outlive them.
        unsafe {
            let enc = JxlEncoderCreate(std::ptr::null());
            let ok = |status| assert_eq!(status, ENC_SUCCESS, "{}", JxlEncoderGetError(enc));
            let mut info: BasicInfo = zeroed();
            JxlEncoderInitBasicInfo(&mut info);
            (info.xsize, info.ysize, info.bits_per_sample, info.exponent_bits_per_sample) = (size.0, size.1, bits.0, bits.1);
            (info.num_extra_channels, info.alpha_bits, info.alpha_exponent_bits, info.alpha_premultiplied) = (1, bits.0.min(16), 0, 1);
            ok(JxlEncoderSetBasicInfo(enc, &info));
            let mut color: ColorEncoding = zeroed();
            JxlColorEncodingSetToSRGB(&mut color, 0);
            color.transfer_function = TRANSFER_LINEAR;
            ok(JxlEncoderSetColorEncoding(enc, &color));
            let frame = JxlEncoderFrameSettingsCreate(enc, std::ptr::null());
            ok(JxlEncoderSetFrameDistance(frame, 0.3));
            let format = lib::PixelFormat { num_channels: 4, data_type: TYPE_FLOAT, endianness: 0, align: 0 };
            ok(JxlEncoderAddImageFrame(frame, &format, px.as_ptr().cast(), size_of_val(px)));
            JxlEncoderCloseInput(enc);
            let mut file = vec![0u8; 1 << 20];
            let (mut next, mut left) = (file.as_mut_ptr(), file.len());
            ok(JxlEncoderProcessOutput(enc, &mut next, &mut left));
            file.truncate(file.len() - left);
            JxlEncoderDestroy(enc);
            file
        }
    }

    /// Divided by the opacity as light, and then shown: on both roads.
    #[test]
    fn light_multiplied_by_its_opacity_keeps_its_colour() {
        let (w, h) = (300u32, 200u32);
        let covers = [1.0f32, 0.7, 0.3];
        let light = [0.55f32, 0.70, 0.50];
        let shown = light.map(|v| crate::rare::tone::srgb_curve(v as f64) * 255.0);
        let px: Vec<f32> = (0..w * h).flat_map(|i| {
            let a = covers[(i % w / 100) as usize];
            [light[0] * a, light[1] * a, light[2] * a, a]
        }).collect();
        for bits in [(8, 0), (16, 0), (16, 5), (32, 8)] {
            let path = std::env::temp_dir().join(format!("dfv-jxl-light-{}-{}-{}.jxl", std::process::id(), bits.0, bits.1));
            std::fs::write(&path, light_on_opacity((w, h), &px, bits)).unwrap();
            let budget = Budget { ram: 4 << 30, workers: 2 };
            let store = crate::store::Store::open(&path, budget).unwrap();
            let never = AtomicI32::new(0);
            let rich = store.rich(false, budget, &never).unwrap().unwrap().picture;
            // (That has used the store up.)
            let store = Arc::new(crate::store::Store::open(&path, budget).unwrap());
            let frame = Arc::new(crate::sink::Frame::new(w, h).unwrap());
            Arc::clone(&store).start(Arc::clone(&frame)).join().unwrap();
            assert!(store.status().error().is_none(), "{:?}", store.status().error());
            // SAFETY: the load has ended.
            let plain = unsafe { frame.rows_shared() };
            let crate::rich::Samples::U16(rich) = &rich.samples else { panic!("not of 16 bits") };
            for (k, a) in covers.iter().enumerate() {
                let i = 100 * w as usize + 100 * k + 50;
                for c in 0..3 {
                    let page = shown[c] * *a as f64 + 255.0 * (1.0 - *a as f64);
                    let (got, on_white) = (rich[4 * i + c] as f64 / 257.0, plain[frame.stride() * 100 + (100 * k + 50) * 3 + c] as f64);
                    assert!((got - shown[c]).abs() < 4.0 && (on_white - page).abs() < 4.0, "{bits:?}, opacity {a}: {got:.1} for {:.1}, on white {on_white} for {page:.1}", shown[c]);
                }
            }
            drop((store, frame));
            std::fs::remove_file(&path).unwrap();
        }
    }

    #[test]
    fn memory_given_back_is_kept_and_counted() {
        const BIG: usize = 40 << 20;
        let memory = Memory::new(200 << 20);
        let all = memory.left.load(Ordering::Relaxed);
        let user = &memory as *const Memory as *mut c_void;
        // (The lock let go before anything else asks for it.)
        let kept = || {
            let kept = memory.kept();
            (kept.blocks.len(), kept.bytes)
        };
        // SAFETY: each buffer is freed once, by the manager it came from.
        unsafe {
            let a = jxl_alloc(user, BIG);
            jxl_free(user, a);
            assert_eq!(kept(), (1, BIG + SIZE_ROOM));
            assert_eq!(jxl_alloc(user, BIG), a, "the same buffer again");
            assert_eq!(kept(), (0, 0));
            let more = [jxl_alloc(user, BIG), jxl_alloc(user, BIG), jxl_alloc(user, BIG)];
            assert!(more.iter().all(|p| !p.is_null()));
            more.iter().chain([&a]).for_each(|&p| jxl_free(user, p));
            assert_eq!(kept(), (3, 3 * (BIG + SIZE_ROOM)), "no more than MOST_KEPT");
            assert_eq!(all - memory.left.load(Ordering::Relaxed), kept().1);
            // Over what is left beside the kept ones: they are let go for it.
            let large = jxl_alloc(user, 150 << 20);
            assert!(!large.is_null() && !memory.refused());
            assert_eq!(kept(), (0, 0));
            assert!(jxl_alloc(user, 60 << 20).is_null() && memory.refused());
            jxl_free(user, large);
            // Small ones are not kept, and a size past all sense is refused.
            jxl_free(user, jxl_alloc(user, 100));
            assert_eq!(kept(), (0, 0));
            assert!(jxl_alloc(user, usize::MAX - 3).is_null());
        }
        assert_eq!(memory.left.load(Ordering::Relaxed), all);
    }
}
