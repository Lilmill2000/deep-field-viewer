//! Reading one slab back: inflate it, then undo the row filters straight into
//! the caller's pixel buffer. Slabs do not depend on each other, so the app
//! calls this from as many threads as it likes.

use super::zl;
use crate::grow;
use std::cell::RefCell;

const BPP: usize = 3;

#[inline(always)]
fn paeth_predict(a: u8, b: u8, c: u8) -> u8 {
    let (ia, ib, ic) = (a as i16, b as i16, c as i16);
    let pa = (ib - ic).abs();
    let pb = (ia - ic).abs();
    let pc = (ia + ib - 2 * ic).abs();
    if pa <= pb && pa <= pc { a } else if pb <= pc { b } else { c }
}

/// Undo one row's filter. `prev` is the finished row above, or None when the
/// row above counts as zeros (the top of the image).
#[inline(always)]
fn unfilter_row(kind: u8, src: &[u8], prev: Option<&[u8]>, dst: &mut [u8]) -> bool {
    match (kind, prev) {
        (0, _) => dst.copy_from_slice(src),
        (1, _) | (4, None) => {
            // Sub (and Paeth against a zero row, which predicts the left pixel)
            let mut a = [0u8; BPP];
            for (d, s) in dst.chunks_exact_mut(BPP).zip(src.chunks_exact(BPP)) {
                a = [a[0].wrapping_add(s[0]), a[1].wrapping_add(s[1]), a[2].wrapping_add(s[2])];
                d.copy_from_slice(&a);
            }
        }
        (2, None) => dst.copy_from_slice(src),
        (2, Some(p)) => {
            for ((d, &s), &b) in dst.iter_mut().zip(src).zip(p) {
                *d = s.wrapping_add(b);
            }
        }
        (3, None) => {
            let mut a = [0u8; BPP];
            for (d, s) in dst.chunks_exact_mut(BPP).zip(src.chunks_exact(BPP)) {
                a = [s[0].wrapping_add(a[0] >> 1), s[1].wrapping_add(a[1] >> 1), s[2].wrapping_add(a[2] >> 1)];
                d.copy_from_slice(&a);
            }
        }
        (3, Some(p)) => {
            let mut a = [0u8; BPP];
            for ((d, s), b) in dst.chunks_exact_mut(BPP).zip(src.chunks_exact(BPP)).zip(p.chunks_exact(BPP)) {
                a = [
                    s[0].wrapping_add(((a[0] as u16 + b[0] as u16) >> 1) as u8),
                    s[1].wrapping_add(((a[1] as u16 + b[1] as u16) >> 1) as u8),
                    s[2].wrapping_add(((a[2] as u16 + b[2] as u16) >> 1) as u8),
                ];
                d.copy_from_slice(&a);
            }
        }
        (4, Some(p)) => {
            let mut a = [0u8; BPP];
            let mut c = [0u8; BPP];
            for ((d, s), b) in dst.chunks_exact_mut(BPP).zip(src.chunks_exact(BPP)).zip(p.chunks_exact(BPP)) {
                a = [
                    s[0].wrapping_add(paeth_predict(a[0], b[0], c[0])),
                    s[1].wrapping_add(paeth_predict(a[1], b[1], c[1])),
                    s[2].wrapping_add(paeth_predict(a[2], b[2], c[2])),
                ];
                c = [b[0], b[1], b[2]];
                d.copy_from_slice(&a);
            }
        }
        _ => return false,
    }
    true
}

#[derive(Debug, PartialEq, Clone, Copy)]
pub enum SlabError {
    /// The chunk is not where the index says, or its checksum is wrong.
    Chunk,
    /// The deflate data is damaged or is not exactly one slab.
    Inflate,
    /// A filter byte above 4, or a first row that leans on the slab above.
    Filter,
    Args,
    /// The memory to unpack the slab into could not be had.
    Memory,
}

/// The payload of the IDAT chunk whose data starts at `offset` and is
/// `length` bytes long, once its place, type and CRC have been checked.
/// Slabs carry no checksum of their own (the stream's Adler-32 covers all
/// of them together), so this is what turns a flipped bit into an error
/// instead of wrong pixels.
pub fn checked_idat(file: &[u8], offset: u64, length: u64) -> Result<&[u8], SlabError> {
    let (offset, length) = (usize::try_from(offset).map_err(|_| SlabError::Chunk)?,
                            usize::try_from(length).map_err(|_| SlabError::Chunk)?);
    let end = offset.checked_add(length).ok_or(SlabError::Chunk)?;
    if offset < 8 || end.checked_add(4).is_none_or(|e| e > file.len()) {
        return Err(SlabError::Chunk);
    }
    let stated = u32::from_be_bytes(file[offset - 8..offset - 4].try_into().unwrap());
    if stated as usize != length || &file[offset - 4..offset] != b"IDAT" {
        return Err(SlabError::Chunk);
    }
    let crc = u32::from_be_bytes(file[end..end + 4].try_into().unwrap());
    if zl::crc32(0, &file[offset - 4..end]) != crc {
        return Err(SlabError::Chunk);
    }
    Ok(&file[offset..end])
}

/// Drop the two-byte zlib header that opens the first IDAT, if it is one.
pub fn after_zlib_header(data: &[u8]) -> Result<&[u8], SlabError> {
    match data {
        [cmf, flg, rest @ ..]
            if cmf & 0x0F == 8 && cmf >> 4 <= 7 && flg & 0x20 == 0 && (((*cmf as u16) << 8) | *flg as u16) % 31 == 0 =>
        {
            Ok(rest)
        }
        _ => Err(SlabError::Inflate),
    }
}

/// Undo the filters of `rows` lines (`1 + width*3` bytes each) into `out`.
///
/// # Safety
/// `out` must be writable for `rows` rows of `width * 3` bytes, `pitch` bytes apart.
pub unsafe fn unfilter_slab(lines: &[u8], top_of_image: bool, rows: usize, width: usize, out: *mut u8,
                            pitch: isize) -> Result<(), SlabError> {
    let stride = width * BPP;
    let line = stride + 1;
    let mut prev: Option<&[u8]> = None;
    for (y, l) in lines.chunks_exact(line).enumerate().take(rows) {
        let kind = l[0];
        if y == 0 && kind >= 2 && !top_of_image {
            return Err(SlabError::Filter);
        }
        let dst = std::slice::from_raw_parts_mut(out.offset(y as isize * pitch), stride);
        if !unfilter_row(kind, &l[1..], prev, dst) {
            return Err(SlabError::Filter);
        }
        prev = Some(&*dst);
    }
    Ok(())
}

thread_local! {
    static SCRATCH: RefCell<(Option<zl::Inflater>, Vec<u8>)> = const { RefCell::new((None, Vec::new())) };
}

/// Inflate one slab (raw deflate, as stored in its IDAT; pass the first IDAT
/// without its two zlib header bytes) and write its pixels to `out`. On an
/// error, rows of `out` may already have been written.
///
/// # Safety
/// As for `unfilter_slab`.
pub unsafe fn read_slab(data: &[u8], top_of_image: bool, rows: usize, width: usize, out: *mut u8,
                        pitch: isize) -> Result<(), SlabError> {
    if rows == 0 || width == 0 || width > 0x7FFF_FFFF {
        return Err(SlabError::Args);
    }
    // The writer keeps a slab's filtered bytes under 2 GB; a header that
    // asks for more is not one of ours, and is not worth the memory.
    let need = rows.checked_mul(width * BPP + 1).filter(|n| *n < 1 << 31).ok_or(SlabError::Args)?;
    // `need` comes from the caller's numbers, which come from a file. Deflate
    // makes at most 1032 bytes of one, so a slab that is to unpack to more
    // than that is damaged, and is told so before any memory is set aside
    // for it: twelve bytes of file must not cost 2 GB of scratch.
    if need as u64 > (data.len() as u64).saturating_mul(MOST_INFLATION).saturating_add(INFLATION_SPARE) {
        return Err(SlabError::Inflate);
    }
    SCRATCH.with(|cell| {
        let mut guard = cell.borrow_mut();
        let (inflater, buf) = &mut *guard;
        let result = (|| {
            grow(buf, need).map_err(|_| SlabError::Memory)?;
            if !inflater.get_or_insert_with(zl::Inflater::new).run(data, &mut buf[..need]) {
                return Err(SlabError::Inflate);
            }
            unfilter_slab(&buf[..need], top_of_image, rows, width, out, pitch)
        })();
        if result.is_err() {
            // A slab that failed says nothing about the size of the next:
            // the scratch is not kept on its account.
            *buf = Vec::new();
        }
        result
    })
}

/// The most bytes deflate can make of one (a run of 258 from two bits).
pub const MOST_INFLATION: u64 = 1032;
/// Allowed on top, for the smallest streams.
const INFLATION_SPARE: u64 = 65536;

/// Bytes of scratch this thread holds for slabs (for the tests).
#[cfg(test)]
pub fn scratch_held() -> usize {
    SCRATCH.with(|cell| cell.borrow().1.capacity())
}

/// Free this thread's scratch buffer (it otherwise stays for the thread's life).
pub fn release_scratch() {
    SCRATCH.with(|cell| *cell.borrow_mut() = (None, Vec::new()));
}
