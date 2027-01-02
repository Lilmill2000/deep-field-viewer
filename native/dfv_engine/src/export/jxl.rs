//! JPEG XL (PHASE5_DESIGN 5.3, P5-12): libjxl as Python calls it
//! (`imagecodecs.jpegxl_encode` with `formats.jxl_settings`): 8-bit RGB said
//! to be sRGB, no profile, no ppi, a bare codestream; at quality 100 without
//! loss. The same libjxl with the same settings: without loss the file is
//! Python's, byte for byte, given the same pixels. With loss it often is
//! not: libjxl's choices hang on the last bits of its floats, which differ
//! between two builds of it (and between two CPUs with one build).
//!
//! libjxl is not handed the picture but fetches it (`JxlEncoderAddChunkedFrame`),
//! about 2048 x 2048 pixels at a time and from the top down, reading the
//! frame's own rows: no copy of a large picture is made, a crop is read in
//! place, and the encode follows a load that is still running (`Source`). It writes
//! the file as it goes, into the `.part` file. A cancel is seen between two
//! of its tasks. (Python can't stop it: `SaveFormat::can_cancel`.)
//!
//! A picture's EXIF and XMP need a file made of boxes, with the codestream in one of
//! them. They are written here, not by libjxl: the codestream is the same either way.
//! What the format's level 5 doesn't hold (over 2^28 pixels or 2^18 on a side; more
//! than 12 bits without loss) libjxl puts in boxes itself, with one that says level 10.
//! It alone knows when: the first bytes it writes say it (`Sink::put`).
//!
//! The rich road's pictures have their opacity (without loss, but for one of floats
//! beside colours with loss: 16 bits) and all of their 16 bits or floats. Those are
//! light, 1 is white, and the file says so.

use std::ffi::{c_int, c_void};
use std::fs::File;
use std::io::{self, SeekFrom};
use std::mem::zeroed;
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicI32, AtomicU32, AtomicU64, Ordering};

use crate::clib::jxl::*;
use crate::error::Error;
use crate::export::extra::Out;
use crate::export::follow::Source;
use crate::export::formats::{jxl_distance, JXL_EFFORT, JXL_LOSSLESS_EFFORT};
use crate::export::geometry::View;
use crate::export::jpeg::{is_cancelled, refusal, Stop};
use crate::export::progress::Told;
use crate::export::{target, Refusal};
use crate::jxl::{Memory, Workers};
use crate::messages;

/// How a picture is encoded (`formats.jxl_settings`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    /// None: without loss.
    pub distance: Option<f32>,
    pub effort: i64,
}

impl Settings {
    pub fn new(quality: i64, lossless: bool) -> Settings {
        let quality = quality.clamp(1, 100);
        if lossless || quality >= 100 {
            Settings { distance: None, effort: JXL_LOSSLESS_EFFORT }
        } else {
            Settings { distance: Some(jxl_distance(quality) as f32), effort: JXL_EFFORT }
        }
    }

    /// `new`, or with `own` of cjxl's own quality (`JxlEncoderDistanceFromQuality`), whose
    /// 100 is without loss too.
    pub fn asked(quality: i64, own: bool, lossless: bool) -> Settings {
        let mut settings = Settings::new(quality, lossless);
        if let (true, Some(distance)) = (own, &mut settings.distance) {
            let q = quality.max(1) as f32;
            *distance = if q >= 30.0 { 0.1 + (100.0 - q) * 0.09 } else { 53.0 / 3000.0 * q * q - 23.0 / 20.0 * q + 25.0 };
        }
        settings
    }
}

/// Write `pixels` as a JPEG XL file to `part` (a long path). Nothing is left
/// of it after a failure or a cancel.
/// `most`: the memory libjxl may take, beside the picture.
pub fn write(part: &Path, pixels: &View, settings: Settings, threads: usize, most: u64, cancel: &AtomicI32) -> Result<(), Refusal> {
    write_from(part, pixels, settings, &[], threads, most, cancel, &|_| ()).map_err(|stop| refusal(stop, cancel))
}

/// `write`, from a picture that may still be loading, with the boxes `details`
/// (`meta::wrap::jxl`).
#[allow(clippy::too_many_arguments)]
pub(super) fn write_from(
    part: &Path,
    pixels: &dyn Source,
    settings: Settings,
    details: &[u8],
    threads: usize,
    most: u64,
    cancel: &AtomicI32,
    told: Told,
) -> Result<(), Stop> {
    if is_cancelled(cancel) {
        return Err(Stop::Cancelled);
    }
    let mut file = File::create(part).map_err(Stop::Io)?;
    let written = encode(&mut file, pixels, settings, details, threads, most, cancel, told);
    // (The handle is closed before the file is removed.)
    drop(file);
    written.inspect_err(|_| target::remove(part))
}

/// How a file of boxes begins: what it is, and by which version of the format.
const BOXES: &[u8; 32] = b"\0\0\0\x0CJXL \r\n\x87\n\0\0\0\x14ftypjxl \0\0\0\0jxl ";
/// How a codestream begins.
const BARE: &[u8; 2] = b"\xFF\x0A";

/// The picture as libjxl fetches it, and why it was refused. Only the thread
/// that encodes calls back here, one call at a time.
struct Fetch<'a> {
    pixels: &'a dyn Source,
    cancel: &'a AtomicI32,
    threads: usize,
    done: &'a Chunks<'a>,
    /// The first row of every piece that libjxl still reads, by its address.
    held: Vec<(*const c_void, u32)>,
    stop: Option<Stop>,
}

/// How far libjxl is. It fetches the picture in pieces and works through each in
/// steps of many tasks, which are counted; how many a piece has isn't known
/// before, but it goes by its size (`TASKS`).
struct Chunks<'a> {
    told: Told<'a>,
    /// Pixels of the picture, those of the pieces before this one, and its own.
    all: f64,
    before: AtomicU64,
    this: AtomicU64,
    tasks: AtomicU32,
    /// Tasks for each million pixels.
    each: f64,
}

/// Tasks for a million pixels, with loss and without (counted, 2026-12-22).
const TASKS: (f64, f64) = (100.0, 100.0);

impl Chunks<'_> {
    fn begin(&self, pixels: u64) {
        self.before.fetch_add(self.this.swap(pixels, Ordering::Relaxed), Ordering::Relaxed);
        self.tasks.store(0, Ordering::Relaxed);
        (self.told)(self.before.load(Ordering::Relaxed) as f64 / self.all);
    }

    fn task(&self) {
        let tasks = self.tasks.fetch_add(1, Ordering::Relaxed) + 1;
        let this = self.this.load(Ordering::Relaxed) as f64;
        let share = (tasks as f64 / (self.each * this / 1e6)).min(1.0);
        (self.told)((self.before.load(Ordering::Relaxed) as f64 + this * share) / self.all);
    }
}

unsafe extern "C" fn format(user: *mut c_void, format: *mut PixelFormat) {
    // SAFETY: as `data_at`; libjxl's own struct to fill in.
    unsafe {
        let shape = (*(user as *const Fetch)).pixels.shape();
        let data_type = match shape.bits {
            8 => TYPE_UINT8,
            16 => TYPE_UINT16,
            _ => TYPE_FLOAT,
        };
        *format = PixelFormat { num_channels: shape.channels as u32, data_type, endianness: 0, align: 0 };
    }
}

/// The rows of the rectangle in place, once they have been loaded.
unsafe extern "C" fn data_at(user: *mut c_void, x: usize, y: usize, w: usize, h: usize, row_offset: *mut usize) -> *const c_void {
    // SAFETY: `user` is the `Fetch` of the encode under way, used by one
    // thread at a time; libjxl gives a place for the row offset.
    let (fetch, row_offset) = unsafe { (&mut *(user as *mut Fetch), &mut *row_offset) };
    let (pixels, y0, y1) = (fetch.pixels, y as u32, (y + h) as u32);
    if h == 0 || y + h > pixels.height() as usize || x + w > pixels.width() as usize {
        return null();
    }
    // (It fetches from the top down.)
    pixels.passed(fetch.held.iter().map(|h| h.1).fold(y0, u32::min));
    if let Err(e) = pixels.fetch(y0, y1, fetch.threads) {
        fetch.stop = Some(Stop::Core(e));
        return null();
    }
    loop {
        if is_cancelled(fetch.cancel) {
            fetch.stop = Some(Stop::Cancelled);
            return null();
        }
        if pixels.ready(y0, y1) {
            break;
        }
        if let Err(stop) = pixels.wait() {
            fetch.stop = Some(stop);
            return null();
        }
    }
    fetch.done.begin(w as u64 * h as u64);
    *row_offset = pixels.stride();
    let data = pixels.rows(y0, y1)[x * pixels.shape().size()..].as_ptr().cast();
    fetch.held.push((data, y0));
    data
}

/// There are no further channels.
unsafe extern "C" fn no_data_at(_: *mut c_void, _: usize, _: usize, _: usize, _: usize, _: usize, _: *mut usize) -> *const c_void {
    null()
}

unsafe extern "C" fn no_format(_: *mut c_void, _: usize, _: *mut PixelFormat) {}

unsafe extern "C" fn release(user: *mut c_void, data: *const c_void) {
    // SAFETY: as `data_at`.
    let fetch = unsafe { &mut *(user as *mut Fetch) };
    if let Some(i) = fetch.held.iter().position(|h| h.0 == data) {
        fetch.held.swap_remove(i);
    }
}

/// Where libjxl writes. After an error it gets no more room, and stops.
struct Sink<'a> {
    out: &'a mut dyn Out,
    /// Where in `out` that which libjxl writes begins.
    from: u64,
    /// The boxes with the picture's details; none: the file is libjxl's alone.
    details: &'a [u8],
    made: Made,
    room: Vec<u8>,
    error: Option<io::Error>,
}

/// What libjxl makes.
#[derive(Clone, Copy, PartialEq)]
enum Made {
    /// It has written nothing yet.
    Unknown,
    /// A codestream, which is put in a box here where there are details.
    Bare,
    /// A file of boxes.
    Boxes,
}

impl Sink<'_> {
    /// The next `n` bytes, which are in `room`.
    fn put(&mut self, n: usize) -> io::Result<()> {
        if self.made == Made::Unknown && n > 0 {
            self.begin(n)?;
        }
        self.out.write_all(&self.room[..n])
    }

    /// The first bytes have come: they say what it makes. The details stand before
    /// a codestream, where a reader finds them soonest, and behind boxes of libjxl's own.
    fn begin(&mut self, n: usize) -> io::Result<()> {
        let first = &self.room[..n];
        self.made = match (first.starts_with(BARE), first.starts_with(&BOXES[..12])) {
            (true, _) => Made::Bare,
            (_, true) => Made::Boxes,
            // (Not a word of any version so far. A file that can't be opened isn't said to be saved.)
            _ if !self.details.is_empty() => return Err(io::Error::other("libjxl's file begins in another way")),
            _ => Made::Bare,
        };
        if self.made == Made::Bare && !self.details.is_empty() {
            // The last box's length is in the 8 bytes behind its name, and known at the end.
            for part in [&BOXES[..], self.details, b"\0\0\0\x01jxlc", &[0; 8]] {
                self.out.write_all(part)?;
                self.from += part.len() as u64;
            }
        }
        Ok(())
    }

    /// libjxl has written all of it.
    fn end(&mut self) -> io::Result<()> {
        if self.details.is_empty() || self.made == Made::Unknown {
            return Ok(());
        }
        let end = self.out.seek(SeekFrom::End(0))?;
        if self.made == Made::Boxes {
            return self.out.write_all(self.details);
        }
        self.out.seek(SeekFrom::Start(self.from - 8))?;
        self.out.write_all(&(end - self.from + 16).to_be_bytes())
    }
}

unsafe extern "C" fn get_buffer(user: *mut c_void, size: *mut usize) -> *mut c_void {
    // SAFETY: `user` is the `Sink` of the encode under way, used by one
    // thread at a time; `size` is libjxl's own number.
    let (sink, size) = unsafe { (&mut *(user as *mut Sink), &mut *size) };
    if sink.room.len() < *size {
        let more = *size - sink.room.len();
        if sink.room.try_reserve_exact(more).is_err() {
            sink.error = Some(io::ErrorKind::OutOfMemory.into());
        } else {
            sink.room.resize(*size, 0);
        }
    }
    if sink.error.is_some() {
        *size = 0;
        return null_mut();
    }
    sink.room.as_mut_ptr().cast()
}

unsafe extern "C" fn release_buffer(user: *mut c_void, written: usize) {
    // SAFETY: as `get_buffer`.
    let sink = unsafe { &mut *(user as *mut Sink) };
    if sink.error.is_none() {
        sink.error = sink.put(written).err();
    }
}

unsafe extern "C" fn seek(user: *mut c_void, position: u64) {
    // SAFETY: as `get_buffer`.
    let sink = unsafe { &mut *(user as *mut Sink) };
    if sink.error.is_none() {
        sink.error = sink.out.seek(SeekFrom::Start(sink.from + position)).err();
    }
}

unsafe extern "C" fn finalized(_user: *mut c_void, _position: u64) {}

/// libjxl's encoder, let go with it.
struct Encoder(*mut c_void);

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: made by JxlEncoderCreate, and nothing uses it any more.
        unsafe { JxlEncoderDestroy(self.0) }
    }
}

/// Pixels of a picture without loss from which on libjxl doesn't hold what it
/// has packed until the end. (Its parts then lie in the file in another order,
/// which is all that differs.)
const HOLD: u64 = 100_000_000;

/// `pixels` as a JPEG XL file into `out`, from where that stands, its end: with the
/// boxes `details`, or as libjxl makes it.
#[allow(clippy::too_many_arguments)]
fn encode(
    out: &mut dyn Out,
    pixels: &dyn Source,
    settings: Settings,
    details: &[u8],
    threads: usize,
    most: u64,
    cancel: &AtomicI32,
    told: Told,
) -> Result<(), Stop> {
    let all = pixels.width() as f64 * pixels.height() as f64;
    let each = if settings.distance.is_some() { TASKS.0 } else { TASKS.1 };
    let done = Chunks { told, all, before: AtomicU64::new(0), this: AtomicU64::new(0), tasks: AtomicU32::new(0), each };
    let mut fetch = Fetch { pixels, cancel, threads: threads.max(1), done: &done, held: Vec::new(), stop: None };
    let from = out.stream_position().map_err(Stop::Io)?;
    let mut sink = Sink { out, from, details, made: Made::Unknown, room: Vec::new(), error: None };
    // SAFETY: reads a counter.
    let thrown = || unsafe { dfv_jxl_caught() };
    let before = thrown();
    // (Whether there is room was asked before: `export`, steps 9 to 12.)
    let memory = Memory::new(most as usize);
    let task = || done.task();
    let encoded = run(&mut fetch, &mut sink, settings, &memory, &Workers { most: threads.max(1), cancel, done: Some(&task), own: false });
    if let Some(stop) = fetch.stop {
        return Err(stop);
    }
    if is_cancelled(cancel) {
        return Err(Stop::Cancelled);
    }
    if let Some(e) = sink.error {
        return Err(Stop::Io(e));
    }
    encoded.map_err(|(call, status)| {
        // (What libjxl throws is std::bad_alloc.)
        if status == ENC_ERR_OOM || memory.refused() || thrown() != before {
            Stop::Words(Error::memory(messages::NO_MEMORY_SAVE))
        } else {
            Stop::Words(Error::value(format!("{call} failed (libjxl's error {status})")))
        }
    })?;
    sink.end().map_err(Stop::Io)?;
    told(1.0);
    Ok(())
}

/// libjxl's effort and predictor (Select) for floats of which some are `far_out`.
const FAR_OUT: (i64, i64) = (5, 4);

/// Whether some of the floats `pixels` have a sign, or are 2 or more.
fn far_out(pixels: &dyn Source) -> bool {
    let line = pixels.width() as usize * pixels.shape().size();
    (0..pixels.height()).any(|y| pixels.rows(y, y + 1)[..line].iter().skip(3).step_by(4).any(|b| *b >= 0x40))
}

/// The calls, as imagecodecs makes them, up to the first that fails: its name
/// and libjxl's error.
fn run(fetch: &mut Fetch, sink: &mut Sink, settings: Settings, memory: &Memory, workers: &Workers) -> Result<(), (&'static str, c_int)> {
    let runner = workers.runner();
    let (width, height) = (fetch.pixels.width(), fetch.pixels.height());
    // SAFETY: the calls in the order encode.h gives. The encoder goes before
    // `memory`, `runner`, `fetch` and `sink`, which it was given (libjxl
    // copies the manager itself); the numbers of the two structs are plain, and set by libjxl's own functions.
    unsafe {
        let enc = Encoder(JxlEncoderCreate(&memory.manager()));
        if enc.0.is_null() {
            return Err(("JxlEncoderCreate", ENC_ERR_OOM));
        }
        let ok = |status: c_int, call| if status == ENC_SUCCESS { Ok(()) } else { Err((call, JxlEncoderGetError(enc.0))) };
        ok(JxlEncoderSetParallelRunner(enc.0, &runner), "JxlEncoderSetParallelRunner")?;
        let output = OutputProcessor {
            user: sink as *mut Sink as *mut c_void,
            get_buffer,
            release_buffer,
            seek,
            set_finalized_position: finalized,
        };
        ok(JxlEncoderSetOutputProcessor(enc.0, output), "JxlEncoderSetOutputProcessor")?;
        let mut info: BasicInfo = zeroed();
        JxlEncoderInitBasicInfo(&mut info);
        let shape = fetch.pixels.shape();
        let (bits, exponent) = (shape.bits as u32, if shape.bits == 32 { 8 } else { 0 });
        (info.xsize, info.ysize, info.bits_per_sample, info.exponent_bits_per_sample) = (width, height, bits, exponent);
        info.uses_original_profile = settings.distance.is_none() as c_int;
        if shape.channels == 4 {
            // (Floats fail as below. Beside colours with loss, 16 bits are as good.)
            let cover = if settings.distance.is_some() { (bits.min(16), 0) } else { (bits, exponent) };
            (info.num_extra_channels, (info.alpha_bits, info.alpha_exponent_bits)) = (1, cover);
        }
        ok(JxlEncoderSetBasicInfo(enc.0, &info), "JxlEncoderSetBasicInfo")?;
        let mut srgb: ColorEncoding = zeroed();
        JxlColorEncodingSetToSRGB(&mut srgb, 0);
        if exponent > 0 {
            srgb.transfer_function = TRANSFER_LINEAR;
        }
        ok(JxlEncoderSetColorEncoding(enc.0, &srgb), "JxlEncoderSetColorEncoding")?;
        let frame = JxlEncoderFrameSettingsCreate(enc.0, null());
        if frame.is_null() {
            return Err(("JxlEncoderFrameSettingsCreate", ENC_ERR_OOM));
        }
        // (libjxl fails where a float's bits and those of its neighbours are too far apart
        // as whole numbers, as one below 0 is from all others, and one of 2 or more from 0;
        // not so when set like this.)
        let far = settings.distance.is_none() && exponent > 0 && far_out(fetch.pixels);
        let effort = if far { FAR_OUT.0 } else { settings.effort };
        ok(JxlEncoderFrameSettingsSetOption(frame, FRAME_SETTING_EFFORT, effort), "JxlEncoderFrameSettingsSetOption")?;
        if far {
            ok(JxlEncoderFrameSettingsSetOption(frame, FRAME_SETTING_MODULAR_PREDICTOR, FAR_OUT.1), "JxlEncoderFrameSettingsSetOption")?;
        }
        if settings.distance.is_none() && width as u64 * height as u64 > HOLD {
            ok(JxlEncoderFrameSettingsSetOption(frame, FRAME_SETTING_OUTPUT_MODE, 1), "JxlEncoderFrameSettingsSetOption")?;
        }
        if settings.distance.is_some() && shape.channels == 4 {
            // (With the colours libjxl would halve the opacity: at quality 17 and below.)
            ok(JxlEncoderFrameSettingsSetOption(frame, FRAME_SETTING_RESAMPLING, 1), "JxlEncoderFrameSettingsSetOption")?;
        }
        match settings.distance {
            Some(distance) => ok(JxlEncoderSetFrameDistance(frame, distance), "JxlEncoderSetFrameDistance")?,
            None => ok(JxlEncoderSetFrameLossless(frame, 1), "JxlEncoderSetFrameLossless")?,
        }
        let input = ChunkedInput {
            user: fetch as *mut Fetch as *mut c_void,
            format,
            data_at,
            extra_format: no_format,
            extra_data_at: no_data_at,
            release,
        };
        ok(JxlEncoderAddChunkedFrame(frame, 1, input), "JxlEncoderAddChunkedFrame")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Error as IoError, Seek, Write};
    use std::sync::Mutex;

    const W: usize = 2500;
    const H: usize = 4200;
    const PLENTY: u64 = 64 << 30;

    fn pixels() -> Vec<u8> {
        (0..W * H * 3).map(|i| ((i / 3 % W) / 10 + (i % 3) * 7 + (i * i) % 5) as u8).collect()
    }

    /// A disk with room for `left` more bytes.
    struct Full(Cursor<Vec<u8>>, usize);

    impl Write for Full {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.1 = self.1.checked_sub(b.len()).ok_or_else(|| IoError::from(std::io::ErrorKind::StorageFull))?;
            self.0.write(b)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Seek for Full {
        fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
            self.0.seek(to)
        }
    }

    #[test]
    fn a_full_disk_is_said_and_rows_are_counted() {
        let px = pixels();
        let view = View { data: &px, stride: W * 3, w: W as u32, h: H as u32 };
        let never = AtomicI32::new(0);
        for settings in [Settings::new(90, false), Settings::new(90, true)] {
            let rows = Mutex::new(Vec::new());
            let mut whole = Cursor::new(Vec::new());
            encode(&mut whole, &view, settings, &[], 4, PLENTY, &never, &|x| rows.lock().unwrap().push(x)).unwrap_or_else(|_| panic!("{settings:?}"));
            let rows = rows.into_inner().unwrap();
            assert!(rows.len() > 2 && rows.last() == Some(&1.0), "{rows:?}");
            let size = whole.into_inner().len();
            for room in [0, 1, size / 2, size - 1] {
                for details in [&[][..], b"\0\0\0\x0Cxml <a/>"] {
                    match encode(&mut Full(Cursor::new(Vec::new()), room), &view, settings, details, 4, PLENTY, &never, &|_| ()) {
                        Err(Stop::Io(e)) => assert_eq!(e.kind(), std::io::ErrorKind::StorageFull),
                        _ => panic!("{settings:?}: a disk with {room} bytes held {size}"),
                    }
                }
            }
        }
    }

    #[test]
    fn settings_are_python_s() {
        let lossless = Settings { distance: None, effort: 3 };
        assert_eq!([Settings::new(100, false), Settings::new(50, true), Settings::new(400, false)], [lossless; 3]);
        assert_eq!(Settings::new(90, false), Settings { distance: Some(1.05), effort: 5 });
    }
}
