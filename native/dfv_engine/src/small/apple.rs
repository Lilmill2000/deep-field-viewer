//! HEIC and, where flashraw doesn't read it, camera RAW by macOS' own ImageIO
//! (PHASE6_DESIGN 5.1, rule 8, and 5.2). `heif.rs` says what it offers.
//!
//! ImageIO hands out the picture as it is coded and says apart how it is to be
//! turned, so `place.rs` turns it; that it isn't turned already is seen by its size
//! where that tells ([`Shown::place`]). Core Graphics draws it, all at once or, with
//! little memory, [`ROWS`] rows at a time, into rows of our own: in the picture's
//! own colour space where the file has a profile, so that the numbers stay what they
//! are, else in sRGB. HDR (PQ, HLG) is asked for as HDR and drawn in its own curve at
//! 16 bits, for the tone curve that every system shares (`colour/nclx.rs`); macOS
//! before 14 can't, and Apple's curve shows there.

use std::ffi::{c_char, c_int, c_void};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};

use super::heic_any::Picture;
use super::heif::{decoder_memory, HeicFacts};
use super::place::{Canvas, Place};
use super::{decodes, fits_room, said, Decoded, Refused, Samples};
use crate::budget::Budget;
use crate::colour::nclx::Light;
use crate::error::Error;
use crate::isobmff::Heif;
use crate::messages;
use crate::store::{Header, RowsDone};
use crate::work::{spread_apart, workers_for};

/// What `how` calls the reader.
pub(super) const NAME: &str = "ImageIO";

/// Rows drawn at a time, where there is no room for all: each time the whole picture may be
/// decoded once more, as ImageIO doesn't always keep what it was told to (P6-L8: 22 megapixels
/// in tiles took 88 s in 23 pieces, and 5 s as 23 files of two rows of tiles each. That this is
/// why isn't proven: one of 10 bits, turned, took 9 to 11 s on an M1 where that took 191.)
const ROWS: usize = 256;

/// Pictures and parts of pictures it was asked for so far, for tests.
pub(super) static ASKED: AtomicUsize = AtomicUsize::new(0);

/// Whether it can be used on this PC: every macOS has it.
pub(super) fn ready() -> bool {
    true
}

type Ref = *const c_void;

#[repr(C)]
struct Rect {
    at: [f64; 2],
    size: [f64; 2],
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFAllocatorNull: Ref;
    static kCFBooleanTrue: Ref;
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;
    fn CFRelease(of: Ref);
    fn CFDataCreateWithBytesNoCopy(allocator: Ref, bytes: *const u8, len: isize, freed_by: Ref) -> Ref;
    fn CFDictionaryCreate(allocator: Ref, keys: *const Ref, values: *const Ref, n: isize, of_keys: *const c_void, of_values: *const c_void) -> Ref;
    fn CFDictionaryGetValue(of: Ref, key: Ref) -> Ref;
    fn CFNumberGetValue(of: Ref, kind: isize, to: *mut c_void) -> u8;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    static kCGColorSpaceSRGB: Ref;
    fn CGColorSpaceCreateWithName(name: Ref) -> Ref;
    fn CGColorSpaceGetModel(space: Ref) -> c_int;
    fn CGImageGetWidth(of: Ref) -> usize;
    fn CGImageGetHeight(of: Ref) -> usize;
    fn CGImageGetColorSpace(of: Ref) -> Ref;
    fn CGImageGetAlphaInfo(of: Ref) -> u32;
    fn CGImageGetBitmapInfo(of: Ref) -> u32;
    fn CGImageGetBitsPerPixel(of: Ref) -> usize;
    fn CGBitmapContextCreate(to: *mut c_void, w: usize, h: usize, bits: usize, stride: usize, space: Ref, info: u32) -> Ref;
    fn CGBitmapContextGetData(context: Ref) -> *const u8;
    fn CGContextSetInterpolationQuality(context: Ref, quality: c_int);
    fn CGContextSetRGBFillColor(context: Ref, r: f64, g: f64, b: f64, a: f64);
    fn CGContextFillRect(context: Ref, rect: Rect);
    fn CGContextDrawImage(context: Ref, rect: Rect, image: Ref);
}

#[link(name = "ImageIO", kind = "framework")]
unsafe extern "C" {
    static kCGImagePropertyOrientation: Ref;
    static kCGImagePropertyPixelWidth: Ref;
    static kCGImagePropertyPixelHeight: Ref;
    static kCGImageSourceShouldCacheImmediately: Ref;
    fn CGImageSourceCreateWithData(data: Ref, options: Ref) -> Ref;
    fn CGImageSourceGetPrimaryImageIndex(of: Ref) -> usize;
    fn CGImageSourceCopyPropertiesAtIndex(of: Ref, index: usize, options: Ref) -> Ref;
    fn CGImageSourceCreateImageAtIndex(of: Ref, index: usize, options: Ref) -> Ref;
}

/// A string constant that a macOS older than it hasn't.
fn constant(name: &std::ffi::CStr) -> Option<Ref> {
    // SAFETY: looked up in what the program is linked with; such a symbol is the
    // address of a pointer.
    unsafe {
        let at = libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr() as *const c_char).cast::<Ref>();
        (!at.is_null()).then(|| *at).filter(|s| !s.is_null())
    }
}

/// An object of ours, let go at the end.
struct Held(Ref);

impl Held {
    fn new(of: Ref, what: &str) -> Result<Held, String> {
        if of.is_null() { Err(what.to_string()) } else { Ok(Held(of)) }
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        // SAFETY: made by a function that hands it over, and let go once.
        unsafe { CFRelease(self.0) }
    }
}

/// `CGImageAlphaInfo`: the byte before or after the colours is of no use.
const SKIP_LAST: u32 = 5;
const SKIP_FIRST: u32 = 6;
/// `CGImageByteOrderInfo`: words of so many bits with the low byte first.
const LITTLE_16: u32 = 1 << 12;
const LITTLE_32: u32 = 2 << 12;

/// How a picture is drawn that is laid out as `info` in `bits` a pixel, itself drawn
/// in 8 bits a colour: as it is, so that no byte changes its place, where that is
/// four bytes with one of no use; else as ImageIO mostly has it. And where red, green
/// and blue are then.
fn layout(info: u32, bits: usize) -> (u32, [usize; 3]) {
    // (The bits say more: whether they are floating point numbers.)
    const ALL: u32 = 0xFFFF;
    match (info & ALL, bits) {
        (SKIP_LAST, 32) => (SKIP_LAST, [0, 1, 2]),
        (SKIP_FIRST, 32) => (SKIP_FIRST, [1, 2, 3]),
        _ => (SKIP_FIRST | LITTLE_32, [2, 1, 0]),
    }
}

/// The colours a picture is drawn in.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Colours {
    /// Its own: the file's profile is the header's.
    Own,
    Srgb,
    /// HDR in its curve (H.273's 16 or 18) and BT.2020's primaries, 16 bits.
    Hdr(u16),
}

/// A file that ImageIO knows, its main picture not decoded yet.
struct Opened {
    source: Held,
    index: usize,
    /// EXIF's number for the way it is to be turned.
    orientation: i32,
    /// The width and height that the file tells of, not turned; 0 where it doesn't.
    size: (usize, usize),
    data: Held,
}

/// A picture that ImageIO has decoded. (`_source` and `_data` lie behind it.)
struct Shown {
    image: Held,
    width: usize,
    height: usize,
    /// EXIF's number for the way it is to be turned.
    orientation: i32,
    colours: Colours,
    _source: Held,
    _data: Held,
}

impl Opened {
    /// The file `data`, which outlives it.
    fn of(data: &[u8]) -> Result<Opened, String> {
        // SAFETY: Apple's functions as its headers have them; what "Create" and "Copy"
        // give is held, what "Get" gives only looked at.
        unsafe {
            let bytes = Held::new(CFDataCreateWithBytesNoCopy(null(), data.as_ptr(), data.len() as isize, kCFAllocatorNull), "no memory for it")?;
            let source = Held::new(CGImageSourceCreateWithData(bytes.0, null()), "not a file it knows")?;
            let index = CGImageSourceGetPrimaryImageIndex(source.0);
            // (Asked before the picture is, which may be asked for as HDR.)
            let mut said = [1i32, 0, 0];
            if let Ok(all) = Held::new(CGImageSourceCopyPropertiesAtIndex(source.0, index, null()), "") {
                for (key, to) in [kCGImagePropertyOrientation, kCGImagePropertyPixelWidth, kCGImagePropertyPixelHeight].into_iter().zip(&mut said) {
                    let number = CFDictionaryGetValue(all.0, key);
                    const INT: isize = 9;
                    if !number.is_null() {
                        CFNumberGetValue(number, INT, (&raw mut *to).cast());
                    }
                }
            }
            let [orientation, w, h] = said;
            Ok(Opened { source, index, orientation, size: (w.max(0) as usize, h.max(0) as usize), data: bytes })
        }
    }

    /// The upright picture's size by what the file tells ImageIO.
    fn upright(&self) -> (usize, usize) {
        turned(Place::whole(self.size.0, self.size.1), self.orientation).size
    }

    /// Its picture, decoded: this is what takes the time and the memory.
    fn shown(self, colours: Colours) -> Result<Shown, String> {
        let Opened { source, index, orientation, data, .. } = self;
        // SAFETY: as in `of`.
        unsafe {
            let mut colours = colours;
            let mut options = vec![(kCGImageSourceShouldCacheImmediately, kCFBooleanTrue)];
            if let Colours::Hdr(_) = colours {
                // (macOS 14's.)
                match (constant(c"kCGImageSourceDecodeRequest"), constant(c"kCGImageSourceDecodeToHDR")) {
                    (Some(request), Some(hdr)) => options.push((request, hdr)),
                    _ => colours = Colours::Srgb,
                }
            }
            let (keys, values): (Vec<Ref>, Vec<Ref>) = options.into_iter().unzip();
            let options = CFDictionaryCreate(
                null(),
                keys.as_ptr(),
                values.as_ptr(),
                keys.len() as isize,
                &raw const kCFTypeDictionaryKeyCallBacks,
                &raw const kCFTypeDictionaryValueCallBacks,
            );
            let options = Held::new(options, "no memory for it")?;
            let image = Held::new(CGImageSourceCreateImageAtIndex(source.0, index, options.0), "it can't decode the picture")?;
            let (width, height) = (CGImageGetWidth(image.0), CGImageGetHeight(image.0));
            if width == 0 || height == 0 {
                return Err("the picture has no pixels".to_string());
            }
            Ok(Shown { image, width, height, orientation, colours, _source: source, _data: data })
        }
    }
}

impl Shown {
    /// Where its pixels go, by EXIF's number.
    fn by_orientation(&self) -> Place {
        turned(Place::whole(self.width, self.height), self.orientation)
    }

    /// Where its pixels go in the upright picture that a HEIC's boxes describe, and
    /// its first pixel's column and row there: as it is coded, or with the crop
    /// done, or all done. (Where the sizes don't tell, it is as coded: only a
    /// thumbnail is said to be turned.)
    fn place(&self, coded: (usize, usize), place: Place) -> Result<(Place, usize, usize), String> {
        let have = (self.width, self.height);
        let [left, top, right, bottom] = place.crop;
        if have == coded {
            Ok((place, 0, 0))
        } else if have == (right - left, bottom - top) {
            Ok((place, left, top))
        } else if have == place.size {
            Ok((Place::whole(have.0, have.1), 0, 0))
        } else {
            Err(format!("a picture of {} x {} where the file says {} x {}", have.0, have.1, place.size.0, place.size.1))
        }
    }

    /// Draw it into `out`, as `place` says of the picture whose column `left` and row
    /// `top` its first pixel is.
    fn draw(&self, (place, left, top): (Place, usize, usize), out: &mut [u8], cancel: &AtomicI32, rows: &dyn RowsDone) -> Result<(), Stopped> {
        let failed = |why: &str| Stopped::Failed(why.to_string());
        let (w, h) = (self.width, self.height);
        assert!(out.len() == place.size.0 * place.size.1 * 3);
        // SAFETY: as in `Opened::of`; the context's memory `part` is there as long as it, holds
        // `n` rows of `stride` bytes and is only read between two drawings; each thread has
        // rows of its own to `put`.
        unsafe {
            let named = |name: Ref| Held::new(CGColorSpaceCreateWithName(name), "a colour space is missing").map_err(Stopped::Failed);
            let made;
            let (space, light) = match self.colours {
                Colours::Own => {
                    const RGB: c_int = 1;
                    let own = CGImageGetColorSpace(self.image.0);
                    if own.is_null() || CGColorSpaceGetModel(own) != RGB {
                        return Err(failed("its colours aren't red, green and blue"));
                    }
                    (own, None)
                }
                Colours::Srgb => {
                    made = named(kCGColorSpaceSRGB)?;
                    (made.0, None)
                }
                Colours::Hdr(curve) => {
                    let name = if curve == 18 { c"kCGColorSpaceITUR_2100_HLG" } else { c"kCGColorSpaceITUR_2100_PQ" };
                    made = named(constant(name).ok_or_else(|| failed("a colour space is missing"))?)?;
                    (made.0, Some(Light::new(9, curve)))
                }
            };
            let (deep, (info, at)) = match light {
                Some(_) => (true, (SKIP_LAST | LITTLE_16, [0; 3])),
                None => (false, layout(CGImageGetBitmapInfo(self.image.0), CGImageGetBitsPerPixel(self.image.0))),
            };
            let (bits, stride) = if deep { (16, 8 * w) } else { (8, 4 * w) };
            // (The context has its memory from the system, which gives it zeroed as it is written.)
            let context = |n: usize| Held::new(CGBitmapContextCreate(null_mut(), w, n, bits, stride, space, info), "it can't draw in these colours");
            // (No plan counts these 4 bytes a pixel, 8 with HDR: so they are taken only where
            // twice as much is left beside all that is promised, and else by parts, as planned.
            // One drawing can't be stopped: a cancel waits for its end then.)
            let mut n = h;
            let whole = if crate::sys::could_have(2 * (stride * h) as u64) { context(h).ok() } else { None };
            let context = match whole {
                Some(context) => context,
                None => {
                    n = ROWS.min(h);
                    context(n).map_err(Stopped::Failed)?
                }
            };
            let part = Drawn(CGBitmapContextGetData(context.0));
            if part.0.is_null() {
                return Err(Stopped::Memory);
            }
            CGContextSetInterpolationQuality(context.0, 1); // none
            // `CGImageAlphaInfo` 0, 5 and 6: nothing shows through.
            let opaque = matches!(CGImageGetAlphaInfo(self.image.0), 0 | SKIP_LAST | SKIP_FIRST);
            let canvas = Canvas::new(out, place);
            for y0 in (0..h).step_by(n) {
                if cancel.load(Ordering::Acquire) != 0 {
                    return Err(Stopped::Cancelled);
                }
                if !opaque {
                    // (Transparency is laid on white.)
                    CGContextSetRGBFillColor(context.0, 1.0, 1.0, 1.0, 1.0);
                    CGContextFillRect(context.0, Rect { at: [0.0; 2], size: [w as f64, n as f64] });
                }
                // (A context's rows count from below.)
                let below = (n + y0) as f64 - h as f64;
                CGContextDrawImage(context.0, Rect { at: [0.0, below], size: [w as f64, h as f64] }, self.image.0);
                let shown = n.min(h - y0);
                let line = |y: usize, to: &mut [u8]| {
                    // (Read anew each time: the context has written it since. Core Graphics lays its
                    // rows out on 16 bytes at least, as numbers of 16 bits ask for.)
                    let row = part.at((y - top - y0) * stride);
                    match &light {
                        Some(light) => light.rgb(std::slice::from_raw_parts(row.cast::<u16>(), 4 * w), 4, to),
                        None => {
                            let row = std::slice::from_raw_parts(row, 4 * w);
                            // (Each a loop of its own, which the compiler makes a vector's.)
                            match at {
                                [2, 1, 0] => in_order::<2, 1, 0>(row, to),
                                [1, 2, 3] => in_order::<1, 2, 3>(row, to),
                                _ => in_order::<0, 1, 2>(row, to),
                            }
                        }
                    }
                };
                // Several threads, as the pages of the frame are new and it is all the memory's work.
                const BAND: usize = 64;
                let workers = workers_for(w * shown, 1 << 19);
                spread_apart(shown.div_ceil(BAND), workers, &|k| {
                    let from = top + y0 + k * BAND;
                    canvas.put(left..left + w, from..(from + BAND).min(top + y0 + shown), line);
                });
                if place.row[2] == 1 {
                    let upto = (place.row[0] + (top + y0 + shown) as isize).clamp(0, place.size.1 as isize);
                    rows.rows_done(upto as u32);
                }
            }
        }
        Ok(())
    }
}

/// What a context has drawn, for several threads to read.
#[derive(Clone, Copy)]
struct Drawn(*const u8);

// SAFETY: nobody draws while it is read.
unsafe impl Sync for Drawn {}

impl Drawn {
    /// # Safety
    /// `offset` lies inside the context's memory.
    unsafe fn at(&self, offset: usize) -> *const u8 {
        // SAFETY: the caller's word.
        unsafe { self.0.add(offset) }
    }
}

/// Pixels of four bytes, with red, green and blue at `R`, `G` and `B`.
fn in_order<const R: usize, const G: usize, const B: usize>(from: &[u8], to: &mut [u8]) {
    for (to, px) in to.chunks_exact_mut(3).zip(from.chunks_exact(4)) {
        to.copy_from_slice(&[px[R], px[G], px[B]]);
    }
}

/// `p`, turned by EXIF's orientation.
fn turned(p: Place, orientation: i32) -> Place {
    const TOP_BOTTOM: u8 = 0;
    const LEFT_RIGHT: u8 = 1;
    match orientation {
        2 => p.mirrored(LEFT_RIGHT),
        3 => p.quarter().quarter(),
        4 => p.mirrored(TOP_BOTTOM),
        5 => p.quarter().mirrored(TOP_BOTTOM),
        6 => p.quarter().quarter().quarter(),
        7 => p.quarter().mirrored(LEFT_RIGHT),
        8 => p.quarter(),
        _ => p,
    }
}

enum Stopped {
    Cancelled,
    Memory,
    Failed(String),
}

impl Stopped {
    fn error(self) -> Error {
        match self {
            Stopped::Cancelled => Error::cancelled(),
            Stopped::Memory => Error::memory(messages::NO_MEMORY_TO_READ),
            Stopped::Failed(why) => failed(why),
        }
    }
}

fn failed(why: String) -> Error {
    heic_unreadable(vec![format!("{NAME}: {why}")])
}

/// Nobody could read a HEIC file; `said` has their words.
pub(super) fn heic_unreadable(said: Vec<String>) -> Error {
    Error::unreadable(messages::unreadable_kind(Some("HEIC")), said).final_()
}

/// How the picture of the file `data` is to be drawn: with its own numbers where
/// the header has a `profile`: the file's, or the one that EXIF names, which ImageIO may
/// know of or not (its numbers are the same).
fn colours(data: &[u8], profile: bool) -> Colours {
    let Ok(file) = Heif::parse(data) else { return Colours::Srgb };
    let Some(id) = file.primary else { return Colours::Srgb };
    match file.nclx(id) {
        _ if profile || file.icc(id).is_some() => Colours::Own,
        Some(n) if matches!(n.transfer, 16 | 18) => Colours::Hdr(n.transfer),
        _ => Colours::Srgb,
    }
}

/// The file's picture and where its pixels go: by its boxes where this program
/// understands them (`picture`), else by what ImageIO says.
fn heic(data: &[u8], profile: bool, opened: Opened, picture: Option<&Picture>) -> Result<(Shown, (Place, usize, usize)), String> {
    ASKED.fetch_add(1, Ordering::AcqRel);
    let shown = opened.shown(colours(data, profile))?;
    let place = match picture {
        Some(p) => shown.place(p.coded(), p.place())?,
        None => (shown.by_orientation(), 0, 0),
    };
    Ok((shown, place))
}

/// A picture whose boxes foresaw it, into the frame's rows, telling `rows` as
/// they are done. `profile`: the header has one.
pub(super) fn heic_into(data: &[u8], facts: &HeicFacts, profile: bool, out: &mut [u8], cancel: &AtomicI32, rows: &dyn RowsDone) -> Result<(), Error> {
    let opened = Opened::of(data).map_err(failed)?;
    let (shown, place) = heic(data, profile, opened, Picture::read(data, None).ok().as_ref()).map_err(failed)?;
    if place.0.size != (facts.width as usize, facts.height as usize) || out.len() != place.0.size.0 * place.0.size.1 * 3 {
        return Err(failed("a picture of another size than the file says".to_string()));
    }
    shown.draw(place, out, cancel, rows).map_err(Stopped::error)
}

struct Untold;

impl RowsDone for Untold {
    fn rows_done(&self, _upto: u32) {}
    fn again(&self) {}
}

/// Bytes of a pixel as ImageIO holds it.
const HELD: usize = 4;

/// Whether there is room for a picture of this size that is decoded at open, asked
/// before it is: a look ends here. `own`: what the decoder takes besides.
fn room((width, height): (usize, usize), own: u64, budget: Budget, kind: &str) -> Result<(), Refused> {
    if width == 0 || height == 0 {
        return Err(said(format!("{NAME}: the file doesn't say how large its picture is")));
    }
    fits(width, height, budget, kind)?;
    decodes(width, height, width as u128 * height as u128 * (HELD + 3) as u128 + u128::from(own))
}

/// The refusal is the last word: no other reader takes less.
fn fits(width: usize, height: usize, budget: Budget, kind: &str) -> Result<(), Refused> {
    fits_room(width, height, HELD, budget, kind).map_err(|r| match r {
        Refused::Said(why) => Refused::Error(Error::too_big(why).final_()),
        r => r,
    })
}

/// `shown` upright, for those who decode at open.
fn whole(shown: &Shown, place: (Place, usize, usize), budget: Budget, kind: &str) -> Result<Decoded, Refused> {
    let (width, height) = place.0.size;
    // (It may be larger than the file said.)
    fits(width, height, budget, kind)?;
    let mut rgb = Vec::new();
    rgb.try_reserve_exact(width * height * 3).map_err(|_| Refused::Error(Error::memory(messages::NO_MEMORY_TO_READ)))?;
    rgb.resize(width * height * 3, 0);
    shown.draw(place, &mut rgb, &AtomicI32::new(0), &Untold).map_err(|s| match s {
        Stopped::Failed(why) => said(format!("{NAME}: {why}")),
        s => Refused::Error(s.error()),
    })?;
    Ok(Decoded { width, height, channels: 3, samples: Samples::U8(rgb), warning: None })
}

/// Any other picture, at open, and its label ("HEIC").
pub(super) fn heic_at_open(data: &[u8], header: &Header, budget: Budget) -> Result<(Decoded, String), Error> {
    let kind = super::heif::kind_from_ext(&crate::sniff::extension(&header.file)).unwrap_or("HEIC");
    let refused = |r| match r {
        Refused::Said(why) => heic_unreadable(vec![why]),
        Refused::Error(e) => e,
        Refused::Unidentified => Error::internal("unidentified"),
    };
    let opened = Opened::of(data).map_err(failed)?;
    let picture = Picture::read(data, None).ok();
    let (w, h) = picture.as_ref().map_or_else(|| opened.upright(), Picture::size);
    room((w, h), decoder_memory(Heif::parse(data).ok().as_ref(), w, h), budget, kind).map_err(refused)?;
    let (shown, place) = heic(data, header.icc.is_some(), opened, picture.as_ref()).map_err(failed)?;
    let decoded = whole(&shown, place, budget, kind).map_err(refused)?;
    Ok((decoded, kind.to_string()))
}

/// A camera RAW, and its `how`.
pub(super) fn read_raw(data: &[u8], _ext: &str, budget: Budget) -> Result<(Decoded, String), Refused> {
    const KIND: &str = "camera RAW";
    let failed = |why: String| said(format!("{NAME}: {why}"));
    let opened = Opened::of(data).map_err(failed)?;
    room(opened.upright(), 0, budget, KIND)?;
    let shown = opened.shown(Colours::Srgb).map_err(failed)?;
    let place = (shown.by_orientation(), 0, 0);
    Ok((whole(&shown, place, budget, KIND)?, format!("{KIND} via {NAME}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// EXIF's eight numbers as the engine's own code for them has it.
    #[test]
    fn a_picture_is_turned_as_exif_says() {
        let (w, h) = (3, 2);
        for orientation in 1..=8 {
            let p = turned(Place::whole(w, h), orientation);
            for y in 0..h {
                for x in 0..w {
                    let (uy, ux) = crate::sink::upright_at(orientation as u8, y as u32, x as u32, w as u32, h as u32);
                    assert_eq!(p.at(x, y), (ux as isize, uy as isize), "{orientation}");
                }
            }
        }
    }
}
