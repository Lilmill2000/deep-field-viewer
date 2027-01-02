//! JPEG XR, by jxr-native (PHASE6_DESIGN 5.3), and lossy 8-bit colour by
//! Windows' own encoder on fewer than four threads, where that is the faster.
//! One of many pictures has one thread for that reason (`one_of_many`).
//!
//! The file around the picture is written here (T.832 annex A), so that what
//! is coded goes from where it was made into the file, and one place says what
//! else a file has: the profile, the resolution and the picture's details.
//!
//! A picture of greys alone is written as grey, without a profile when that is
//! sRGB. 16-bit samples stay as they are; floats, which are light, are written
//! as halves, which every reader known to us opens (of 32-bit ones Windows'
//! shows none).
//!
//! What Python wrote (formats.py `save_array`, jxrlib through imagecodecs) has
//! no profile, and at 100 is without loss as here. jxrlib halves the colour's
//! size at 50 and below, and wrote no file then of a picture 16 pixels wide or
//! less; neither encoder here does either.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use jxr_core::{ChannelLayout, EncodeRequest, EncodedCodestreams, PixelFormat, SourceImage, SourceSamples};
use jxr_native::{encode_codestreams_while, CpuCapabilities, NoMemory};

use super::pnm::{start, Picture, Values};
use super::{Out, Page};
use crate::error::Error;
use crate::export::formats::{interp, jxr_memory, NATIVE_QUALITY, Q_KNOTS};
use crate::export::{cancelled, Refusal};
use crate::messages;
use crate::meta::wrap;
use crate::rare::jp2::wave::{zeroes, Plain, SPARE};
use crate::rare::jxr as reader;
use crate::room::Room;
use crate::work::{panic_error, run_tasks};

/// JPEG XR is written on this system.
pub const READY: bool = true;

/// jxr-native's quality at the `Q_KNOTS`: where a file of a photo is as large
/// as jxrlib's at Python's setting (`formats::NATIVE_QUALITY`).
const QUALITY: [f64; 9] = [41.0, 67.0, 79.0, 85.0, 91.0, 94.0, 96.0, 98.0, 100.0];
/// And Windows' encoder's, of colour and of grey, which it codes finer.
#[cfg(windows)]
const WINDOWS_QUALITY: [[f64; 9]; 2] =
    [[0.23, 0.43, 0.58, 0.72, 0.83, 0.90, 0.93, 0.96, 1.0], [0.10, 0.28, 0.47, 0.61, 0.75, 0.86, 0.89, 0.94, 1.0]];

/// What `table`, one of these, has for the page's quality.
fn level(page: &Page, table: &[f64; 9]) -> f64 {
    // (Its own number is jxrlib's level, as the two encoders here count differently.)
    let own = NATIVE_QUALITY.iter().find(|(key, _)| *key == "jxr" && page.own_quality);
    interp(page.quality as f64, &own.map_or(Q_KNOTS, |(_, levels)| levels.map(|l| l * 100.0)), table)
}

/// The tag of a file's profile.
const PROFILE: u16 = 0x8773;
/// Rows made at a time of a picture that isn't coded as it is.
const BAND: usize = 64;
/// Pixels that are worth a thread of their own.
const SHARE: usize = 256 << 10;

/// What Windows' encoder takes beside a picture of `raw` bytes.
#[cfg(windows)]
fn windows_memory(raw: usize) -> usize {
    (8 * raw).min(70_000_000) + raw
}

/// Where so many threads work, one of many pictures is best coded by jxr-native
/// on one thread when there is one CPU for each: with loss, and without.
const ONE_EACH: [usize; 2] = [6, 12];

/// Whether a picture that is converted while others are (`batch`), with `cpus`
/// CPUs for it, is better written on one thread than on many: what that takes
/// beside the picture then, in bytes. (On Windows a lossy one always is, by
/// Windows' encoder, and so is the same file each time.)
pub fn one_of_many(width: u64, height: u64, lossless: bool, cpus: usize) -> Option<f64> {
    let raw = width * height * 3;
    let library = jxr_memory(width as f64, raw as f64, lossless, 1);
    #[cfg(windows)]
    if !lossless {
        return Some(library.max(windows_memory(raw as usize) as f64));
    }
    (!reader::several(cpus, ONE_EACH[lossless as usize])).then_some(library)
}

/// Whether the file at `path`, just written, says what its colours are. (One of
/// greys doesn't.)
pub fn tagged(path: &Path) -> bool {
    let entries = || -> io::Result<Vec<u8>> {
        let (mut file, mut at, mut n) = (File::open(path)?, [0; 4], [0; 2]);
        file.seek(SeekFrom::Start(4))?;
        file.read_exact(&mut at)?;
        file.seek(SeekFrom::Start(u32::from_le_bytes(at).into()))?;
        file.read_exact(&mut n)?;
        let mut entries = vec![0; 12 * u16::from_le_bytes(n) as usize];
        file.read_exact(&mut entries)?;
        Ok(entries)
    };
    entries().ok().is_none_or(|all| all.chunks_exact(12).any(|e| e[..2] == PROFILE.to_le_bytes()))
}

/// `colour_plan`'s words `note`, of a file that has none of the profile they tell of: one of greys, or of light (`floats`).
pub fn words_without_profile(note: &str, floats: bool) -> String {
    let base = note.trim_end_matches("tagged as sRGB").trim_end_matches([' ', ',', ';']);
    let base = base.strip_prefix("kept ").map_or_else(|| base.to_string(), |name| format!("{name} in source"));
    format!("{base}; saved as {}, without a profile", if floats { "light" } else { "grey" })
}

pub fn write(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let p = Picture::of(page, true)?;
    let lossless = page.lossless || page.quality >= 100;
    let row = p.w * p.channels;
    // What is coded, where it isn't the page's own samples.
    let (bytes, halves);
    let (format, samples, stride) = match p.samples {
        Values::U8(v) if p.channels == 4 => {
            // (RGBA of 8 bits is a layout that Windows' codec doesn't open.)
            bytes = made::<u8>(page, &p, row, &|y, to| {
                for (to, from) in to.as_chunks_mut::<4>().0.iter_mut().zip(p.row(v, y).as_chunks::<4>().0) {
                    *to = [from[2], from[1], from[0], from[3]];
                }
            })?;
            (PixelFormat::U8(ChannelLayout::Bgra), SourceSamples::U8(&bytes), row)
        }
        Values::U8(v) if grey(page, &p, v)? => {
            bytes = made::<u8>(page, &p, p.w, &|y, to| {
                for (to, from) in to.iter_mut().zip(p.row(v, y).as_chunks::<3>().0) {
                    *to = from[0];
                }
            })?;
            (PixelFormat::U8(ChannelLayout::Luma), SourceSamples::U8(&bytes), p.w)
        }
        Values::U8(v) => (PixelFormat::U8(ChannelLayout::Rgb), SourceSamples::U8(v), p.stride),
        Values::U16(v) => (PixelFormat::U16(colours(&p)), SourceSamples::U16(v), p.stride),
        Values::F32(v) => {
            halves = made::<u16>(page, &p, row, &|y, to| {
                for (to, from) in to.iter_mut().zip(p.row(v, y)) {
                    *to = half(*from);
                }
            })?;
            (PixelFormat::F16(colours(&p)), SourceSamples::F16(&halves), row)
        }
    };
    let icc = page.icc.filter(|_| !matches!(format, PixelFormat::F16(_) | PixelFormat::U8(ChannelLayout::Luma)));
    if cancelled(page.cancel) {
        return Err(Refusal::Cancelled);
    }
    #[cfg(windows)]
    if let (false, PixelFormat::U8(ChannelLayout::Rgb | ChannelLayout::Luma), SourceSamples::U8(v)) = (lossless, format, samples) {
        // (Windows' takes more memory on a large picture.)
        let raw = row * p.h as usize;
        if page.threads.min(dfv_core::api::usable_cpus()) < reader::FEW_CPUS && crate::sys::room_for(windows_memory(raw), SPARE) {
            let grey = format == PixelFormat::U8(ChannelLayout::Luma);
            let quality = level(page, &WINDOWS_QUALITY[grey as usize]) as f32;
            // (Whatever it refuses, the library may still take.)
            if let Some((id, picture)) = reader::wic::encoded(v, [p.w, p.h as usize, stride], grey, quality, page.cancel, page.rows_done) {
                return write_file(page, out, &p, id, icc, [&picture, &[]]);
            }
            if cancelled(page.cancel) {
                return Err(Refusal::Cancelled);
            }
        }
    }
    let coded = encoded(page, &p, format, samples, stride, lossless)?;
    (page.rows_done)(p.h);
    if cancelled(page.cancel) {
        return Err(Refusal::Cancelled);
    }
    write_file(page, out, &p, coded.pixel_format, icc, [&coded.primary, coded.alpha.as_deref().unwrap_or_default()])
}

fn colours(p: &Picture) -> ChannelLayout {
    if p.channels == 4 { ChannelLayout::Rgba } else { ChannelLayout::Rgb }
}

/// The nearest half, none of them endless.
fn half(v: f32) -> u16 {
    use exr::prelude::f16;
    let v = f16::from_f32(v);
    (if v.is_nan() { f16::ZERO } else { v.clamp(f16::MIN, f16::MAX) }).to_bits()
}

fn no_memory() -> Refusal {
    Refusal::Words(Error::memory(messages::NO_MEMORY_SAVE))
}

/// Rows of `n` samples, each made by `f` of its number.
fn made<T: Plain>(page: &Page, p: &Picture, n: usize, f: &(dyn Fn(u32, &mut [T]) + Sync)) -> Result<Vec<T>, Refusal> {
    let mut all = zeroes::<T>(n * p.h as usize).ok_or_else(no_memory)?;
    let bands: Vec<_> = all.chunks_mut(n * BAND).map(Mutex::new).collect();
    let threads = (p.w * p.h as usize).div_ceil(SHARE).min(page.threads.max(1));
    let done = run_tasks(bands.len(), threads, page.cancel, |k| {
        let mut band = bands[k].lock().unwrap_or_else(|p| p.into_inner());
        for (y, to) in band.chunks_exact_mut(n).enumerate() {
            f((k * BAND + y) as u32, to);
        }
        Ok(())
    });
    drop(bands);
    match done {
        Ok(()) => Ok(all),
        Err(_) if cancelled(page.cancel) => Err(Refusal::Cancelled),
        Err(e) => Err(Refusal::Words(e)),
    }
}

/// Whether the picture has only greys, and they are what a grey file without a
/// profile is taken to hold.
fn grey(page: &Page, p: &Picture, v: &[u8]) -> Result<bool, Refusal> {
    let grey = |y: u32| p.row(v, y).as_chunks::<3>().0.iter().fold(0, |any, s| any | (s[0] ^ s[1]) | (s[0] ^ s[2])) == 0;
    // (Most colour pictures say so in their first rows.)
    if !(0..p.h.min(8)).all(grey) {
        return Ok(false);
    }
    if let Some(icc) = page.icc {
        if !crate::colour::profile_is_srgb(icc).map_err(Refusal::Words)? {
            return Ok(false);
        }
    }
    let other = AtomicBool::new(false);
    let bands = (p.h as usize).div_ceil(BAND);
    let threads = (p.w * p.h as usize).div_ceil(SHARE).min(page.threads.max(1));
    crate::work::spread(bands, threads, |k| {
        let rows = (k * BAND) as u32..((k + 1) * BAND).min(p.h as usize) as u32;
        if !other.load(Ordering::Relaxed) && !rows.into_iter().all(grey) {
            other.store(true, Ordering::Relaxed);
        }
    });
    Ok(!other.into_inner())
}

/// The picture coded by jxr-native. (It can't say how far it is: PHASE6_DESIGN
/// 5.3.)
fn encoded(
    page: &Page,
    p: &Picture,
    format: PixelFormat,
    samples: SourceSamples,
    stride: usize,
    lossless: bool,
) -> Result<EncodedCodestreams, Refusal> {
    let threads = page.threads.clamp(1, dfv_core::api::pool_threads());
    let deep = if matches!(samples, SourceSamples::U8(_)) { 1 } else { 2 };
    let raw = stride.min(p.w * 4) * p.h as usize * deep;
    // (The library takes large blocks without asking: a refused one would end the program.)
    let room = |threads| Some((threads, Room::now(jxr_memory(p.w as f64, raw as f64, lossless, threads) as u64 + SPARE as u64)?));
    let Some((threads, _promised)) = room(threads).or_else(|| room(1)) else { return Err(no_memory()) };
    let quality = level(page, &QUALITY).round() as u8;
    let request = if lossless { EncodeRequest::lossless() } else { EncodeRequest::quality(quality) };
    let run = |cpu| {
        let image = SourceImage::new(p.w as u32, p.h, format, samples)?.with_row_stride(stride)?;
        encode_codestreams_while(&image, &request, cpu, &|| !cancelled(page.cancel))
    };
    let cpu = CpuCapabilities::detect();
    let done = catch_unwind(AssertUnwindSafe(|| match threads {
        1 => run(cpu.on_calling_thread()),
        _ => dfv_core::api::pool_for(threads).install(|| run(cpu)),
    }));
    // (Its large blocks it asks for: `memory.rs` in the vendored library.)
    match done.map_err(|p| if p.is::<NoMemory>() { no_memory() } else { Refusal::Words(panic_error(p)) })? {
        Err(_) if cancelled(page.cancel) => Err(Refusal::Cancelled),
        done => done.map_err(|e| Refusal::Words(Error::internal(format!("{}: {e}", reader::LIBRARY)))),
    }
}

/// The file: what the picture's EXIF leads to, its directory, what that points at,
/// and last the picture and its transparency, as they were coded.
fn write_file(page: &Page, out: &mut dyn Out, p: &Picture, id: [u8; 16], icc: Option<&[u8]>, coded: [&[u8]; 2]) -> Result<(), Refusal> {
    const BYTE: u16 = 1;
    const LONG: u16 = 4;
    const UNDEFINED: u16 = 7;
    const FLOAT: u16 = 11;
    // The details stand in it as in a TIFF, and right behind the header too, where a
    // maker's note keeps its place.
    let (details, directories) = wrap::tiff(page.meta, 8, false);
    let start_at = (8 + directories.len()).next_multiple_of(4);
    let [w, h] = [p.w as u32, p.h].map(u32::to_le_bytes);
    let ppi = page.ppi as f32;
    let resolution = ppi.to_le_bytes();
    // Up to four bytes stand in the entry itself, more at a place of their own.
    let mut entries: Vec<(u16, u16, u32, &[u8])> = Vec::with_capacity(details.len() + 7);
    entries.extend(details.iter().map(|t| (t.tag, t.kind, t.count as u32, &t.value[..])));
    entries.extend(icc.filter(|b| !b.is_empty()).map(|b| (PROFILE, UNDEFINED, b.len() as u32, b)));
    entries.extend([(0xBC01, BYTE, 16, &id[..]), (0xBC02, LONG, 1, &[0; 4][..]), (0xBC80, LONG, 1, &w[..]), (0xBC81, LONG, 1, &h[..])]);
    if ppi.is_finite() && ppi >= 1.0 {
        entries.extend([(0xBC82, FLOAT, 1, &resolution[..]), (0xBC83, FLOAT, 1, &resolution[..])]);
    }
    entries.sort_by_key(|e| e.0);
    let parts: Vec<_> = [0xBCC0, 0xBCC2].into_iter().zip(coded).filter(|(_, b)| !b.is_empty()).collect();
    let count = entries.len() + 2 * parts.len();
    let mut at = (start_at + 2 + 12 * count + 4) as u64;
    let mut place = |n: usize| {
        let here = at.next_multiple_of(4);
        at = here + n as u64;
        // (In a file this large the last one's end is past what 32 bits hold.)
        u32::try_from(at).map(|_| (here as u32).to_le_bytes())
    };
    let mut placed = || -> Result<Vec<(u16, u16, u32, [u8; 4])>, std::num::TryFromIntError> {
        let mut all = Vec::with_capacity(count);
        for &(tag, kind, n, value) in &entries {
            let mut field = [0; 4];
            match field.get_mut(..value.len()) {
                Some(short) => short.copy_from_slice(value),
                None => field = place(value.len())?,
            }
            all.push((tag, kind, n, field));
        }
        for &(tag, b) in &parts {
            all.extend([(tag, LONG, 1, place(b.len())?), (tag + 1, LONG, 1, (b.len() as u32).to_le_bytes())]);
        }
        // (What a picture says of itself may have a higher number.)
        all.sort_by_key(|e| e.0);
        Ok(all)
    };
    let Ok(all) = placed() else {
        let words = "JPEG XR can't hold more than 4 GB in a file, which this picture would need. Use TIFF or PNG, or a smaller size.";
        return Err(Refusal::Words(Error::value(words)));
    };
    start(out, b"II\xBC\x01")?;
    start(out, &(start_at as u32).to_le_bytes())?;
    let mut written = 8;
    let mut put = |b: &[u8]| {
        start(out, &[0; 3][..written % 4 * 3 % 4])?;
        written = written.next_multiple_of(4) + b.len();
        start(out, b)
    };
    put(&directories)?;
    let mut directory = (count as u16).to_le_bytes().to_vec();
    for (tag, kind, n, field) in &all {
        directory.extend(tag.to_le_bytes());
        directory.extend(kind.to_le_bytes());
        directory.extend(n.to_le_bytes());
        directory.extend(field);
    }
    directory.extend([0; 4]);
    put(&directory)?;
    let long = entries.iter().map(|e| e.3).filter(|b| b.len() > 4);
    long.chain(parts.iter().map(|p| p.1)).try_for_each(put)
}
