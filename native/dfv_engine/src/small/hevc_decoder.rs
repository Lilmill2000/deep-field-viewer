//! Who decodes the HEVC pictures of a HEIC, asked while the program runs
//! (PHASE6_DESIGN 5.1, rule 11). `heic.rs` and `heic_any.rs` drive any of them:
//!
//! - Windows' own (`mf.rs`), as long as it starts;
//! - ours (`soft_hevc.rs`), compiled in only with the feature `bundled-hevc`:
//!   whether the program may bring one is a question of patents (8.3);
//! - on Linux libheif (`libheif.rs`), where the system has it.
//!
//! [`roads`] says who there is for a picture, the first one first; who has failed
//! on one leaves it to the next. Nobody is asked before a picture is decoded: that
//! Windows' decoder is missing, the first picture finds out, and from then on it
//! isn't asked again.

use super::heic::Stopped;
use super::heif::{Failed, Take};
#[cfg(all(unix, not(target_os = "macos")))]
use super::libheif;
#[cfg(windows)]
use super::mf;
#[cfg(feature = "bundled-hevc")]
use super::soft_hevc;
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
    /// This program's own.
    #[cfg(feature = "bundled-hevc")]
    Own,
    /// What the system's libheif has.
    #[cfg(all(unix, not(target_os = "macos")))]
    Libheif,
}

/// Windows' decoder did not start: nobody asks for it again.
#[cfg(windows)]
static NO_WINDOWS: AtomicBool = AtomicBool::new(false);

/// For tests: as if Windows' decoder didn't start (no extension installed), or no
/// longer so.
#[cfg(windows)]
#[doc(hidden)]
pub fn windows_decoder_missing(missing: bool) {
    mf::FAILS.store(missing, Ordering::Relaxed);
    NO_WINDOWS.store(false, Ordering::Relaxed);
}

/// For tests: how many of Windows' decoders were made so far, a picture that its codec
/// read counted as one, and how many threads were left in them (`crew.rs`).
#[cfg(windows)]
#[doc(hidden)]
pub fn windows_decoders() -> (usize, usize) {
    (super::crew::DECODERS.load(Ordering::Relaxed), super::crew::THREADS_LEFT.load(Ordering::Relaxed))
}

/// Who can decode pictures of all of `formats`.
pub fn roads(formats: &[Format]) -> Vec<Road> {
    #[allow(unused_mut)]
    let mut to = Vec::new();
    #[cfg(windows)]
    if !NO_WINDOWS.load(Ordering::Relaxed) && formats.iter().all(|f| f.chroma == 1 && matches!(f.bits, 8 | 10)) {
        to.push(Road::Windows);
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

/// Whether anybody is worth asking for what nearly every photo is. (On macOS ImageIO comes before all of these:
/// `heif.rs`.)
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
    /// CPUs).
    pub fn most_decoders(self) -> usize {
        match self {
            #[cfg(windows)]
            Road::Windows => 8,
            #[allow(unreachable_patterns)]
            _ => usize::MAX,
        }
    }
}

pub enum Session {
    #[cfg(windows)]
    Windows(mf::Session),
    #[cfg(feature = "bundled-hevc")]
    Own,
    #[cfg(all(unix, not(target_os = "macos")))]
    Libheif,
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
}

/// `work` on the threads of `crew`, each with a session of `road`'s, and whether memory
/// was short meanwhile (Windows' decoder doesn't always say so).
pub fn with_session(road: Road, crew: &Crew, work: &(dyn Fn(&Session) -> Result<(), Failed> + Sync)) -> Result<bool, Failed> {
    let _ = (crew, work);
    match road {
        #[cfg(windows)]
        Road::Windows => {
            let (mut started, before) = (false, spare::times());
            let ran = super::wic::in_apartment(|ole| {
                // SAFETY: this thread is in the multithreaded apartment, and so,
                // while it is, is every thread of the crew (none enters another).
                let running = unsafe { mf::Running::start() }?;
                started = true;
                super::crew::run(crew, &|| ole.pin(), &|seat| work(&Session::Windows(mf::Session { running: running.clone(), seat: seat.clone() })))
            });
            // (Not when it may have been for want of memory: another time there is some.)
            if !started && spare::times() == before && !spare::short() {
                NO_WINDOWS.store(true, Ordering::Relaxed);
            }
            ran
        }
        #[cfg(feature = "bundled-hevc")]
        Road::Own => here(&Session::Own, crew, work),
        #[cfg(all(unix, not(target_os = "macos")))]
        Road::Libheif => here(&Session::Libheif, crew, work),
    }
}

/// `with_session` for a decoder that always comes back.
#[cfg(any(feature = "bundled-hevc", all(unix, not(target_os = "macos"))))]
fn here(session: &Session, crew: &Crew, work: &(dyn Fn(&Session) -> Result<(), Failed> + Sync)) -> Result<bool, Failed> {
    let failed = std::sync::Mutex::new(None);
    let one = |_| {
        if let Err(f) = work(session) {
            (crew.stop)();
            failed.lock().unwrap_or_else(|p| p.into_inner()).get_or_insert(f);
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
    #[cfg(feature = "bundled-hevc")]
    Own(soft_hevc::Decoder),
    #[cfg(all(unix, not(target_os = "macos")))]
    Libheif(libheif::Decoder),
    /// (There is always one: a build with none of them compiles, too.)
    #[allow(dead_code)]
    None(std::convert::Infallible, std::marker::PhantomData<&'a ()>),
}

impl Session {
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
            #[cfg(feature = "bundled-hevc")]
            Session::Own => Ok(Decoder::Own(soft_hevc::Decoder::new(size, format))),
            #[cfg(all(unix, not(target_os = "macos")))]
            Session::Libheif => Ok(Decoder::Libheif(libheif::Decoder::new(size, format)?)),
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
            Decoder::None(never, _) => match *never {},
            // (The others hand each out at once.)
            #[allow(unreachable_patterns)]
            _ => Ok(()),
        }
    }
}
