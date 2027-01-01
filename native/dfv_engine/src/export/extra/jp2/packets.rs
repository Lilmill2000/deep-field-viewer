//! Where the code blocks are cut off, and the packets they go into (T.800,
//! annex B.10): each has a header that says which blocks it holds and how
//! much of them, and their bytes.

use std::sync::OnceLock;

use super::block::SIDE;
use super::tile::{size, Band, Block, Coded, Stop};
use crate::error::Error;
use crate::rare::jp2::wave::zeroes;

/// Precincts are as large as they can be: 2^15 samples of a resolution on a side.
const PRECINCT: usize = 15;

/// How steep a cut's last piece must be at least (levels squared a byte) so
/// that all pieces as steep together leave an error of `allowed` at most.
/// None: everything is needed.
pub fn steepness(blocks: &[&[OnceLock<Block>]], allowed: f64) -> Result<Option<f64>, Stop> {
    let blocks = || blocks.iter().copied().flatten().filter_map(OnceLock::get);
    let pieces = || {
        blocks().flat_map(|b| {
            let mut before = (0, 0.0);
            b.cuts.iter().map(move |c| {
                let (bytes, gain) = (c.bytes - before.0, c.gain - before.1);
                before = (c.bytes, c.gain);
                (gain / bytes as f64, gain)
            })
        })
    };
    // In drawers of about a hundredth of the steepness first; the one where
    // the last piece lies is then sorted.
    let drawer = |steep: f64| ((steep as f32).to_bits() >> 16) as usize;
    let mut drawers = zeroes::<f64>(1 << 15).ok_or(Stop::Memory)?;
    let mut left: f64 = blocks().map(|b| b.rest).sum();
    for (steep, gain) in pieces() {
        drawers[drawer(steep) & 0x7FFF] += gain;
        left += gain;
    }
    if left <= allowed {
        return Ok(Some(f64::INFINITY));
    }
    let mut at = drawers.len();
    loop {
        let Some(before) = at.checked_sub(1) else { return Ok(None) };
        at = before;
        left -= drawers[at];
        if left <= allowed {
            left += drawers[at];
            break;
        }
    }
    let of_drawer = || pieces().filter(|p| drawer(p.0) == at);
    let mut last: Vec<(f64, f64)> = Vec::new();
    last.try_reserve_exact(of_drawer().count()).map_err(|_| Stop::Memory)?;
    last.extend(of_drawer());
    last.sort_unstable_by(|a, b| b.0.total_cmp(&a.0));
    for (steep, gain) in last {
        left -= gain;
        if left <= allowed {
            return Ok(Some(steep));
        }
    }
    Ok(None)
}

/// How a block is cut off: passes and bytes.
fn cut(block: &Block, steep: Option<f64>) -> (u32, u32) {
    let mut held = (0, 0);
    let mut before = (0, 0.0);
    for c in &block.cuts {
        if steep.is_some_and(|s| c.gain - before.1 < s * (c.bytes - before.0) as f64) {
            break;
        }
        before = (c.bytes, c.gain);
        held = (c.passes, c.bytes);
    }
    held
}

/// Bits, with a 0 after each byte of ones (B.10.1).
#[derive(Default)]
struct Bits {
    bytes: Vec<u8>,
    now: u32,
    count: u32,
}

impl Bits {
    fn put(&mut self, value: u32, bits: u32) {
        for k in (0..bits).rev() {
            self.now = self.now << 1 | value >> k & 1;
            self.count += 1;
            if self.count == 8 {
                self.bytes.push(self.now as u8);
                // (The next byte begins with a 0.)
                self.count = (self.now == 0xFF) as u32;
                self.now = 0;
            }
        }
    }

    fn end(mut self) -> Vec<u8> {
        if self.count > 0 {
            self.bytes.push((self.now << (8 - self.count)) as u8);
        }
        self.bytes
    }
}

/// A tag tree (B.10.2): numbers of a grid's places, told bit by bit through
/// the least of each 2 x 2, of each 4 x 4 and so on.
struct Tree {
    /// By level from the places on: how many lie in a row, and where it begins.
    levels: Vec<(usize, usize)>,
    /// The number; how much of it has been told; whether all of it has.
    nodes: Vec<(u32, u32, bool)>,
}

impl Tree {
    fn new(across: usize, down: usize, values: impl Iterator<Item = u32>) -> Result<Tree, Stop> {
        let mut nodes: Vec<(u32, u32, bool)> = Vec::new();
        nodes.try_reserve(2 * across * down + 40).map_err(|_| Stop::Memory)?;
        nodes.extend(values.map(|v| (v, 0, false)));
        let mut levels = vec![(across, 0)];
        let (mut w, mut h, mut from) = (across, down, 0);
        while w * h > 1 {
            let first = nodes.len();
            nodes.resize(first + w.div_ceil(2) * h.div_ceil(2), (u32::MAX, 0, false));
            for k in 0..w * h {
                let to = first + k / w / 2 * w.div_ceil(2) + k % w / 2;
                nodes[to].0 = nodes[to].0.min(nodes[from + k].0);
            }
            (w, h, from) = (w.div_ceil(2), h.div_ceil(2), first);
            levels.push((w, first));
        }
        Ok(Tree { levels, nodes })
    }

    /// Tells whether the number at `at` is under `limit`, and which it is then.
    fn tell(&mut self, at: usize, limit: u32, bits: &mut Bits) {
        let (x, y) = (at % self.levels[0].0, at / self.levels[0].0);
        let mut told = 0;
        for (level, &(w, first)) in self.levels.iter().enumerate().rev() {
            let node = &mut self.nodes[first + (y >> level) * w + (x >> level)];
            told = node.1.max(told);
            while told < limit {
                if told >= node.0 {
                    if !node.2 {
                        bits.put(1, 1);
                        node.2 = true;
                    }
                    break;
                }
                bits.put(0, 1);
                told += 1;
            }
            node.1 = told;
        }
    }
}

/// Table B.4.
fn put_passes(passes: u32, bits: &mut Bits) {
    match passes {
        1 => bits.put(0, 1),
        2 => bits.put(0b10, 2),
        3..=5 => bits.put(0b11 << 2 | passes - 3, 4),
        6..=36 => bits.put(0b1111 << 5 | passes - 6, 9),
        _ => bits.put(0b1_1111_1111 << 7 | passes - 37, 16),
    }
}

/// A packet: its header, and the blocks whose bytes follow, with how many.
pub struct Packet {
    pub header: Vec<u8>,
    pub blocks: Vec<(u32, u32)>,
}

/// The packets of a picture of `w` x `h`, in the order of the file: by
/// resolution, place and component. `planes`: the most a block of a band and
/// a component can have. `steep` is for the colours; opacity is kept whole.
pub fn packets(
    coded: &Coded,
    bands: &[Band],
    (w, h): (usize, usize),
    levels: usize,
    planes: &dyn Fn(&Band, usize) -> u32,
    steep: Option<f64>,
) -> Result<Vec<Packet>, Stop> {
    let mut packets = Vec::new();
    let count = bands.last().map_or(0, |b| b.first + b.across * b.down);
    for resolution in 0..=levels {
        let bands = if resolution == 0 { &bands[..1] } else { &bands[3 * resolution - 2..3 * resolution + 1] };
        let (w, h) = (size(w, levels - resolution), size(h, levels - resolution));
        // In code blocks; the high bands are half as large.
        let side = (1 << PRECINCT) / SIDE >> (resolution > 0) as u32;
        for precinct in 0..w.div_ceil(1 << PRECINCT) * h.div_ceil(1 << PRECINCT) {
            let (px, py) = (precinct % w.div_ceil(1 << PRECINCT), precinct / w.div_ceil(1 << PRECINCT));
            for component in 0..coded.blocks.len() / count.max(1) {
                let steep = steep.filter(|_| component < 3);
                packets.try_reserve(1).map_err(|_| Stop::Memory)?;
                let mut bits = Bits::default();
                let mut held = Vec::new();
                bits.put(1, 1);
                for band in bands {
                    let (x0, x1) = ((px * side).min(band.across), ((px + 1) * side).min(band.across));
                    let (y0, y1) = ((py * side).min(band.down), ((py + 1) * side).min(band.down));
                    if x0 == x1 || y0 == y1 {
                        continue;
                    }
                    let most = planes(band, component);
                    let places = || (y0..y1).flat_map(|y| (x0..x1).map(move |x| component * count + band.first + y * band.across + x));
                    let block = |at: usize| coded.blocks[at].get().ok_or_else(|| Stop::Words(Error::internal("a code block is missing")));
                    let mut cuts = Vec::new();
                    cuts.try_reserve_exact((x1 - x0) * (y1 - y0)).map_err(|_| Stop::Memory)?;
                    for at in places() {
                        let b = block(at)?;
                        let (passes, bytes) = cut(b, steep);
                        let Some(blank) = most.checked_sub(b.planes) else {
                            return Err(Stop::Words(Error::internal("a band has numbers that are too large")));
                        };
                        cuts.push((at, passes, bytes, blank));
                    }
                    let left_out = |passes: u32| (passes == 0) as u32;
                    let mut included = Tree::new(x1 - x0, y1 - y0, cuts.iter().map(|c| left_out(c.1)))?;
                    // (What is left out says nothing, and its number is no smaller.)
                    let mut blank = Tree::new(x1 - x0, y1 - y0, cuts.iter().map(|c| if c.1 == 0 { u32::MAX } else { c.3 }))?;
                    held.try_reserve(cuts.len()).map_err(|_| Stop::Memory)?;
                    bits.bytes.try_reserve(16 * cuts.len()).map_err(|_| Stop::Memory)?;
                    for (k, &(at, passes, bytes, _)) in cuts.iter().enumerate() {
                        included.tell(k, 1, &mut bits);
                        if passes == 0 {
                            continue;
                        }
                        blank.tell(k, u32::MAX, &mut bits);
                        put_passes(passes, &mut bits);
                        // The length, in 3 bits and what the passes add, or
                        // in as many more as there are ones before.
                        let room = 3 + passes.ilog2();
                        let need = bytes.checked_ilog2().map_or(0, |n| n + 1);
                        let more = need.saturating_sub(room);
                        bits.put((1 << more) - 1 << 1, more + 1);
                        bits.put(bytes, room + more);
                        held.push((at as u32, bytes));
                    }
                }
                packets.push(Packet { header: bits.end(), blocks: held });
            }
        }
    }
    Ok(packets)
}
