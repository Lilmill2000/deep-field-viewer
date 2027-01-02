//! A baseline JPEG strip encoder.
//!
//! One call compresses a strip of whole MCU rows into entropy-coded bytes (no
//! header, byte aligned, restart markers between MCU rows if asked) with
//! whatever Huffman tables the caller hands in; another only counts how often
//! each Huffman symbol occurs. That is what makes OPTIMISED tables possible
//! when a picture is compressed in strips on many cores: count first (all
//! strips, or a sample of them), build one set of tables for the whole
//! picture, then encode every strip with it. A strip encoded alone starts
//! with zeroed DC predictors and ends on a byte boundary, which is exactly
//! what a restart interval is, so the strips join into one ordinary JPEG.
//! jpeg_parallel.py does the threading, the header and the joining; a call
//! here works on the thread that makes it and is short (a strip is a couple
//! of megabytes of pixels), so there is no progress or cancel inside it.
//!
//! The arithmetic is libjpeg's, step for step (colour conversion, chroma
//! downsampling, the accurate integer DCT, quantisation, edge padding and
//! dummy blocks), so with the same tables the bytes are the same as
//! libjpeg-turbo's. Every kind of processor gives the same bytes (lanes.rs).
//!
//! Counting a strip does all the work on its pixels. What it finds can be kept
//! (`count_keeping`), a byte or less for a pixel, and written later without them
//! (`write_strip`): the same bytes again, for a tenth of the time.

pub(crate) mod check;
mod dct;
mod entropy;
mod lanes;

#[cfg(test)]
mod tests;

use crate::cpu::{self, Level};
use crate::{check_pixels, guard, pool, zeroed, Fail, NoMemory, ERR_DATA, NO_ROOM, OK};
use dct::Quant;
pub(crate) use entropy::Codes;
use entropy::{code_block, write_kept, Both, Counter, Keeper, Sink, Writer};
use lanes::{steps, Steps};
use std::slice;

/// libjpeg stops at 65,500 px a side, and so does everything built on it.
const MAX_SIDE: i64 = 65500;

struct Strip {
    pixels: *const u8,
    stride: isize,
    width: usize,
    rows: usize,
    bands: usize,
    hs: usize,
    vs: usize,
    restart_rows: usize,
    first_marker: u32,
}

#[inline(always)]
fn pad_right(row: &mut [u8], width: usize) {
    let last = row[width - 1];
    for v in &mut row[width..] {
        *v = last;
    }
}

/// MCUs whose blocks are transformed before any of them is coded: what is made
/// of them, six blocks each, stays in the nearest cache.
const MCUS: usize = 8;

/// The planes of one MCU row: padded, and the chroma made smaller. They may be used
/// for one strip after another.
#[derive(Default)]
pub(crate) struct Planes {
    y: Vec<u8>,
    cb: Vec<u8>,
    cr: Vec<u8>,
    cb_small: Vec<u8>,
    cr_small: Vec<u8>,
}

impl Planes {
    /// Room for a strip like `s`. (Whatever is in them is written over.)
    fn fit(&mut self, s: &Strip) -> Result<(), NoMemory> {
        let wp = s.width.div_ceil(8 * s.hs) * 8 * s.hs;
        let full = wp * 8 * s.vs;
        let colour = if s.bands == 3 { full } else { 0 };
        let small = if s.hs > 1 || s.vs > 1 { wp / s.hs * 8 } else { 0 };
        let Planes { y, cb, cr, cb_small, cr_small } = self;
        for (plane, len) in [(y, full), (cb, colour), (cr, colour), (cb_small, small), (cr_small, small)] {
            if plane.len() < len {
                *plane = Vec::new();
                *plane = zeroed(len)?;
            }
        }
        Ok(())
    }
}

/// False if the sink ran out of room (what it holds is then of no use).
///
/// # Safety
/// `s` must describe readable pixels (`rows` rows of `width * bands` bytes,
/// `stride` apart) and one of the shapes dfv_jpeg_strip lists; the CPU must
/// have what `with` uses, and `lzcnt` where `LZCNT` is to be of use.
#[inline(always)]
unsafe fn encode_strip<S: Sink, const LZCNT: bool>(s: &Strip, planes: &mut Planes, quant: &[Quant; 2], sink: &mut S, with: &Steps) -> bool {
    let (hs, vs) = (s.hs, s.vs);
    let (mcu_w, mcu_h) = (8 * hs, 8 * vs);
    let per_row = s.width.div_ceil(mcu_w);
    let mcu_rows = s.rows.div_ceil(mcu_h);
    let wp = per_row * mcu_w; // padded width
    let cw = wp / hs; // chroma plane width
    let luma_cols = s.width.div_ceil(8); // real luma blocks across and down
    let luma_rows = s.rows.div_ceil(8);
    let colour = s.bands == 3;
    let sub = hs > 1 || vs > 1;

    let Planes { y, cb, cr, cb_small, cr_small } = planes;
    // The blocks of `MCUS` MCUs: two rows of luma, then the two colours.
    let mut coef = [[[0i16; 64]; 2 * MCUS]; 3];
    let mut used = [[0u64; 2 * MCUS]; 3];
    let mut last_dc = [0i32; 3];
    let mut marker = s.first_marker;
    let blocks_per_mcu = if colour { hs * vs + 2 } else { 1 };

    for my in 0..mcu_rows {
        if s.restart_rows > 0 && my > 0 && my % s.restart_rows == 0 {
            sink.restart(marker);
            marker = marker.wrapping_add(1);
            last_dc = [0; 3];
        }
        let valid = mcu_h.min(s.rows - my * mcu_h);
        for r in 0..valid {
            // SAFETY: row `my * mcu_h + r` is below `s.rows`, and the caller
            // vouches for that many rows of `width * bands` bytes.
            let src = s.pixels.offset((my * mcu_h + r) as isize * s.stride);
            let line = slice::from_raw_parts(src, s.width * s.bands);
            let yrow = &mut y[r * wp..(r + 1) * wp];
            if colour {
                let (cbrow, crrow) = (&mut cb[r * wp..(r + 1) * wp], &mut cr[r * wp..(r + 1) * wp]);
                (with.convert)(line, &mut yrow[..s.width], &mut cbrow[..s.width], &mut crrow[..s.width]);
                pad_right(cbrow, s.width);
                pad_right(crrow, s.width);
            } else {
                yrow[..s.width].copy_from_slice(line);
            }
            pad_right(yrow, s.width);
        }
        // Below the picture's last row: libjpeg repeats that row.
        for r in valid..mcu_h {
            y.copy_within((valid - 1) * wp..valid * wp, r * wp);
            if colour {
                cb.copy_within((valid - 1) * wp..valid * wp, r * wp);
                cr.copy_within((valid - 1) * wp..valid * wp, r * wp);
            }
        }
        if sub {
            // Chroma rows that exist come from averaging (jcsample.c); the rest
            // of the MCU row repeats the last of them.
            let made = valid.div_ceil(vs);
            for (full, small) in [(&*cb, &mut *cb_small), (&*cr, &mut *cr_small)] {
                for r in 0..made {
                    let row = |r: usize| &full[r * wp..(r + 1) * wp];
                    (with.shrink)(row(r * vs), (vs == 2).then(|| row(r * 2 + 1)), &mut small[r * cw..(r + 1) * cw]);
                }
                for r in made..8 {
                    small.copy_within((made - 1) * cw..made * cw, r * cw);
                }
            }
        }
        let (cbp, crp, cstride) = if sub { (&*cb_small, &*cr_small, cw) } else { (&*cb, &*cr, wp) };

        for from in (0..per_row).step_by(MCUS) {
            let mcus = MCUS.min(per_row - from);
            let first = from * hs;
            // SAFETY: the luma plane is `mcu_h` = 8 * vs rows of `wp` = per_row * 8 * hs
            // bytes: rows of blocks `by` < vs, and of `per_row * hs` blocks those from
            // `first` on, no more than there are. A colour's plane is 8 rows of
            // `cstride` = 8 * per_row bytes. In `coef` and `used` is room for 2 * MCUS.
            for by in 0..vs.min(luma_rows - my * vs) {
                let n = (mcus * hs).min(luma_cols - first);
                (with.blocks)(y.as_ptr().add(by * 8 * wp + first * 8), wp, n, &quant[0], coef[by].as_mut_ptr(), used[by].as_mut_ptr());
            }
            if colour {
                let (of, bits) = (&mut coef[2], &mut used[2]);
                (with.blocks)(cbp.as_ptr().add(from * 8), cstride, mcus, &quant[1], of.as_mut_ptr(), bits.as_mut_ptr());
                (with.blocks)(crp.as_ptr().add(from * 8), cstride, mcus, &quant[1], of.as_mut_ptr().add(MCUS), bits.as_mut_ptr().add(MCUS));
            }
            for mx in 0..mcus {
                if !sink.room(blocks_per_mcu) {
                    return false;
                }
                let mut previous = 0i16; // quantised DC of the block before, for dummy blocks
                for by in 0..vs {
                    let row_start_dc = previous;
                    for bx in 0..hs {
                        let real_row = my * vs + by < luma_rows;
                        let at = mx * hs + bx;
                        if real_row && first + at < luma_cols {
                            let of = &coef[by][at];
                            previous = of[0];
                            code_block::<S, LZCNT>(sink, of, used[by][at], &mut last_dc[0], 0);
                        } else {
                            // A block wholly outside the picture (jccoefct.c): no detail, and the DC
                            // of the block before it, so it costs next to nothing.
                            let mut of = [0; 64];
                            previous = if real_row { previous } else { row_start_dc };
                            of[0] = previous;
                            code_block::<S, LZCNT>(sink, &of, 0, &mut last_dc[0], 0);
                        }
                    }
                }
                if colour {
                    code_block::<S, LZCNT>(sink, &coef[2][mx], used[2][mx], &mut last_dc[1], 2);
                    code_block::<S, LZCNT>(sink, &coef[2][MCUS + mx], used[2][MCUS + mx], &mut last_dc[2], 2);
                }
            }
        }
    }
    sink.finish();
    true
}

/// # Safety
/// As `encode_strip`; the CPU must have the features named here.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,bmi1,bmi2,lzcnt,popcnt")]
unsafe fn encode_strip_avx2<S: Sink>(s: &Strip, planes: &mut Planes, quant: &[Quant; 2], sink: &mut S, with: &Steps) -> bool {
    encode_strip::<S, true>(s, planes, quant, sink, with)
}

/// `write_kept`, with the instructions that shift by any number of bits at once.
///
/// # Safety
/// The CPU must have the features named here.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,bmi1,bmi2,lzcnt,popcnt")]
unsafe fn write_kept_avx2(sink: &mut Writer, kept: &[u16], marker: u32) -> bool {
    write_kept(sink, kept, marker)
}

/// May the AVX2 build of the encoder run at this CPU level? It is compiled
/// with the bit-twiddling instructions that came along with AVX2 switched on
/// as well, so those are asked for by name.
#[cfg(target_arch = "x86_64")]
fn fast(level: Level) -> bool {
    level == Level::Avx2
        && std::is_x86_feature_detected!("avx2")
        && std::is_x86_feature_detected!("bmi1")
        && std::is_x86_feature_detected!("bmi2")
        && std::is_x86_feature_detected!("lzcnt")
        && std::is_x86_feature_detected!("popcnt")
}

/// # Safety
/// As `encode_strip` (the CPU is looked at here).
unsafe fn run<S: Sink>(s: &Strip, planes: &mut Planes, quant: &[Quant; 2], sink: &mut S, level: Level) -> Result<bool, NoMemory> {
    planes.fit(s)?;
    #[cfg(target_arch = "x86_64")]
    if fast(level) {
        return Ok(encode_strip_avx2(s, planes, quant, sink, steps(Level::Avx2)));
    }
    // (Others than x86 have an instruction for it on every processor.)
    Ok(encode_strip::<S, { cfg!(not(target_arch = "x86_64")) }>(s, planes, quant, sink, steps(level)))
}

/// `dfv_jpeg_count` with the memory of the strip before.
///
/// # Safety
/// As dfv_jpeg_count, whose arguments these are.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn count(
    planes: &mut Planes,
    pixels: *const u8,
    stride: isize,
    width: i32,
    rows: i32,
    bands: i32,
    hs: i32,
    vs: i32,
    qtables: *const u8,
    restart_rows: i32,
    freq: &mut [u64; 1024],
) -> Result<(), Fail> {
    let (strip, quant) = strip_args(pixels, stride, width, rows, bands, hs, vs, qtables, restart_rows, 0)?;
    run(&strip, planes, &quant, &mut Counter::new(freq), cpu::level()).map_err(|_| pool::Stop::NoMemory)?;
    Ok(())
}

/// `dfv_jpeg_count` that keeps the symbols too, in `kept` (cleared first), with the memory of
/// the strip before: then `write_strip` can write the strip. False when there was no memory for them, or
/// `may` said no to more: they are counted all the same.
///
/// # Safety
/// As dfv_jpeg_count, whose arguments these are.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn count_keeping(
    planes: &mut Planes,
    pixels: *const u8,
    stride: isize,
    width: i32,
    rows: i32,
    bands: i32,
    hs: i32,
    vs: i32,
    qtables: *const u8,
    restart_rows: i32,
    freq: &mut [u64; 1024],
    kept: &mut Vec<u16>,
    may: &dyn Fn(usize) -> bool,
) -> Result<bool, Fail> {
    let (strip, quant) = strip_args(pixels, stride, width, rows, bands, hs, vs, qtables, restart_rows, 0)?;
    let no_memory = |_| pool::Stop::NoMemory;
    let mut counted = Box::new([0u64; 1024]);
    let whole = run(&strip, planes, &quant, &mut Keeper::new(&mut counted, kept, may), cpu::level()).map_err(no_memory)?;
    if !whole {
        *kept = Vec::new();
        counted.fill(0);
        run(&strip, planes, &quant, &mut Counter::new(&mut counted), cpu::level()).map_err(no_memory)?;
    }
    for (f, n) in freq.iter_mut().zip(counted.iter()) {
        *f = f.wrapping_add(*n);
    }
    Ok(whole)
}

/// Write the strip that `count_keeping` kept as dfv_jpeg_strip does, into the
/// room `out` has. False: it takes more.
pub(crate) fn write_strip(kept: &[u16], codes: &[Codes; 4], first_marker: u32, out: &mut Vec<u8>) -> Result<bool, Fail> {
    out.clear();
    if out.capacity() < Writer::LEAST {
        return Ok(false);
    }
    // SAFETY: that many bytes of `out` are writable.
    let mut writer = unsafe { Writer::new(codes, out.as_mut_ptr(), out.capacity()) };
    #[cfg(target_arch = "x86_64")]
    let done = if fast(cpu::level()) {
        // SAFETY: `fast` has looked at the CPU.
        unsafe { write_kept_avx2(&mut writer, kept, first_marker) }
    } else {
        write_kept(&mut writer, kept, first_marker)
    };
    #[cfg(not(target_arch = "x86_64"))]
    let done = write_kept(&mut writer, kept, first_marker);
    if done && writer.missing() {
        return Err(Fail::new(ERR_DATA, NO_CODE));
    }
    let written = writer.written();
    if done {
        // SAFETY: the writer wrote these.
        unsafe { out.set_len(written) };
    }
    Ok(done)
}

/// `dfv_jpeg_strip` without a restart marker, behind what `out` holds and into the
/// room it has, with the memory of the strip before; its symbols are added to `freq`. False: it takes more.
///
/// # Safety
/// As dfv_jpeg_strip, whose arguments these are.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn strip_behind(
    planes: &mut Planes,
    pixels: *const u8,
    stride: isize,
    width: i32,
    rows: i32,
    bands: i32,
    hs: i32,
    vs: i32,
    qtables: *const u8,
    codes: &[Codes; 4],
    out: &mut Vec<u8>,
    freq: Option<&mut [u64; 1024]>,
) -> Result<bool, Fail> {
    let (strip, quant) = strip_args(pixels, stride, width, rows, bands, hs, vs, qtables, 0, 0)?;
    let room = out.spare_capacity_mut();
    if room.len() < Writer::LEAST {
        return Ok(false);
    }
    let mut writer = Writer::new(codes, room.as_mut_ptr().cast(), room.len());
    let whole = if let Some(freq) = freq {
        // (Those of a strip that must be written once more don't count.)
        let mut found = [0u64; 1024];
        let mut both = Both { writer, counter: Counter::new(&mut found) };
        let whole = run(&strip, planes, &quant, &mut both, cpu::level()).map_err(|_| pool::Stop::NoMemory)?;
        writer = both.writer;
        if whole && !writer.missing() {
            freq.iter_mut().zip(found).for_each(|(all, one)| *all = all.wrapping_add(one));
        }
        whole
    } else {
        run(&strip, planes, &quant, &mut writer, cpu::level()).map_err(|_| pool::Stop::NoMemory)?
    };
    if !whole {
        return Ok(false);
    }
    if writer.missing() {
        return Err(Fail::new(ERR_DATA, NO_CODE));
    }
    let written = writer.written();
    out.set_len(out.len() + written);
    Ok(true)
}

/// The four Huffman tables (dfv_jpeg_strip's `huffman`).
pub(crate) fn codes(h: &[u8; 4 * 272]) -> Result<[Codes; 4], Fail> {
    match (Codes::new(&h[..272]), Codes::new(&h[272..544]), Codes::new(&h[544..816]), Codes::new(&h[816..])) {
        (Some(a), Some(b), Some(c), Some(d)) => Ok([a, b, c, d]),
        _ => Err(Fail::args("JPEG: a Huffman table that is not a prefix code")),
    }
}

const NO_CODE: &str = "JPEG: the Huffman tables have no code for a value this strip needs";

/// The checks the two strip functions share.
///
/// # Safety
/// `qtables` must be NULL or readable for 128 bytes.
#[allow(clippy::too_many_arguments)]
unsafe fn strip_args(
    pixels: *const u8,
    stride: isize,
    width: i32,
    rows: i32,
    bands: i32,
    hs: i32,
    vs: i32,
    qtables: *const u8,
    restart_rows: i32,
    first_marker: i32,
) -> Result<(Strip, [Quant; 2]), Fail> {
    if !matches!((bands, hs, vs), (1, 1, 1) | (3, 1, 1) | (3, 2, 1) | (3, 2, 2)) {
        return Err(Fail::args(format!(
            "JPEG: {bands} bands with sampling {hs} x {vs} cannot be encoded (grey 1 x 1; RGB 1 x 1, 2 x 1 or 2 x 2)"
        )));
    }
    if width as i64 > MAX_SIDE || rows as i64 > MAX_SIDE {
        return Err(Fail::args(format!("JPEG: a strip of {width} x {rows} pixels is more than the format holds")));
    }
    let (width, rows) = check_pixels("JPEG", pixels, stride, width as i64, rows as i64, bands as i64)?;
    if qtables.is_null() {
        return Err(Fail::args("JPEG: the quantisation tables are NULL"));
    }
    if restart_rows < 0 || first_marker < 0 {
        return Err(Fail::args("JPEG: a negative restart interval or marker number"));
    }
    let q = slice::from_raw_parts(qtables, 128);
    let quant = [Quant::new(&q[..64]), Quant::new(&q[64..])];
    let strip = Strip {
        pixels,
        stride,
        width,
        rows,
        bands: bands as usize,
        hs: hs as usize,
        vs: vs as usize,
        restart_rows: restart_rows as usize,
        first_marker: first_marker as u32,
    };
    Ok((strip, quant))
}

/// Compress a strip of pixels to JPEG entropy-coded bytes.
///
/// pixels, stride   first pixel of the strip; rows are `stride` bytes apart
/// width, rows      size of the strip in pixels (at most 65,500 each); `rows`
///                  is a multiple of the MCU height except in the picture's
///                  last strip
/// bands            3 (RGB) or 1 (grey)
/// hs, vs           luma sampling factors: 1,1 (4:4:4) 2,1 (4:2:2) 2,2 (4:2:0);
///                  grey takes 1,1 only
/// qtables          2 x 64 quantiser values in zigzag order (luma, chroma), as in DQT
/// huffman          4 x 272 bytes: DC luma, AC luma, DC chroma, AC chroma, each 16
///                  counts then the symbols (as in DHT), zero padded
/// restart_rows     put a restart marker after every so many MCU rows inside the strip (0: none)
/// first_marker     number of the first such marker (they count on from it, modulo 8)
/// out, cap         where the bytes go
/// written          receives how many bytes were written
///
/// Returns 0; 4 if `out` is too small, with nothing of use in it (padded
/// width * padded rows * bands * 7 + 4096 bytes always are enough); -2 for
/// arguments that cannot be right; -4 when the Huffman tables lack a code
/// that these pixels need (tables made for another picture, say), again with
/// nothing of use in `out` and `written` 0 (see dfv_last_error); -5 without memory.
///
/// # Safety
/// The pointers must be valid for the sizes described.
#[cfg_attr(feature = "exports", no_mangle)]
pub unsafe extern "C" fn dfv_jpeg_strip(
    pixels: *const u8,
    stride: isize,
    width: i32,
    rows: i32,
    bands: i32,
    hs: i32,
    vs: i32,
    qtables: *const u8,
    huffman: *const u8,
    restart_rows: i32,
    first_marker: i32,
    out: *mut u8,
    cap: usize,
    written: *mut usize,
) -> i32 {
    guard(|| {
        if !written.is_null() {
            *written = 0;
        }
        let (strip, quant) = strip_args(pixels, stride, width, rows, bands, hs, vs, qtables, restart_rows, first_marker)?;
        if huffman.is_null() || out.is_null() || written.is_null() {
            return Err(Fail::args("JPEG: the Huffman tables, the output or the size pointer is NULL"));
        }
        if cap > isize::MAX as usize {
            return Err(Fail::args("JPEG: an output buffer of impossible size"));
        }
        let codes = codes(&*(huffman as *const [u8; 4 * 272]))?;
        if cap < Writer::LEAST {
            return Ok(NO_ROOM);
        }
        let mut writer = Writer::new(&codes, out, cap);
        if !run(&strip, &mut Planes::default(), &quant, &mut writer, cpu::level()).map_err(|_| pool::Stop::NoMemory)? {
            return Ok(NO_ROOM);
        }
        if writer.missing() {
            // `written` stays 0: nothing in `out` is of use.
            return Err(Fail::new(ERR_DATA, NO_CODE));
        }
        *written = writer.written();
        Ok(OK)
    })
}

/// Count the Huffman symbols dfv_jpeg_strip would write for a strip.
///
/// The arguments are dfv_jpeg_strip's (restart markers matter: the DC
/// predictors start again after each).
/// freq   4 x 256 counters (DC luma, AC luma, DC chroma, AC chroma by symbol)
///        that are added to
///
/// Returns 0, -2 for arguments that cannot be right, or -5 without memory.
///
/// # Safety
/// The pointers must be valid for the sizes described.
#[cfg_attr(feature = "exports", no_mangle)]
pub unsafe extern "C" fn dfv_jpeg_count(
    pixels: *const u8,
    stride: isize,
    width: i32,
    rows: i32,
    bands: i32,
    hs: i32,
    vs: i32,
    qtables: *const u8,
    restart_rows: i32,
    freq: *mut u64,
) -> i32 {
    guard(|| {
        if freq.is_null() || !(freq as usize).is_multiple_of(std::mem::align_of::<u64>()) {
            return Err(Fail::args("JPEG: the counters are NULL or not aligned for 64-bit numbers"));
        }
        let freq = &mut *(freq as *mut [u64; 1024]);
        count(&mut Planes::default(), pixels, stride, width, rows, bands, hs, vs, qtables, restart_rows, freq).map(|()| OK)
    })
}

/// Build a Huffman table from symbol counts, the way libjpeg does
/// (jpeg_gen_optimal_table): no code longer than 16 bits, none all ones.
///
/// freq     256 counts
/// ensure   0: only symbols that were counted get a code (libjpeg's own behaviour);
///          1: every DC symbol gets one; 2: every AC symbol gets one. Needed when the
///          counts come from a sample of the picture, so nothing is ever uncodable.
/// table    272 bytes out: 16 counts, then the symbols, zero padded
/// used     receives the number of symbols in the table
///
/// Returns 0, or -2 for arguments that cannot be right.
///
/// # Safety
/// `freq` must hold 256 counts, `table` 272 bytes, `used` one int.
#[cfg_attr(feature = "exports", no_mangle)]
pub unsafe extern "C" fn dfv_jpeg_optimal_table(freq: *const u64, ensure: i32, table: *mut u8, used: *mut i32) -> i32 {
    guard(|| {
        if freq.is_null() || table.is_null() || used.is_null() {
            return Err(Fail::args("JPEG table: a NULL pointer"));
        }
        if !(0..=2).contains(&ensure) {
            return Err(Fail::args(format!("JPEG table: ensure is 0, 1 or 2, not {ensure}")));
        }
        // The counts are copied: they need not be aligned for u64.
        let mut counts = [0u64; 256];
        std::ptr::copy_nonoverlapping(freq as *const u8, counts.as_mut_ptr() as *mut u8, 256 * 8);
        let table = &mut *(table as *mut [u8; 272]);
        *used = entropy::optimal_table(&counts, ensure, table) as i32;
        Ok(OK)
    })
}

/// Look at the compressed data of a run of restart intervals without
/// decoding it: is every interval what it must be (see check.rs)? The
/// answer costs a small part of what decoding the run does; the call works
/// on the thread that makes it and takes nothing from the pool.
///
/// head, head_len   the file's header from SOI up to and including the scan
///                  header (SOS): the Huffman tables (DHT), the frame (SOF0
///                  or SOF1) and the scan are read, the rest is skipped
/// data, len        the compressed bytes of whole restart intervals, with the
///                  restart markers between them and nothing after the last
/// restart          MCUs in a restart interval (the file's DRI value)
/// mcus             MCUs in all of `data` (the last interval may be short)
/// bad              receives the number of intervals that do not decode to
///                  their MCUs or do not use exactly their bytes; intervals
///                  that are missing altogether count too. 0: nothing found
///
/// Returns 0, -2 for arguments that cannot be right, -4 for a header that
/// cannot be read (or is not a one-scan Huffman JPEG), -5 without memory.
///
/// # Safety
/// `head` must be readable for `head_len` bytes and `data` for `len`; `bad`
/// must point to one u32.
#[cfg_attr(feature = "exports", no_mangle)]
pub unsafe extern "C" fn dfv_jpeg_check(
    head: *const u8,
    head_len: usize,
    data: *const u8,
    len: usize,
    restart: u32,
    mcus: u64,
    bad: *mut u32,
) -> i32 {
    guard(|| {
        if head.is_null() || bad.is_null() || (data.is_null() && len != 0) {
            return Err(Fail::args("JPEG check: a NULL pointer"));
        }
        if head_len > isize::MAX as usize || len > isize::MAX as usize || restart == 0 {
            return Err(Fail::args("JPEG check: a length that cannot be, or a restart interval of 0"));
        }
        let data = if len == 0 { &[][..] } else { slice::from_raw_parts(data, len) };
        *bad = check::check(slice::from_raw_parts(head, head_len), data, restart as usize, mcus)?;
        Ok(OK)
    })
}
