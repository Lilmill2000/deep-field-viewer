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

use std::ffi::{c_int, c_void};
use std::fs::File;
use std::io::SeekFrom;
use std::mem::zeroed;
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::atomic::AtomicI32;

use crate::clib::jxl::*;
use crate::error::Error;
use crate::export::extra::Out;
use crate::export::follow::Source;
use crate::export::formats::{jxl_distance, JXL_EFFORT, JXL_LOSSLESS_EFFORT};
use crate::export::geometry::View;
use crate::export::jpeg::{is_cancelled, refusal, Stop};
use crate::export::{target, Refusal};
use crate::jxl::{Memory, Workers};
use crate::messages;

/// Told how many rows are done, for a progress bar.
pub type RowsDone<'a> = &'a (dyn Fn(u32) + Sync);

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
}

/// Write `pixels` as a JPEG XL file to `part` (a long path). Nothing is left
/// of it after a failure or a cancel.
/// `most`: the memory libjxl may take, beside the picture.
pub fn write(part: &Path, pixels: &View, settings: Settings, threads: usize, most: u64, cancel: &AtomicI32) -> Result<(), Refusal> {
    write_from(part, pixels, settings, threads, most, cancel, &|_| ()).map_err(|stop| refusal(stop, cancel))
}

/// `write`, from a picture that may still be loading.
pub(super) fn write_from(
    part: &Path,
    pixels: &dyn Source,
    settings: Settings,
    threads: usize,
    most: u64,
    cancel: &AtomicI32,
    rows_done: RowsDone,
) -> Result<(), Stop> {
    if is_cancelled(cancel) {
        return Err(Stop::Cancelled);
    }
    let mut file = File::create(part).map_err(Stop::Io)?;
    let written = encode(&mut file, pixels, settings, threads, most, cancel, rows_done);
    // (The handle is closed before the file is removed.)
    drop(file);
    written.inspect_err(|_| target::remove(part))
}

/// The picture as libjxl fetches it, and why it was refused. Only the thread
/// that encodes calls back here, one call at a time.
struct Fetch<'a> {
    pixels: &'a dyn Source,
    cancel: &'a AtomicI32,
    rows_done: RowsDone<'a>,
    stop: Option<Stop>,
}

unsafe extern "C" fn format(_user: *mut c_void, format: *mut PixelFormat) {
    // SAFETY: libjxl's own struct to fill in.
    unsafe { *format = RGB }
}

const RGB: PixelFormat = PixelFormat { num_channels: 3, data_type: TYPE_UINT8, endianness: 0, align: 0 };

/// The rows of the rectangle in place, once they have been loaded.
unsafe extern "C" fn data_at(user: *mut c_void, x: usize, y: usize, w: usize, h: usize, row_offset: *mut usize) -> *const c_void {
    // SAFETY: `user` is the `Fetch` of the encode under way, used by one
    // thread at a time; libjxl gives a place for the row offset.
    let (fetch, row_offset) = unsafe { (&mut *(user as *mut Fetch), &mut *row_offset) };
    let (pixels, y0, y1) = (fetch.pixels, y as u32, (y + h) as u32);
    if h == 0 || y + h > pixels.height() as usize || x + w > pixels.width() as usize {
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
    (fetch.rows_done)(y0);
    *row_offset = pixels.stride();
    pixels.rows(y0, y1)[x * 3..].as_ptr().cast()
}

/// There are no further channels.
unsafe extern "C" fn no_data_at(_: *mut c_void, _: usize, _: usize, _: usize, _: usize, _: usize, _: *mut usize) -> *const c_void {
    null()
}

unsafe extern "C" fn no_format(_: *mut c_void, _: usize, _: *mut PixelFormat) {}

unsafe extern "C" fn release(_user: *mut c_void, _data: *const c_void) {}

/// Where libjxl writes. After an error it gets no more room, and stops.
struct Sink<'a> {
    out: &'a mut dyn Out,
    room: Vec<u8>,
    error: Option<std::io::Error>,
}

unsafe extern "C" fn get_buffer(user: *mut c_void, size: *mut usize) -> *mut c_void {
    // SAFETY: `user` is the `Sink` of the encode under way, used by one
    // thread at a time; `size` is libjxl's own number.
    let (sink, size) = unsafe { (&mut *(user as *mut Sink), &mut *size) };
    if sink.room.len() < *size {
        let more = *size - sink.room.len();
        if sink.room.try_reserve_exact(more).is_err() {
            sink.error = Some(std::io::ErrorKind::OutOfMemory.into());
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
        sink.error = sink.out.write_all(&sink.room[..written]).err();
    }
}

unsafe extern "C" fn seek(user: *mut c_void, position: u64) {
    // SAFETY: as `get_buffer`.
    let sink = unsafe { &mut *(user as *mut Sink) };
    if sink.error.is_none() {
        sink.error = sink.out.seek(SeekFrom::Start(position)).err();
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

/// `pixels` as a JPEG XL file into `out`, which is empty.
pub(super) fn encode(
    out: &mut dyn Out,
    pixels: &dyn Source,
    settings: Settings,
    threads: usize,
    most: u64,
    cancel: &AtomicI32,
    rows_done: RowsDone,
) -> Result<(), Stop> {
    let mut fetch = Fetch { pixels, cancel, rows_done, stop: None };
    let mut sink = Sink { out, room: Vec::new(), error: None };
    // SAFETY: reads a counter.
    let thrown = || unsafe { dfv_jxl_caught() };
    let before = thrown();
    // (Whether there is room was asked before: `export`, steps 9 to 12.)
    let memory = Memory::new(most as usize);
    let done = run(&mut fetch, &mut sink, settings, &memory, &Workers { most: threads.max(1), cancel });
    if let Some(stop) = fetch.stop {
        return Err(stop);
    }
    if is_cancelled(cancel) {
        return Err(Stop::Cancelled);
    }
    if let Some(e) = sink.error {
        return Err(Stop::Io(e));
    }
    done.map_err(|(call, status)| {
        // (What libjxl throws is std::bad_alloc.)
        if status == ENC_ERR_OOM || memory.refused() || thrown() != before {
            Stop::Words(Error::memory(messages::NO_MEMORY_SAVE))
        } else {
            Stop::Words(Error::value(format!("{call} failed (libjxl's error {status})")))
        }
    })?;
    rows_done(pixels.height());
    Ok(())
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
        (info.xsize, info.ysize, info.bits_per_sample) = (width, height, 8);
        info.uses_original_profile = settings.distance.is_none() as c_int;
        ok(JxlEncoderSetBasicInfo(enc.0, &info), "JxlEncoderSetBasicInfo")?;
        let mut srgb: ColorEncoding = zeroed();
        JxlColorEncodingSetToSRGB(&mut srgb, 0);
        ok(JxlEncoderSetColorEncoding(enc.0, &srgb), "JxlEncoderSetColorEncoding")?;
        let frame = JxlEncoderFrameSettingsCreate(enc.0, null());
        if frame.is_null() {
            return Err(("JxlEncoderFrameSettingsCreate", ENC_ERR_OOM));
        }
        ok(JxlEncoderFrameSettingsSetOption(frame, FRAME_SETTING_EFFORT, settings.effort), "JxlEncoderFrameSettingsSetOption")?;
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
            encode(&mut whole, &view, settings, 4, PLENTY, &never, &|y| rows.lock().unwrap().push(y)).unwrap_or_else(|_| panic!("{settings:?}"));
            let rows = rows.into_inner().unwrap();
            assert!(rows.is_sorted() && rows.len() > 2 && rows.last() == Some(&(H as u32)), "{rows:?}");
            let size = whole.into_inner().len();
            for room in [0, 1, size / 2, size - 1] {
                match encode(&mut Full(Cursor::new(Vec::new()), room), &view, settings, 4, PLENTY, &never, &|_| ()) {
                    Err(Stop::Io(e)) => assert_eq!(e.kind(), std::io::ErrorKind::StorageFull),
                    _ => panic!("{settings:?}: a disk with {room} bytes held {size}"),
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
