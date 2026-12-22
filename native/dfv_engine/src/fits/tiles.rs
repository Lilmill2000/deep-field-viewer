//! Tile-compressed FITS images (fpack's `.fits.fz`): a port of
//! `formats._fits_tiles` (formats.py:1616-1751). A binary table in which each
//! row holds one packed tile: Rice (CFITSIO's `fits_rdecomp`, as imagecodecs'
//! `rcomp_decode` runs it) and gzip tiles, unpacked on the pool at open into
//! big-endian pixels; quantised floats scaled back as Python does.
//!
//! What Python would do with layouts this port does not follow (a data column
//! that is not a pointer, an UNCOMPRESSED_DATA column of another type than the
//! picture's, ZSCALE and friends of odd types) gives `needs_fallback`.

use std::collections::HashMap;
use std::sync::atomic::AtomicI32;

use super::{dtype_size, int_of, int_value, str_of, Bad, Cards, Value, BAD_HEADER};
use crate::error::{Error, ErrorKind};
use crate::messages;
use crate::text::py_strip;
use crate::tiff::strips::Inflater;
use crate::work::run_tasks;

/// Part of the picture could not be unpacked (formats.py:1748-1749).
pub const PACKED_DAMAGED: &str = "Part of the packed picture in this FITS file is damaged, so it can't be unpacked. Get a fresh copy of the file.";

/// A method this port (and Python) can't unpack (formats.py:1641-1643).
pub fn unknown_method(method: &str) -> String {
    let named = if method.is_empty() { "the method is not named" } else { method };
    format!(
        "The picture in this FITS file is packed in a way this app can't unpack ({named}). Unpack the file with funpack, one of the free CFITSIO tools, and open the result."
    )
}

fn later(why: &str) -> Error {
    Error::unreadable(format!("a packed FITS file this reader leaves for later: {why}"), Vec::<String>::new())
        .fallback()
        .final_()
}

fn bad(b: Bad) -> Error {
    match b {
        Bad::Header => Error::damaged(BAD_HEADER),
        Bad::Later(why) => later(why),
    }
}

/// A table column's element type (`_FITS_COLUMN`).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Col {
    U1,
    S1,
    I2,
    I4,
    I8,
    F4,
    F8,
    C8,
    C16,
}

impl Col {
    fn of(letter: char) -> Option<Col> {
        Some(match letter {
            'L' | 'X' | 'B' => Col::U1,
            'A' => Col::S1,
            'I' => Col::I2,
            'J' => Col::I4,
            'K' => Col::I8,
            'E' => Col::F4,
            'D' => Col::F8,
            'C' => Col::C8,
            'M' => Col::C16,
            _ => return None,
        })
    }
    fn size(self) -> usize {
        match self {
            Col::U1 | Col::S1 => 1,
            Col::I2 => 2,
            Col::I4 | Col::F4 => 4,
            Col::I8 | Col::F8 | Col::C8 => 8,
            Col::C16 => 16,
        }
    }
    /// The column holding a picture's own samples of BITPIX `bitpix`.
    fn of_bitpix(bitpix: i128) -> Col {
        match bitpix {
            8 => Col::U1,
            16 => Col::I2,
            32 => Col::I4,
            64 => Col::I8,
            -32 => Col::F4,
            _ => Col::F8,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Column {
    at: usize,
    /// 0: a plain column; 'P' or 'Q': a pointer into the heap.
    pointer: u8,
    kind: Col,
}

/// A number for the scaling of quantised tiles: from the table, or a card.
#[derive(Clone, Copy, Debug)]
enum Num {
    Int(i128),
    Float(f64),
}

impl Num {
    fn f64(self) -> f64 {
        match self {
            Num::Int(i) => i as f64,
            Num::Float(f) => f,
        }
    }
}

/// `re.match(r"(\d*)([PQ]?)([A-Z])", form)`: (repeat, pointer, letter).
fn tform(form: &str) -> Option<(&str, u8, char)> {
    let b = form.as_bytes();
    let digits = b.iter().take_while(|c| c.is_ascii_digit()).count();
    let mut at = digits;
    let pointer = match b.get(at) {
        Some(b'P') | Some(b'Q') if b.get(at + 1).is_some_and(|c| c.is_ascii_uppercase()) => {
            at += 1;
            b[at - 1]
        }
        _ => 0,
    };
    let letter = *b.get(at)?;
    if !letter.is_ascii_uppercase() {
        return None;
    }
    Some((&form[..digits], pointer, letter as char))
}

/// What one tile needs to be unpacked; the same for every tile.
struct Job<'a> {
    method: &'a str,
    table: &'a [u8],
    heap: &'a [u8],
    row_bytes: usize,
    columns: HashMap<String, Column>,
    dims: Vec<usize>,
    tile: Vec<usize>,
    bitpix: i128,
    block: i64,
    bytepix: usize,
    quantised: bool,
    dither2: bool,
    stored: Col,
    /// ZSCALE, ZZERO, ZBLANK from the cards (used where the table has none).
    card_scale: [Option<Num>; 3],
}

/// One cell: a plain column's number, or the bytes a pointer leads to.
enum Cell<'a> {
    Num(Num),
    Bytes(&'a [u8]),
}

/// Why a tile could not be unpacked: damage (Python's ValueError and the
/// codecs' errors), or no memory for its buffers (Python's MemoryError).
#[derive(Clone, Copy, Debug, PartialEq)]
enum TileError {
    Damaged,
    Memory,
}

impl From<()> for TileError {
    fn from(_: ()) -> TileError {
        TileError::Damaged
    }
}

/// `n` zero bytes, or `TileError::Memory` when they can't be had: a plain
/// `vec!` would abort the whole process, out of reach of the pool's
/// `catch_unwind`.
fn zeroed(n: usize) -> Result<Vec<u8>, TileError> {
    let mut v = Vec::new();
    v.try_reserve_exact(n).map_err(|_| TileError::Memory)?;
    v.resize(n, 0);
    Ok(v)
}

impl Job<'_> {
    fn cell(&self, row: usize, name: &str) -> Result<Option<Cell<'_>>, TileError> {
        let Some(col) = self.columns.get(name) else { return Ok(None) };
        let at = row.checked_mul(self.row_bytes).and_then(|v| v.checked_add(col.at)).ok_or(())?;
        if col.pointer == 0 {
            let s = self.table.get(at..at + col.kind.size()).ok_or(())?;
            let n = match col.kind {
                Col::U1 => Num::Int(s[0] as i128),
                Col::I2 => Num::Int(i16::from_be_bytes([s[0], s[1]]) as i128),
                Col::I4 => Num::Int(i32::from_be_bytes(s.try_into().unwrap()) as i128),
                Col::I8 => Num::Int(i64::from_be_bytes(s.try_into().unwrap()) as i128),
                Col::F4 => Num::Float(f32::from_be_bytes(s.try_into().unwrap()) as f64),
                Col::F8 => Num::Float(f64::from_be_bytes(s.try_into().unwrap())),
                // (checked before the tiles are unpacked: left for later)
                Col::S1 | Col::C8 | Col::C16 => return Err(TileError::Damaged),
            };
            return Ok(Some(Cell::Num(n)));
        }
        let (count, where_) = if col.pointer == b'P' {
            let s = self.table.get(at..at + 8).ok_or(())?;
            (i32::from_be_bytes(s[..4].try_into().unwrap()) as i128, i32::from_be_bytes(s[4..].try_into().unwrap()) as i128)
        } else {
            let s = self.table.get(at..at + 16).ok_or(())?;
            (i64::from_be_bytes(s[..8].try_into().unwrap()) as i128, i64::from_be_bytes(s[8..].try_into().unwrap()) as i128)
        };
        let count = count * col.kind.size() as i128;
        if count < 0 || where_ < 0 || where_ + count > self.heap.len() as i128 {
            return Err(TileError::Damaged); // a tile lies outside the file
        }
        Ok(Some(Cell::Bytes(&self.heap[where_ as usize..(where_ + count) as usize])))
    }

    /// The tile's region: (start, length) along each axis, first axis first.
    fn region(&self, row: usize) -> Vec<(usize, usize)> {
        let mut rest = row;
        let mut out = Vec::with_capacity(self.dims.len());
        for (&d, &t) in self.dims.iter().zip(&self.tile) {
            let across = d.div_ceil(t);
            let i = rest % across;
            let start = i * t;
            out.push((start, d.min((i + 1) * t) - start));
            rest /= across;
        }
        out
    }

    /// Unpack tile `row` into big-endian samples of the picture's type, in
    /// the tile's own order (first axis fastest). The tile's one buffer is
    /// its own samples (as Python's `values`); whole numbers go straight
    /// from the decoder into it, never through a wider list.
    fn unpack(&self, row: usize) -> Result<Vec<u8>, TileError> {
        let region = self.region(row);
        let count: usize = region.iter().map(|r| r.1).product();
        let out_size = dtype_size(self.bitpix).unwrap();
        let mut out = zeroed(count.checked_mul(out_size).ok_or(TileError::Memory)?)?;
        let data = match self.cell(row, "COMPRESSED_DATA")? {
            Some(Cell::Bytes(b)) if !b.is_empty() => Some(b),
            Some(Cell::Num(_)) => return Err(TileError::Damaged),
            _ => None,
        };
        if let Some(data) = data {
            let size = self.stored.size();
            if !self.method.starts_with("RICE") && !self.quantised && matches!(self.stored, Col::F4 | Col::F8) {
                // Floats stored as they are: straight through.
                if self.method == "GZIP_2" {
                    let mut raw = zeroed(count * size)?;
                    inflate(data, &mut raw)?;
                    unshuffle(&raw, size, count, &mut out);
                } else {
                    inflate(data, &mut out)?;
                }
                return Ok(out);
            }
            // Quantised tiles: their scale, zero and blank.
            let scaling = if self.quantised {
                let pick = |i: usize, name: &str| -> Result<Option<Num>, TileError> {
                    Ok(match self.cell(row, name)? {
                        Some(Cell::Num(n)) => Some(n),
                        Some(Cell::Bytes(_)) => return Err(TileError::Damaged),
                        None => self.card_scale[i],
                    })
                };
                let scale = pick(0, "ZSCALE")?.map_or(1.0, |n| n.f64());
                let zero = pick(1, "ZZERO")?.map_or(0.0, |n| n.f64());
                Some((scale, zero, pick(2, "ZBLANK")?))
            } else {
                None
            };
            // Each whole number, in order, into its sample.
            let mut j = 0usize;
            let mut put = |v: i64| {
                let dst = &mut out[j * out_size..(j + 1) * out_size];
                j += 1;
                match scaling {
                    Some((scale, zero, blank)) => {
                        let mut real = v as f64 * scale + zero;
                        let is_blank = match blank {
                            Some(Num::Int(b)) => v as i128 == b,
                            Some(Num::Float(b)) => v as f64 == b,
                            None => false,
                        };
                        if is_blank {
                            real = f64::NAN;
                        }
                        if self.dither2 && v == -2147483646 {
                            real = 0.0;
                        }
                        put_float(dst, real);
                    }
                    None => put_int(dst, self.bitpix, v),
                }
            };
            if self.method.starts_with("RICE") {
                rice(data, count, self.bytepix, self.block, &mut put)?;
            } else {
                let mut raw = zeroed(count * size)?;
                inflate(data, &mut raw)?;
                if self.method == "GZIP_2" {
                    let mut plain = zeroed(count * size)?;
                    unshuffle(&raw, size, count, &mut plain);
                    raw = plain;
                }
                raw.chunks_exact(size).for_each(|s| put(be_int(s)));
            }
            return Ok(out);
        }
        // A tile that would not pack: gzipped as it was, or stored plain.
        match self.cell(row, "GZIP_COMPRESSED_DATA")? {
            Some(Cell::Bytes(b)) if !b.is_empty() => {
                inflate(b, &mut out)?;
                Ok(out)
            }
            Some(Cell::Num(_)) => Err(TileError::Damaged),
            _ => match self.cell(row, "UNCOMPRESSED_DATA")? {
                Some(Cell::Bytes(b)) => {
                    // np.frombuffer(cell, its column's type, count): of the
                    // picture's own type (checked before), at least count of them.
                    let need = count * out_size;
                    out.copy_from_slice(b.get(..need).ok_or(TileError::Damaged)?);
                    Ok(out)
                }
                _ => Err(TileError::Damaged),
            },
        }
    }
}

fn be_int(s: &[u8]) -> i64 {
    match s.len() {
        1 => s[0] as i64,
        2 => i16::from_be_bytes([s[0], s[1]]) as i64,
        4 => i32::from_be_bytes(s.try_into().unwrap()) as i64,
        _ => i64::from_be_bytes(s.try_into().unwrap()),
    }
}

/// A whole number into a sample of BITPIX `bitpix`, as numpy's assignment casts it.
fn put_int(dst: &mut [u8], bitpix: i128, v: i64) {
    match bitpix {
        8 => dst[0] = v as u8,
        16 => dst.copy_from_slice(&(v as i16).to_be_bytes()),
        32 => dst.copy_from_slice(&(v as i32).to_be_bytes()),
        64 => dst.copy_from_slice(&v.to_be_bytes()),
        -32 => dst.copy_from_slice(&(v as f32).to_be_bytes()),
        _ => dst.copy_from_slice(&(v as f64).to_be_bytes()),
    }
}

/// A float64 into a float sample (quantised tiles are float pictures only).
fn put_float(dst: &mut [u8], v: f64) {
    if dst.len() == 4 {
        dst.copy_from_slice(&(v as f32).to_be_bytes());
    } else {
        dst.copy_from_slice(&v.to_be_bytes());
    }
}

/// GZIP_2: every first byte of the samples, then every second, ... put
/// back in order into `out` (as long as `raw`).
fn unshuffle(raw: &[u8], size: usize, count: usize, out: &mut [u8]) {
    for b in 0..size {
        for i in 0..count {
            out[i * size + b] = raw[b * count + i];
        }
    }
}

/// `inflate(data, size)` (formats.py:1688-1695): `zlib.decompressobj(47)`
/// (zlib or gzip), no further than `size = out.len()` bytes, into `out`; it
/// must give exactly that many and have nothing more to give.
fn inflate(data: &[u8], out: &mut [u8]) -> Result<(), ()> {
    use libz_rs_sys as z;
    let mut inf = Inflater::with_bits(47).map_err(|_| ())?;
    let size = out.len();
    let (mut used, mut made) = (0usize, 0usize);
    let mut ended = false;
    while made < size {
        let before = (used, made);
        let r = inf.step(data, &mut used, out, &mut made);
        match r {
            z::Z_STREAM_END => {
                ended = true;
                break;
            }
            z::Z_OK | z::Z_BUF_ERROR => {
                if (used, made) == before {
                    break;
                }
            }
            _ => return Err(()),
        }
    }
    if made != size {
        return Err(());
    }
    if !ended {
        // unpacker.decompress(unpacker.unconsumed_tail, 1)
        let mut one = [0u8; 1];
        loop {
            let mut got = 0usize;
            let before = used;
            let r = inf.step(data, &mut used, &mut one, &mut got);
            if got > 0 {
                return Err(());
            }
            match r {
                z::Z_STREAM_END => break,
                z::Z_OK | z::Z_BUF_ERROR => {
                    if used == before {
                        break;
                    }
                }
                _ => return Err(()),
            }
        }
    }
    Ok(())
}

/// Rice decoding as CFITSIO's `fits_rdecomp` (and its `_short` and `_byte`
/// versions) for samples of `bytepix` bytes, as imagecodecs'
/// `rcomp_decode(data, shape=count, dtype=f"i{bytepix}", nblock=block)`:
/// signed values, each handed to `put` in order (exactly `nx` of them, unless
/// an error comes first); reading past the end of the data is an error.
pub fn rice(c: &[u8], nx: usize, bytepix: usize, nblock: i64, mut put: impl FnMut(i64)) -> Result<(), ()> {
    let (fsbits, fsmax, bbits): (i32, i32, i32) = match bytepix {
        1 => (3, 6, 8),
        2 => (4, 14, 16),
        4 => (5, 25, 32),
        _ => return Err(()),
    };
    if nblock <= 0 {
        return Err(());
    }
    let nblock = nblock as usize;
    let mask_w: u32 = if bbits == 32 { u32::MAX } else { (1u32 << bbits) - 1 };
    let mut ci = 0usize;
    let mut next = || -> Result<u32, ()> {
        let v = *c.get(ci).ok_or(())? as u32;
        ci += 1;
        Ok(v)
    };
    let mut lastpix: u32 = 0;
    for _ in 0..bytepix {
        lastpix = (lastpix << 8) | next()?;
    }
    let mut b: u32 = next()?;
    let mut nbits: i32 = 8;
    let mut i = 0usize;
    let undo = |diff: u32| -> u32 {
        if diff & 1 == 0 {
            diff >> 1
        } else {
            !(diff >> 1)
        }
    };
    let signed = |v: u32| -> i64 {
        match bytepix {
            1 => v as u8 as i8 as i64,
            2 => v as u16 as i16 as i64,
            _ => v as i32 as i64,
        }
    };
    while i < nx {
        nbits -= fsbits;
        while nbits < 0 {
            b = (b << 8) | next()?;
            nbits += 8;
        }
        let fs = (b >> nbits) as i32 - 1;
        b &= (1u32 << nbits) - 1;
        let imax = (i + nblock).min(nx);
        if fs < 0 {
            while i < imax {
                put(signed(lastpix));
                i += 1;
            }
        } else if fs == fsmax {
            while i < imax {
                let mut k = bbits - nbits;
                let mut diff: u32 = if k >= 32 { 0 } else { b << k };
                k -= 8;
                while k >= 0 {
                    b = next()?;
                    diff |= b << k;
                    k -= 8;
                }
                if nbits > 0 {
                    b = next()?;
                    diff |= b >> (-k);
                    b &= (1u32 << nbits) - 1;
                } else {
                    b = 0;
                }
                lastpix = undo(diff).wrapping_add(lastpix) & mask_w;
                put(signed(lastpix));
                i += 1;
            }
        } else {
            while i < imax {
                while b == 0 {
                    nbits += 8;
                    b = next()?;
                }
                let nzero = nbits - (32 - b.leading_zeros()) as i32;
                nbits -= nzero + 1;
                b ^= 1u32 << nbits;
                nbits -= fs;
                while nbits < 0 {
                    b = (b << 8) | next()?;
                    nbits += 8;
                }
                let diff = ((nzero as u32).wrapping_shl(fs as u32)) | (b >> nbits);
                b &= (1u32 << nbits) - 1;
                lastpix = undo(diff).wrapping_add(lastpix) & mask_w;
                put(signed(lastpix));
                i += 1;
            }
        }
    }
    Ok(())
}

/// `_fits_tiles(fh, cards, start, size, budget, threads)`: (ZBITPIX, the
/// axis lengths, the pixels as big-endian samples, last axis slowest).
pub(super) fn unpack(
    bytes: &[u8],
    cards: &Cards,
    start: usize,
    size: usize,
    budget: Option<f64>,
    threads: usize,
) -> Result<(i128, Vec<i128>, Vec<u8>), Error> {
    // str(cards.get("ZCMPTYPE", "")).strip().upper()
    let method = match cards.get("ZCMPTYPE") {
        None => String::new(),
        Some(Value::Str(s)) => py_strip(s).to_uppercase(),
        Some(Value::Bool(b)) => (if *b { "TRUE" } else { "FALSE" }).to_string(),
        Some(Value::Int(i)) => i.to_string(),
        Some(_) => return Err(later("a ZCMPTYPE that is not a word")),
    };
    let bitpix = int_of(cards, "ZBITPIX", 0).map_err(bad)?;
    let naxis = int_of(cards, "ZNAXIS", 0).map_err(bad)?;
    let mut dims = Vec::new();
    for i in 0..(if (0..=999).contains(&naxis) { naxis } else { 0 }) {
        dims.push(int_of(cards, &format!("ZNAXIS{}", i + 1), 0).map_err(bad)?);
    }
    let mut tile = Vec::new();
    for i in 0..dims.len() {
        let default = if i == 0 { dims[0] } else { 1 };
        tile.push(int_of(cards, &format!("ZTILE{}", i + 1), default).map_err(bad)?);
    }
    let row_bytes = int_of(cards, "NAXIS1", 0).map_err(bad)?;
    let rows = int_of(cards, "NAXIS2", 0).map_err(bad)?;
    let table_size = row_bytes.checked_mul(rows).ok_or_else(|| later("sizes too big to follow"))?;
    let heap_at = int_of(cards, "THEAP", table_size).map_err(bad)?;
    let heap_size = int_of(cards, "PCOUNT", 0).map_err(bad)?;
    let bad_header = || Error::damaged(BAD_HEADER);
    if dtype_size(bitpix).is_none() || dims.len() < 2 || dims.iter().any(|&d| d < 1) || tile.iter().any(|&t| t < 1) || row_bytes < 1 {
        return Err(bad_header());
    }
    let grid = dims
        .iter()
        .zip(&tile)
        .try_fold(1i128, |a, (&d, &t)| a.checked_mul((d + t - 1) / t))
        .ok_or_else(|| later("sizes too big to follow"))?;
    if rows != grid || heap_at < table_size || heap_size < 0 {
        return Err(bad_header());
    }
    if !matches!(method.as_str(), "RICE_1" | "RICE_ONE" | "GZIP_1" | "GZIP_2") {
        return Err(Error::damaged(unknown_method(&method)));
    }
    let pixels = dims.iter().try_fold(1i128, |a, &d| a.checked_mul(d)).ok_or_else(|| later("sizes too big to follow"))?;
    if rows > 65536 && pixels < 16 * rows && tile[0] < dims[0] {
        // Tiles of a pixel or two: no real file is cut up so finely.
        return Err(bad_header());
    }
    let need = (start as i128).checked_add(heap_at).and_then(|v| v.checked_add(heap_size)).ok_or_else(|| later("sizes too big to follow"))?;
    if need > size as i128 {
        return Err(Error::damaged(messages::incomplete("FITS", size as u64, need as u128)));
    }
    // The table and the packed tiles are held whole while the picture is unpacked.
    let held = table_size + heap_size;
    let bpp = dtype_size(bitpix).unwrap() as i128;
    let native = dims[2..].iter().try_fold(1i128, |a, &d| a.checked_mul(d)).ok_or_else(|| later("sizes too big to follow"))? * bpp;
    if let Some(budget) = budget {
        // _check_room(dims[0], dims[1], native, budget - held, "packed FITS")
        let per_pixel = if native == 3 { native } else { native + 3 };
        let need = dims[0].checked_mul(dims[1]).and_then(|v| v.checked_mul(per_pixel)).ok_or_else(|| later("sizes too big to follow"))?;
        let room = budget - held as f64;
        if need as f64 > room {
            return Err(Error::too_big(messages::check_need("packed FITS", dims[0] as u64, dims[1] as u64, need as f64, room)));
        }
        super::takes(dims[0] as usize, dims[1] as usize, (native / bpp) as usize, bitpix as i32, true)?;
    }
    // The table's columns.
    let fields = int_of(cards, "TFIELDS", 0).map_err(bad)?;
    let mut columns: HashMap<String, Column> = HashMap::new();
    let mut at: i128 = 0;
    let mut i: i128 = 1;
    while i <= fields {
        let form = match cards.get(&format!("TFORM{i}")) {
            Some(Value::Str(s)) => py_strip(s).to_string(),
            None => String::new(),
            Some(_) => return Err(bad_header()),
        };
        let Some((repeat, pointer, letter)) = tform(&form) else { return Err(bad_header()) };
        let Some(kind) = Col::of(letter) else { return Err(bad_header()) };
        let name = match cards.get(&format!("TTYPE{i}")) {
            Some(Value::Str(s)) => py_strip(s).to_uppercase(),
            None => String::new(),
            // str() of a number or a truth value: never a name looked up below.
            Some(_) => format!("\u{0}{i}"),
        };
        let col_at = usize::try_from(at).map_err(|_| later("columns too wide to follow"))?;
        columns.insert(name, Column { at: col_at, pointer, kind });
        let repeat: i128 = if repeat.is_empty() { 1 } else { repeat.parse().map_err(|_| later("columns too wide to follow"))? };
        let width = match pointer {
            b'P' => 8,
            b'Q' => 16,
            _ => kind.size() as i128,
        };
        at = repeat.checked_mul(width).and_then(|v| v.checked_add(at)).ok_or_else(|| later("columns too wide to follow"))?;
        i += 1;
    }
    let table = &bytes[start..start + table_size as usize];
    let heap_start = start + heap_at as usize;
    let heap = &bytes[heap_start..heap_start + heap_size as usize];
    // ZNAMEi / ZVALi
    let mut options: HashMap<String, Option<Value>> = HashMap::new();
    for i in 1..=8 {
        let name = match cards.get(&format!("ZNAME{i}")) {
            Some(Value::Str(s)) => py_strip(s).to_uppercase(),
            None => String::new(),
            Some(_) => format!("\u{0}{i}"),
        };
        options.insert(name, cards.get(&format!("ZVAL{i}")).cloned());
    }
    let option = |name: &str, default: i128| -> Result<i128, Error> {
        match options.get(name) {
            None => Ok(default),
            Some(None) => Err(bad_header()), // int(None): TypeError
            Some(Some(v)) => int_value(v).map_err(bad),
        }
    };
    let block = option("BLOCKSIZE", 32)?;
    let bytepix = option("BYTEPIX", 4)?;
    let quantiser = str_of(cards, "ZQUANTIZ").map(|s| s.to_uppercase()).unwrap_or_default();
    let quantised = bitpix < 0 && quantiser != "NONE" && (columns.contains_key("ZSCALE") || cards.contains_key("ZSCALE"));
    let stored = if quantised { Col::I4 } else { Col::of_bitpix(bitpix) };
    // Layouts not followed here: left for later, never guessed at.
    for name in ["COMPRESSED_DATA", "GZIP_COMPRESSED_DATA", "UNCOMPRESSED_DATA"] {
        if columns.get(name).is_some_and(|c| c.pointer == 0) {
            return Err(later("a tile column that is not a pointer"));
        }
    }
    if columns.get("UNCOMPRESSED_DATA").is_some_and(|c| c.kind != Col::of_bitpix(bitpix)) {
        return Err(later("plain tiles of another type than the picture's"));
    }
    let mut card_scale = [None; 3];
    if quantised {
        for (k, name) in ["ZSCALE", "ZZERO", "ZBLANK"].iter().enumerate() {
            if columns.get(*name).is_some_and(|c| c.pointer != 0 || matches!(c.kind, Col::S1 | Col::C8 | Col::C16)) {
                return Err(later("a tile scaling column of an odd type"));
            }
            card_scale[k] = match cards.get(*name) {
                None => None,
                Some(Value::Int(i)) => Some(Num::Int(*i)),
                Some(Value::Bool(b)) => Some(Num::Int(*b as i128)),
                Some(Value::Float(f)) => Some(Num::Float(*f)),
                Some(_) => return Err(later("a tile scaling card that is not a number")),
            };
        }
    }
    let to_usize = |v: i128| usize::try_from(v).map_err(|_| later("sizes too big to follow"));
    let dims_u: Vec<usize> = dims.iter().map(|&d| to_usize(d)).collect::<Result<_, _>>()?;
    let tile_u: Vec<usize> = tile.iter().map(|&t| to_usize(t).map(|t| t.min(usize::MAX / 2))).collect::<Result<_, _>>()?;
    let total = to_usize(pixels * bpp)?;
    let mut out: Vec<u8> = Vec::new();
    out.try_reserve_exact(total).map_err(|_| Error::memory(messages::NO_MEMORY_TO_READ))?;
    out.resize(total, 0);
    let job = Job {
        method: &method,
        table,
        heap,
        row_bytes: row_bytes as usize,
        columns,
        dims: dims_u.clone(),
        tile: tile_u,
        bitpix,
        block: block.clamp(i64::MIN as i128, i64::MAX as i128) as i64,
        bytepix: if (1..=8).contains(&bytepix) { bytepix as usize } else { 0 },
        quantised,
        dither2: quantiser == "SUBTRACTIVE_DITHER_2",
        stored,
        card_scale,
    };
    // Strides of the picture, first axis fastest.
    let mut strides = vec![1usize; dims_u.len()];
    for k in 1..dims_u.len() {
        strides[k] = strides[k - 1] * dims_u[k - 1];
    }
    let rows_n = rows as usize;
    let threads = threads.max(1);
    let chunk = rows_n.div_ceil(threads * 8).max(1);
    let shared = Shared(out.as_mut_ptr());
    let bpp = bpp as usize;
    let cancel = AtomicI32::new(0);
    let result = run_tasks(rows_n.div_ceil(chunk), threads, &cancel, |task| {
        let first = task * chunk;
        for row in first..rows_n.min(first + chunk) {
            let values = job.unpack(row).map_err(|e| match e {
                // except MemoryError: raise
                TileError::Memory => Error::memory(messages::NO_MEMORY_TO_READ),
                TileError::Damaged => Error::damaged(PACKED_DAMAGED),
            })?;
            let region = job.region(row);
            // Copy runs along the first axis into place.
            let run = region[0].1 * bpp;
            let mut idx = vec![0usize; region.len()];
            let mut src = 0usize;
            'runs: loop {
                let mut at = region[0].0;
                for k in 1..region.len() {
                    at += (region[k].0 + idx[k]) * strides[k];
                }
                // SAFETY: tiles are disjoint regions of `out`, and `at..at+run`
                // lies inside the picture (region within dims).
                unsafe { shared.write(at * bpp, &values[src..src + run]) };
                src += run;
                let mut k = 1;
                loop {
                    if k >= region.len() {
                        break 'runs;
                    }
                    idx[k] += 1;
                    if idx[k] < region[k].1 {
                        break;
                    }
                    idx[k] = 0;
                    k += 1;
                }
            }
        }
        Ok(())
    });
    match result {
        Ok(()) => Ok((bitpix, dims, out)),
        Err(e) if e.kind == ErrorKind::Internal => Err(e.final_()),
        Err(e) => Err(e),
    }
}

/// The picture being unpacked, written by many tasks at disjoint places.
#[derive(Clone, Copy)]
struct Shared(*mut u8);
unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

impl Shared {
    /// # Safety
    /// `at..at + data.len()` lies inside the buffer and no other task writes there.
    unsafe fn write(&self, at: usize, data: &[u8]) {
        std::ptr::copy_nonoverlapping(data.as_ptr(), self.0.add(at), data.len());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tforms_as_the_regex_reads_them() {
        assert_eq!(tform("1PB(120)"), Some(("1", b'P', 'B')));
        assert_eq!(tform("1QB"), Some(("1", b'Q', 'B')));
        assert_eq!(tform("1D"), Some(("1", 0, 'D')));
        assert_eq!(tform("P"), Some(("", 0, 'P')));
        assert_eq!(tform("PJ"), Some(("", b'P', 'J')));
        assert_eq!(tform("12"), None);
        assert_eq!(tform("1d"), None);
    }

    fn rice_all(c: &[u8], nx: usize, bytepix: usize, nblock: i64) -> Result<Vec<i64>, ()> {
        let mut out = Vec::new();
        rice(c, nx, bytepix, nblock, |v| out.push(v)).map(|()| out)
    }

    #[test]
    fn rice_of_a_constant_and_of_a_ramp() {
        // CFITSIO writes a block of equal values as fs = -1 (all zero bits).
        let data = [0, 0, 0, 7, 0, 0];
        assert_eq!(rice_all(&data, 4, 4, 32), Ok(vec![7, 7, 7, 7]));
        assert_eq!(rice_all(&data[..3], 4, 4, 32), Err(()));
        assert_eq!(rice_all(&data, 4, 8, 32), Err(()));
        assert_eq!(rice_all(&data, 4, 4, 0), Err(()));
    }
}
