//! Who decodes the HEVC pictures of a HEIC, asked while the program runs
//! (PHASE6_DESIGN 5.1, rule 11). `heic.rs` and `heic_any.rs` drive any of them:
//!
//! - Windows' own (`mf.rs`), as long as it starts; macOS' own (`videotoolbox.rs`), likewise;
//! - ours (`soft_hevc.rs`), compiled in only with the feature `bundled-hevc`:
//!   whether the program may bring one is a question of patents (8.3);
//! - on Linux libheif (`libheif.rs`), where the system has it.
//!
//! [`roads`] says who there is for a picture, the first one first; who has failed
//! on one leaves it to the next. Nobody is asked before a picture is decoded: that
//! Windows' decoder is missing, or macOS' is or doesn't answer, the first picture finds out, and
//! from then on it isn't asked again.

use super::heic::Stopped;
use super::heif::{Failed, Take};
#[cfg(all(unix, not(target_os = "macos")))]
use super::libheif;
#[cfg(windows)]
use super::mf;
#[cfg(feature = "bundled-hevc")]
use super::soft_hevc;
#[cfg(any(target_os = "macos", all(test, windows)))]
use super::videotoolbox;
use crate::error::ErrorKind;
use crate::room::{for_decoders, Room};
#[cfg(windows)]
use crate::sys::spare;
use std::sync::atomic::AtomicI32;
#[cfg(windows)]
use std::sync::atomic::{AtomicBool, Ordering};

/// What a coded picture is made of.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Format {
    /// 0 grey, 1 4:2:0, 2 4:2:2, 3 4:4:4.
    pub chroma: u8,
    pub bits: u8,
}

impl Format {
    /// What nearly every photo is.
    pub const PLAIN: Format = Format { chroma: 1, bits: 8 };
}

/// A decoder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Road {
    /// Media Foundation's.
    #[cfg(windows)]
    Windows,
    /// VideoToolbox's.
    #[cfg(any(target_os = "macos", all(test, windows)))]
    Mac,
    /// This program's own.
    #[cfg(feature = "bundled-hevc")]
    Own,
    /// What the system's libheif has.
    #[cfg(all(unix, not(target_os = "macos")))]
    Libheif,
}

/// Windows' decoder is not there: nobody asks for it again.
#[cfg(windows)]
static NO_WINDOWS: AtomicBool = AtomicBool::new(false);

/// It has started before, so it is there.
#[cfg(windows)]
static WINDOWS: AtomicBool = AtomicBool::new(false);

/// How long after a start without it the next is tried. (Refused memory, Media Foundation says that
/// all is well and has no decoder to name; by the time anybody looks there may be enough again. The
/// system's codec then read this picture, or the rest of it, and every later one: with other pixels.)
#[cfg(windows)]
const ANOTHER_START: [std::time::Duration; 2] = [std::time::Duration::from_millis(20), std::time::Duration::from_millis(100)];

/// For tests: as if Windows' decoder didn't start (no extension installed), or no
/// longer so.
#[cfg(windows)]
#[doc(hidden)]
pub fn windows_decoder_missing(missing: bool) {
    mf::FAILS.store(missing, Ordering::Relaxed);
    NO_WINDOWS.store(false, Ordering::Relaxed);
    WINDOWS.store(false, Ordering::Relaxed);
}

/// For tests: as if Windows' decoder weren't found at the next `starts`, and refused the next
/// `pictures`, as it does when it is refused memory.
#[cfg(windows)]
#[doc(hidden)]
pub fn windows_decoder_falters(starts: usize, pictures: usize) {
    mf::MISSED.store(starts, Ordering::Relaxed);
    mf::REFUSED.store(pictures, Ordering::Relaxed);
}

/// For tests: how many of Windows' decoders were made so far, a picture that its codec
/// read counted as one, and how many threads were left in them (`crew.rs`).
#[cfg(windows)]
#[doc(hidden)]
pub fn windows_decoders() -> (usize, usize) {
    (super::crew::DECODERS.load(Ordering::Relaxed), super::crew::THREADS_LEFT.load(Ordering::Relaxed))
}

/// For tests: as if macOS' decoder weren't there (1), as if it took every picture for a damaged one (2), or
/// as it is (0).
#[cfg(any(target_os = "macos", all(test, windows)))]
#[doc(hidden)]
pub fn mac_decoder_fails(how: u8) {
    videotoolbox::fails(how);
}

/// For tests: what macOS' decoder has done so far.
#[cfg(any(target_os = "macos", all(test, windows)))]
#[doc(hidden)]
pub fn mac_decoder_counts() -> videotoolbox::Counts {
    videotoolbox::counts()
}

/// Who can decode pictures of all of `formats`.
pub fn roads(formats: &[Format]) -> Vec<Road> {
    #[cfg(all(test, windows))]
    if videotoolbox::alone() {
        return if formats.iter().all(|&f| videotoolbox::takes(f)) { vec![Road::Mac] } else { Vec::new() };
    }
    #[allow(unused_mut)]
    let mut to = Vec::new();
    #[cfg(windows)]
    if !NO_WINDOWS.load(Ordering::Relaxed) && formats.iter().all(|f| f.chroma == 1 && matches!(f.bits, 8 | 10)) {
        to.push(Road::Windows);
    }
    #[cfg(target_os = "macos")]
    if formats.iter().all(|&f| videotoolbox::takes(f)) {
        to.push(Road::Mac);
    }
    #[cfg(feature = "bundled-hevc")]
    to.push(Road::Own);
    #[cfg(all(unix, not(target_os = "macos")))]
    if libheif::decodes_hevc() {
        to.push(Road::Libheif);
    }
    let _ = formats;
    to
}

/// Whether anybody is worth asking for what nearly every photo is.
pub fn ready() -> bool {
    !roads(&[Format::PLAIN]).is_empty()
}

impl Road {
    /// Bytes that decoding coded pictures of `pixels` pixels and `format` takes, by
    /// at most `decoders` at once. Windows' was measured (2026-12-22, 0.3 to 12
    /// megapixels) for the whole of it, whatever the decoders: it holds several
    /// pictures. (By how many depends on the stream: of x265's 12 megapixels in one piece
    /// it held 33 bytes a pixel, and 57 with 10 bits, 2026-12-24.) Ours by F9 (2026-12-22). libheif's (2026-12-24, 1.17.6 with
    /// libde265 1.0.15): the pictures, and the file it is handed: 6.0 and 9.7 bytes.
    pub fn holds(self, pixels: u64, format: Format, decoders: usize) -> u64 {
        let deep = format.bits > 8;
        let _ = (deep, decoders);
        #[allow(unused_variables)]
        let each = |tenths: u64| (pixels * tenths / 10 + (1 << 20)).saturating_mul(decoders.max(1) as u64);
        match self {
            #[cfg(windows)]
            Road::Windows => pixels.saturating_mul(if deep { 76 } else { 42 }).max(60 << 20),
            #[cfg(any(target_os = "macos", all(test, windows)))]
            Road::Mac => videotoolbox::holds(pixels, format, decoders),
            #[cfg(feature = "bundled-hevc")]
            Road::Own => each(if deep { 63 } else { 39 } + 15 * u64::from(format.chroma.saturating_sub(1))),
            #[cfg(all(unix, not(target_os = "macos")))]
            Road::Libheif => each(if deep { 110 } else { 70 } + 20 * u64::from(format.chroma.saturating_sub(1))),
        }
    }

    /// Room for decoders that each have pictures of `layers` (pixels, format) in
    /// work: how many there is room for now, one to `most` (P6-W5). Windows' and
    /// libheif's wait for ever for a thread that was refused, and ours can't be refused any.
    /// So whoever starts one holds this until it is done. And what each takes, in bytes.
    pub(super) fn room(self, most: usize, layers: impl IntoIterator<Item = (u64, Format)>, cancel: &AtomicI32) -> Result<(usize, u64, Room), Stopped> {
        let each = |(pixels, format): (u64, Format)| match self {
            // (`holds`, for one decoder; and what it takes for a picture of any size, 3.6 to 4 MB
            // of 128 x 96 pixels: without that, one of eight waited for ever, P6-W5d.)
            #[cfg(windows)]
            Road::Windows => pixels as u128 * if format.bits > 8 { 76 } else { 42 } + (4 << 20),
            #[cfg(all(unix, not(target_os = "macos")))]
            Road::Libheif => (self.holds(pixels, format, 1) + libheif::beside()) as u128,
            #[allow(unreachable_patterns)]
            _ => self.holds(pixels, format, 1) as u128,
        };
        let each = layers.into_iter().map(each).sum();
        for_decoders(most, each, 0, cancel)
            .map(|(n, room)| (n, each as u64, room))
            .map_err(|e| if e.kind == ErrorKind::Cancelled { Stopped::Cancelled } else { Stopped::Failed(Failed::Memory) })
    }

    /// It gives the part of a picture that its stream shows, wherever that starts.
    pub fn shows_windows(self) -> bool {
        match self {
            #[cfg(windows)]
            Road::Windows => false,
            // (What VideoToolbox makes of one that doesn't start at the corner nobody has
            // looked at yet: ImageIO's.)
            #[cfg(any(target_os = "macos", all(test, windows)))]
            Road::Mac => false,
            #[allow(unreachable_patterns)]
            _ => true,
        }
    }

    /// Whether it says so when it was refused memory.
    pub(super) fn always_says_why(self) -> bool {
        match self {
            #[cfg(windows)]
            Road::Windows => false,
            #[allow(unreachable_patterns)]
            _ => true,
        }
    }

    /// More decoders than this gain nothing (Windows': measured on photo.heic, 32
    /// CPUs; macOS' are ways to one session, which has enough to do with so many).
    pub fn most_decoders(self) -> usize {
        match self {
            #[cfg(windows)]
            Road::Windows => 8,
            #[cfg(any(target_os = "macos", all(test, windows)))]
            Road::Mac => 8,
            #[allow(unreachable_patterns)]
            _ => usize::MAX,
        }
    }
}

pub enum Session<'a> {
    #[cfg(windows)]
    Windows(mf::Session),
    #[cfg(any(target_os = "macos", all(test, windows)))]
    Mac(videotoolbox::Session<'a>),
    #[cfg(feature = "bundled-hevc")]
    Own,
    #[cfg(all(unix, not(target_os = "macos")))]
    Libheif,
    #[allow(dead_code)]
    None(std::convert::Infallible, std::marker::PhantomData<&'a ()>),
}

/// Whom `with_session` sets to work.
pub struct Crew<'a> {
    /// At most so many.
    pub n: usize,
    /// If not, each beyond the first takes the place of a thread of the pool that is free.
    /// (Else they wait for one another: `work::spread_apart`.)
    pub apart: bool,
    /// Bytes that each takes, and the pixels of a coded picture.
    pub each: u64,
    pub pixels: u64,
    /// One has failed: the others are to stop.
    pub stop: &'a (dyn Fn() + Sync),
    /// The picture's: not 0 once nobody wants it. (Whoever waits for a decoder of macOS' looks at it.)
    pub cancel: &'a AtomicI32,
}

/// `work` on the threads of `crew`, each with a session of `road`'s, and whether memory
/// was short meanwhile (Windows' decoder doesn't always say so).
pub fn with_session(road: Road, crew: &Crew, work: &(dyn Fn(&Session) -> Result<(), Failed> + Sync)) -> Result<bool, Failed> {
    let _ = (crew, work);
    match road {
        #[cfg(windows)]
        Road::Windows => {
            let mut again = ANOTHER_START.iter();
            loop {
                let (mut ran, before) = (None, spare::times());
                let ended = super::wic::in_apartment(|ole, own| {
                    // SAFETY: this thread is in the multithreaded apartment, and so,
                    // while it is, is every thread of the crew (none enters another).
                    let running = own.call(|| unsafe { mf::Running::start(&|| ole.pin()) })??;
                    WINDOWS.store(true, Ordering::Relaxed);
                    ran = Some(super::crew::run(crew, &|| _ = ole.pin(), &|seat| work(&Session::Windows(mf::Session { running: running.clone(), seat: seat.clone() }))));
                    own.last(|| drop(running))
                });
                // (What the crew made stands, however Media Foundation ended.)
                if let Some(ran) = ran {
                    return ran;
                }
                // (Not when it may have been for want of memory: another time there is some.)
                if matches!(ended, Err(Failed::Memory)) || spare::times() != before || spare::short() || mf::STALE.load(Ordering::Acquire) {
                    return Err(Failed::Memory);
                }
                if let Some(&wait) = again.next() {
                    std::thread::sleep(wait);
                    continue;
                }
                // (One that was there hasn't gone: nobody else may read the picture for that.)
                if WINDOWS.load(Ordering::Relaxed) {
                    return Err(Failed::Memory);
                }
                NO_WINDOWS.store(true, Ordering::Relaxed);
                return ended.and(Err(Failed::Memory));
            }
        }
        #[cfg(any(target_os = "macos", all(test, windows)))]
        Road::Mac => here(&Session::Mac(videotoolbox::Session::start(crew.cancel)?), crew, work),
        #[cfg(feature = "bundled-hevc")]
        Road::Own => here(&Session::Own, crew, work),
        #[cfg(all(unix, not(target_os = "macos")))]
        Road::Libheif => here(&Session::Libheif, crew, work),
    }
}

/// `with_session` for a decoder that always comes back.
#[cfg(any(feature = "bundled-hevc", unix, all(test, windows)))]
fn here(session: &Session, crew: &Crew, work: &(dyn Fn(&Session) -> Result<(), Failed> + Sync)) -> Result<bool, Failed> {
    let failed = std::sync::Mutex::new(None);
    let one = |_| {
        if let Err(f) = work(session) {
            // (First what is wrong: those told to stop say so in words of their own.)
            failed.lock().unwrap_or_else(|p| p.into_inner()).get_or_insert(f);
            (crew.stop)();
            #[cfg(any(target_os = "macos", all(test, windows)))]
            if let Session::Mac(s) = session {
                s.halt();
            }
        }
    };
    if crew.apart {
        crate::work::spread_apart(crew.n, crew.n, &one);
    } else {
        crate::work::spread(crew.n, crew.n, one);
    }
    failed.into_inner().unwrap_or_else(|p| p.into_inner()).map_or(Ok(false), Err)
}

pub enum Decoder<'a> {
    #[cfg(windows)]
    Windows(mf::Decoder<'a>),
    #[cfg(any(target_os = "macos", all(test, windows)))]
    Mac(videotoolbox::Decoder<'a>),
    #[cfg(feature = "bundled-hevc")]
    Own(soft_hevc::Decoder),
    #[cfg(all(unix, not(target_os = "macos")))]
    Libheif(libheif::Decoder),
    /// (There is always one: a build with none of them compiles, too.)
    #[allow(dead_code)]
    None(std::convert::Infallible, std::marker::PhantomData<&'a ()>),
}

impl Session<'_> {
    /// A new decoder for pictures of `size` and `format`, with `threads` threads of
    /// its own, where it has any (0: as many as it likes). It must be dropped before
    /// the session.
    ///
    /// # Safety
    /// On a thread of the session: the one `with_session` was called on, or one of
    /// the pool.
    pub unsafe fn decoder(&self, size: (u32, u32), format: Format, threads: u32) -> Result<Decoder<'_>, Failed> {
        let _ = (size, format, threads);
        match *self {
            #[cfg(windows)]
            // SAFETY: the caller's.
            Session::Windows(ref s) => Ok(Decoder::Windows(unsafe { s.decoder(size.0, size.1, format.bits, threads) }?)),
            #[cfg(any(target_os = "macos", all(test, windows)))]
            Session::Mac(ref s) => Ok(Decoder::Mac(s.decoder(size, format))),
            #[cfg(feature = "bundled-hevc")]
            Session::Own => Ok(Decoder::Own(soft_hevc::Decoder::new(size, format))),
            #[cfg(all(unix, not(target_os = "macos")))]
            Session::Libheif => Ok(Decoder::Libheif(libheif::Decoder::new(size, format)?)),
            Session::None(never, _) => match never {},
        }
    }
}

impl Decoder<'_> {
    /// One coded picture: its parameter sets `head`, each after a start code, and the
    /// NAL units `nals`. `take` gets every picture that is ready.
    ///
    /// # Safety
    /// As [`Session::decoder`].
    pub unsafe fn give(&mut self, head: &[u8], nals: &[&[u8]], take: &mut Take) -> Result<(), Failed> {
        let _ = (head, nals, &take);
        match self {
            #[cfg(windows)]
            // SAFETY: the caller's.
            Decoder::Windows(d) => unsafe { d.give(head, nals, take) },
            #[cfg(any(target_os = "macos", all(test, windows)))]
            Decoder::Mac(d) => d.give(head, nals, take),
            #[cfg(feature = "bundled-hevc")]
            Decoder::Own(d) => d.give(head, nals, take),
            #[cfg(all(unix, not(target_os = "macos")))]
            Decoder::Libheif(d) => d.give(head, nals, take),
            Decoder::None(never, _) => match *never {},
        }
    }

    /// No more pictures come: hand out those still inside.
    ///
    /// # Safety
    /// As [`Session::decoder`].
    pub unsafe fn finish(&mut self, take: &mut Take) -> Result<(), Failed> {
        let _ = &take;
        match self {
            #[cfg(windows)]
            // SAFETY: the caller's.
            Decoder::Windows(d) => unsafe { d.finish(take) },
            #[cfg(any(target_os = "macos", all(test, windows)))]
            Decoder::Mac(d) => d.finish(take),
            Decoder::None(never, _) => match *never {},
            // (The others hand each out at once.)
            #[allow(unreachable_patterns)]
            _ => Ok(()),
        }
    }
}
