//! DFV (P6-F20b, 2026-12-24; new file): a lossless picture some rows at a time.
//!
//! `LosslessDecoder::decode_frame` unpacks all of it into 4 bytes a pixel and then
//! undoes the transforms, one after the other, over all of it. A copy never reaches
//! back further than 2^20 pixels, and the transforms need nothing but the row above:
//! so here that much is held, and rows come out as they are ready, the same pixels.
//! That takes 9 MB instead of 1 GB for a picture of 16,383 x 16,383, is faster (the
//! rows stay in the processor's cache), can be stopped, and gone on with (`Spot`).

use std::io::Cursor;

use super::{
    apply_color_indexing_transform, apply_color_transform, apply_predictor_transform,
    apply_subtract_green_transform, room, subsample_size, zeroed, BitReader, ColorCache,
    DecodingError, HuffmanInfo, LosslessDecoder, Place, TransformType, NUM_TRANSFORM_TYPES,
};

/// Pixels that a copy can reach back.
const BACK: usize = 1 << 20;

/// Pixels past the end of a run: the longest copy, and what it is rounded up to.
const PAST: usize = 4096 + 4;

/// A picture's header: its transforms and codes.
pub struct Parts {
    transforms: [Option<TransformType>; NUM_TRANSFORM_TYPES],
    order: Vec<u8>,
    info: HuffmanInfo,
    width: usize,
    height: usize,
    /// The width of the coded pixels (more than one can be packed into one).
    coded: u16,
    /// Rows whose transforms are undone at once.
    group: usize,
    /// Where the pixels begin.
    first: Bits,
}

#[derive(Clone, Copy)]
struct Bits {
    pos: u64,
    buffer: u64,
    nbits: u8,
}

/// A place between two rows, and all that the rows after it need of those before.
pub struct Spot {
    bits: Bits,
    place: Place,
    /// Coded pixels from `base` on.
    window: Vec<u8>,
    base: usize,
    /// Rows given out.
    pub row: usize,
    /// The last row as the predictor left it.
    above: Vec<u8>,
}

impl Spot {
    /// Another one that stands here, of no more than it needs: 4 MB at most.
    pub fn copy(&self) -> Result<Spot, DecodingError> {
        let of = |v: &[u8]| -> Result<Vec<u8>, DecodingError> {
            let mut to = room(v.len())?;
            to.extend_from_slice(v);
            Ok(to)
        };
        let end = self.place.index - self.base;
        let from = end.saturating_sub(BACK);
        let window = of(self.window.get(from * 4..end * 4).unwrap_or_default())?;
        Ok(Spot { window, above: of(&self.above)?, place: self.place.clone(), base: self.base + from, ..*self })
    }
}

impl Parts {
    /// The header of `data`, for `rows` to go on from. `implicit`: it has no size of
    /// its own (that of an alpha chunk).
    pub fn new(data: &[u8], width: u32, height: u32, implicit: bool) -> Result<Parts, DecodingError> {
        let mut d = LosslessDecoder::new(Cursor::new(data));
        if implicit {
            (d.width, d.height) = (width as u16, height as u16);
        } else {
            d.read_head(width, height)?;
        }
        let coded = d.read_transforms()?;
        let cache = d.read_color_cache()?.map(|bits| ColorCache {
            color_cache_bits: bits,
            color_cache: vec![[0; 4]; 1 << bits],
        });
        let info = d.read_huffman_codes(true, coded, d.height, cache)?;
        let r = &d.bit_reader;
        let first = Bits { pos: r.reader.position(), buffer: r.buffer, nbits: r.nbits };
        // (Packed pixels have a table made for every group.)
        let few = if coded < d.width { 1 << 17 } else { 1 << 15 };
        let (width, height) = (usize::from(d.width), usize::from(d.height));
        let group = (few / width).clamp(1, height);
        Ok(Parts { transforms: d.transforms, order: d.transform_order, info, width, height, coded, group, first })
    }

    /// Before the first row.
    pub fn start(&self) -> Spot {
        Spot { bits: self.first, place: Place::first(&self.info), window: Vec::new(), base: 0, row: 0, above: Vec::new() }
    }

    /// The rows from where `at` stands up to `to`, a few at a time: `put(y, rows)`
    /// gets them in RGBA, from row `y` on, and says whether to go on. False if it
    /// said no. `data` is `new`'s.
    pub fn rows(
        &self,
        data: &[u8],
        at: &mut Spot,
        to: usize,
        put: &mut dyn FnMut(usize, &[u8]) -> bool,
    ) -> Result<bool, DecodingError> {
        let mut d = LosslessDecoder::new(Cursor::new(data));
        d.bit_reader = BitReader { reader: Cursor::new(data), buffer: at.bits.buffer, nbits: at.bits.nbits };
        d.bit_reader.reader.set_position(at.bits.pos);
        let to = to.min(self.height);
        let (coded, line) = (usize::from(self.coded), self.width * 4);
        let all = coded * self.height;
        let held = (all.min(2 * BACK) + PAST) * 4;
        if at.window.len() < held {
            at.window
                .try_reserve_exact(held - at.window.len())
                .map_err(|_| DecodingError::MemoryLimitExceeded)?;
            at.window.resize(held, 0);
        }
        // The row before, then these.
        let mut rows = zeroed((self.group + 1) * line)?;
        while at.row < to {
            let n = self.group.min(to - at.row);
            let (from, until) = (at.row * coded, (at.row + n) * coded);
            if at.place.index < until {
                if until - at.base + PAST > at.window.len() / 4 {
                    // (More than a copy's length has been decoded past `from` at most.)
                    let keep = at.place.index - BACK - at.base;
                    let end = at.place.index - at.base;
                    at.window.copy_within(keep * 4..end * 4, 0);
                    at.base += keep;
                }
                d.decode_image_data(self.coded, all, &self.info, &mut at.place, at.base, until, &mut at.window)?;
            }
            let bytes = (until - from) * 4;
            rows[line..line + bytes].copy_from_slice(&at.window[(from - at.base) * 4..][..bytes]);
            self.undo(&mut rows[..line + n * line], at.row, &mut at.above)?;
            let y = at.row;
            at.row += n;
            if !put(y, &rows[line..line + n * line]) {
                return Ok(false);
            }
        }
        let r = &d.bit_reader;
        at.bits = Bits { pos: r.reader.position(), buffer: r.buffer, nbits: r.nbits };
        Ok(true)
    }

    /// Undo the transforms of the rows from `y` on, which stand in `rows` after room
    /// for one more.
    fn undo(&self, rows: &mut [u8], y: usize, above: &mut Vec<u8>) -> Result<(), DecodingError> {
        let line = self.width * 4;
        let n = rows.len() / line - 1;
        let mut width = self.coded;
        for &k in self.order.iter().rev() {
            let bytes = usize::from(width) * 4;
            match self.transforms[usize::from(k)].as_ref().unwrap() {
                TransformType::PredictorTransform { size_bits, predictor_data } => {
                    let from = if y == 0 { line } else { line - bytes };
                    if y > 0 {
                        rows[from..line].copy_from_slice(above);
                    }
                    let first = y.saturating_sub(1);
                    let part = &mut rows[from..line + n * bytes];
                    apply_predictor_transform(part, width, first, *size_bits, predictor_data, y == 0)?;
                    above.clear();
                    above.extend_from_slice(&part[part.len() - bytes..]);
                }
                TransformType::ColorTransform { size_bits, transform_data } => {
                    apply_color_transform(&mut rows[line..line + n * bytes], width, y, *size_bits, transform_data);
                }
                TransformType::SubtractGreen => {
                    apply_subtract_green_transform(&mut rows[line..line + n * bytes]);
                }
                TransformType::ColorIndexingTransform { table_size, table_data } => {
                    width = self.width as u16;
                    apply_color_indexing_transform(&mut rows[line..], width, n as u16, *table_size, table_data);
                }
            }
        }
        debug_assert_eq!(usize::from(subsample_size(width, 0)), self.width);
        Ok(())
    }
}
