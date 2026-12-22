//! What a codestream asks of OpenJPEG before any of it is decoded: its lists
//! of tiles, precincts and code blocks, and its walk over the packets. A
//! header of 300 bytes can ask for gigabytes and minutes; a sound file has
//! bytes to show for what it asks (every packet takes one at least), and one
//! that hasn't is refused before anything is taken.

use std::collections::HashMap;
use std::sync::atomic::{AtomicI32, Ordering};

use super::boxes::{be16, Said, Size};
use crate::clib::openjpeg::dfv_opj_layout;
use crate::error::Error;
use crate::messages;

/// Lists of this size nobody has to answer for: OpenJPEG makes them in a
/// quarter of a second.
const LITTLE: u128 = 256 << 20;
/// Bytes of lists for a byte of the file, at most: code blocks that hold
/// nothing take a bit or less.
const SPREAD: u128 = 1 << 14;
/// Steps of the walk over a tile's packets between two of them, at most. It
/// can't be stopped there. (A sound picture of 30,000 x 30,000 in one tile
/// and small precincts takes a tenth.)
const STEPS: u128 = 1 << 28;

/// How a component is cut (`COD`, `COC`); sizes as exponents.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Cut {
    resolutions: u32,
    block: (u32, u32),
    /// Of the precincts, resolution after resolution.
    precincts: [(u32, u32); 33],
}

impl Cut {
    /// From the number of decomposition levels on.
    fn read(d: &[u8], precincts: bool) -> Option<Cut> {
        let resolutions = *d.first()? as u32 + 1;
        let block = ((d.get(1)? & 15) as u32 + 2, (d.get(2)? & 15) as u32 + 2);
        let mut sizes = [(15, 15); 33];
        if precincts {
            for (r, size) in sizes.iter_mut().enumerate().take(resolutions as usize) {
                let b = *d.get(5 + r)? as u32;
                *size = (b & 15, b >> 4);
            }
        }
        (resolutions <= 33).then_some(Cut { resolutions, block, precincts: sizes })
    }
}

/// What the markers of a header say of the coding.
#[derive(Clone, Debug, Default)]
struct Coding {
    layers: u32,
    all: Option<Cut>,
    /// Of components that are cut in a way of their own.
    own: HashMap<usize, Cut>,
    /// Changes of the packets' order.
    changes: u32,
}

impl Coding {
    /// Reads the markers from `at` on; where the one that is no segment
    /// (SOT, SOD) stands, if it is reached.
    fn read(d: &[u8], mut at: usize, comps: usize) -> (Coding, Option<usize>) {
        let mut said = Coding::default();
        let wide = comps > 256;
        loop {
            let (Some(marker), Some(len)) = (be16(d, at), be16(d, at + 2)) else { return (said, None) };
            if marker == 0xFF90 || marker == 0xFF93 || marker < 0xFF00 || len < 2 {
                return (said, Some(at));
            }
            let end = at + 2 + len as usize;
            let body = d.get(at + 4..end.min(d.len())).unwrap_or(&[]);
            match marker {
                0xFF52 => {
                    if let (Some(layers), Some(cut)) = (be16(body, 2), body.get(5..).and_then(|b| Cut::read(b, body[0] & 1 != 0))) {
                        (said.layers, said.all) = (layers as u32, Some(cut));
                    }
                }
                0xFF53 => {
                    let (c, rest) = if wide { (be16(body, 0).map(usize::from), 2) } else { (body.first().map(|&c| c as usize), 1) };
                    let cut = body.get(rest + 1..).and_then(|b| Cut::read(b, body[rest] & 1 != 0));
                    if let (Some(c), Some(cut)) = (c.filter(|&c| c < comps), cut) {
                        said.own.insert(c, cut);
                    }
                }
                0xFF5F => {
                    said.changes += (body.len() / if wide { 9 } else { 7 }) as u32;
                }
                _ => {}
            }
            at = end;
        }
    }

    fn is_empty(&self) -> bool {
        self.all.is_none() && self.own.is_empty() && self.changes == 0
    }
}

/// What the largest tile takes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Tile {
    /// Bytes of OpenJPEG's lists.
    bytes: u128,
    /// Precincts, each of which has a packet at least.
    precincts: u128,
    /// Steps of the walk over the packets.
    steps: u128,
}

/// What OpenJPEG's structs take, told by the shim: of a tile, a component of
/// it, a precinct, a code block.
fn layout() -> [u128; 4] {
    let mut sizes = [0; 14];
    // SAFETY: the shim writes that many numbers.
    unsafe { dfv_opj_layout(sizes.as_mut_ptr()) };
    [10, 11, 12, 13].map(|i| sizes[i] as u128)
}

impl Tile {
    /// `codings`: what the tile says itself goes before what the file says of
    /// all. `len`: bytes of the codestream.
    fn new(size: &Size, codings: &[&Coding], len: usize) -> Tile {
        /// Of a code block: its segments (ten at once), and its place in two trees.
        const BESIDE: u128 = 10 * 40 + 2 * 32 + 16;
        let [_, _, precinct, block] = layout();
        let (tile_w, tile_h) = (size.tile_w.min(size.x1 - size.x0) as u64, size.tile_h.min(size.y1 - size.y0) as u64);
        let mut tile = Tile::default();
        let (mut most, mut deepest, mut apart) = (0u128, 0u128, (u64::MAX, u64::MAX));
        for (i, c) in size.comps.iter().enumerate() {
            let Some(cut) = codings.iter().find_map(|c| c.own.get(&i).or(c.all.as_ref())) else { continue };
            let (w, h) = (tile_w.div_ceil(c.dx as u64), tile_h.div_ceil(c.dy as u64));
            deepest = deepest.max(cut.resolutions as u128);
            for r in 0..cut.resolutions {
                let down = cut.resolutions - 1 - r;
                let (pw, ph) = cut.precincts[r as usize];
                apart = (apart.0.min((c.dx as u64) << (pw + down)), apart.1.min((c.dy as u64) << (ph + down)));
                let (w, h) = (w.div_ceil(1 << down) as u128 + 1, h.div_ceil(1 << down) as u128 + 1);
                let bands = if r == 0 { 1 } else { 3 };
                let precincts = w.div_ceil(1 << pw) * h.div_ceil(1 << ph);
                let less = (r > 0) as u32;
                let (bw, bh) = (cut.block.0.min(pw.saturating_sub(less)), cut.block.1.min(ph.saturating_sub(less)));
                // (A precinct has at least one block a band, where it has any.)
                let blocks = (w.div_ceil(1 << (bw + less)) * h.div_ceil(1 << (bh + less))).max(precincts);
                tile.bytes += bands * (precincts * precinct + blocks * (block + BESIDE));
                tile.precincts += precincts;
                most = most.max(precincts);
            }
        }
        // The packets it has seen, 2 bytes each, as many for each resolution
        // of each component as the most has; the shim leaves out the layers
        // that there are no bytes for.
        let each = deepest * size.comps.len() as u128;
        let layers = codings.iter().find(|c| c.all.is_some()).map_or(1, |c| c.layers as u128).min(len as u128);
        let packets = (layers + 1) * each * most;
        tile.bytes += 2 * packets;
        let places = (tile_w.div_ceil(apart.0) as u128 + 1) * (tile_h.div_ceil(apart.1) as u128 + 1);
        let changes = codings.iter().map(|c| c.changes as u128).sum::<u128>();
        tile.steps = (changes + 1) * each * places.max(layers) + changes * packets;
        tile
    }

    fn check(&self, len: usize, share: u128) -> Result<(), Error> {
        let len = len as u128;
        if self.bytes > share {
            return Err(Error::memory(messages::NO_MEMORY_TO_READ));
        }
        if self.steps > STEPS || self.bytes > LITTLE && (self.precincts > len || self.bytes / SPREAD > len) {
            return Err(Error::damaged(messages::INCOMPLETE));
        }
        Ok(())
    }
}

/// Bytes OpenJPEG takes for its lists: those of all tiles, which it makes
/// when it reads the header, and those of the tile it is at. An error when
/// they are more than `share`, or than the file has use for.
pub fn lists(said: &Said, stream: &[u8], share: u128) -> Result<u128, Error> {
    let size = &said.size;
    let (across, down) = size.tiles();
    let [tile, component, ..] = layout();
    let (count, comps) = (across as u128 * down as u128, size.comps.len() as u128);
    let tables = count * (tile + comps * component);
    if tables > share {
        return Err(Error::memory(messages::NO_MEMORY_TO_READ));
    }
    if tables > LITTLE {
        // A tile takes 14 bytes and a packet for each component that has a
        // sample in it.
        let samples = |step: u32, from: u32, to: u32| (to.div_ceil(step) - from.div_ceil(step)) as u128;
        let packets = size.comps.iter().map(|c| count.min(samples(c.dx, size.x0, size.x1) * samples(c.dy, size.y0, size.y1)));
        if 14 * count + packets.sum::<u128>() > stream.len() as u128 {
            return Err(Error::damaged(messages::INCOMPLETE));
        }
    }
    let tile = Tile::new(size, &[&Coding::read(stream, 2, size.comps.len()).0], stream.len());
    tile.check(stream.len(), share)?;
    Ok(tables + tile.bytes)
}

/// The same for the tiles that are coded in a way of their own.
pub fn tiles(said: &Said, stream: &[u8], share: u128, cancel: &AtomicI32) -> Result<(), Error> {
    let comps = said.size.comps.len();
    let (main, mut at) = Coding::read(stream, 2, comps);
    while let Some(start) = at.filter(|&at| be16(stream, at) == Some(0xFF90) && cancel.load(Ordering::Relaxed) == 0) {
        let own = Coding::read(stream, start + 12, comps).0;
        if !own.is_empty() {
            Tile::new(&said.size, &[&own, &main], stream.len()).check(stream.len(), share)?;
        }
        // (Its length; 0: to the end.)
        let len = stream.get(start + 6..start + 10).map_or(0, |b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
        at = Some(start + len as usize).filter(|_| len >= 12);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::boxes::tests::siz;
    use super::*;
    use crate::error::ErrorKind;

    const SHARE: u128 = 8 << 30;

    fn cod(layers: u16, levels: u8, precinct: Option<u8>) -> Vec<u8> {
        let mut body = vec![precinct.is_some() as u8, 0];
        body.extend(layers.to_be_bytes());
        body.extend([0, levels, 4, 4, 0, 1]);
        body.extend(precinct.iter().flat_map(|&p| vec![p; levels as usize + 1]));
        [&[0xFF, 0x52][..], &(body.len() as u16 + 2).to_be_bytes(), &body].concat()
    }

    /// A tile part: its header, and `data` bytes.
    fn part(tile: u16, header: &[u8], data: usize) -> Vec<u8> {
        let len = 14 + header.len() + data;
        let mut d = [&[0xFF, 0x90, 0, 10][..], &tile.to_be_bytes(), &(len as u32).to_be_bytes(), &[0, 1], header, &[0xFF, 0x93]].concat();
        d.resize(len, 0);
        d
    }

    fn asked(stream: &[u8]) -> (Result<u128, ErrorKind>, Result<(), ErrorKind>) {
        let said = Said::read(stream).unwrap();
        (lists(&said, stream, SHARE).map_err(|e| e.kind), tiles(&said, stream, SHARE, &AtomicI32::new(0)).map_err(|e| e.kind))
    }

    #[test]
    fn a_tile_is_counted_as_openjpeg_makes_it() {
        // 100 x 100, three levels, precincts of 32 x 32: 4 x 4 of them, then 2 x 2, 1, 1.
        let size = Said::read(&siz(100, 100, &[[7, 1, 1]])).unwrap().size;
        let read = |d: &[u8]| Coding::read(d, 0, 1).0;
        let main = read(&cod(3, 3, Some(0x55)));
        let tile = Tile::new(&size, &[&main], 1000);
        assert_eq!(tile.precincts, 16 + 4 + 1 + 1);
        let [.., precinct, block] = layout();
        // (Blocks of 64 x 64 are cut to what a band has of a precinct, 16 x 16: one in each.)
        assert_eq!(tile.bytes, (3 * 21 + 1) * (precinct + block + 480) + 2 * (4 * 4 * 16));
        // A component's own way goes before all others', the tile's before the file's.
        let one = [0xFF, 0x53, 0, 9, 0, 0, 0, 4, 4, 0, 1];
        let own = read(&[&one[..], &cod(1, 3, None)].concat());
        assert_eq!((Tile::new(&size, &[&own], 1000).precincts, own.is_empty()), (1, false));
        assert_eq!(Tile::new(&size, &[&read(&cod(1, 1, None)), &read(&one)], 1000).precincts, 2);
        assert_eq!(Tile::new(&size, &[&read(&one), &main], 1000).precincts, 1);
        assert!(read(&siz(9, 9, &[[7, 1, 1]])[2..]).is_empty());
    }

    #[test]
    fn a_file_must_have_bytes_for_what_it_asks() {
        // Precincts of one sample.
        let small = |w: u32, comps: usize, header: Vec<u8>, own: &[u8], data: usize| -> Vec<u8> {
            [siz(w, w, &vec![[7, 1, 1]; comps]), header, part(0, own, data)].concat()
        };
        let sound = small(3000, 3, cod(12, 5, None), &[], 3000);
        assert_eq!((asked(&sound).0.is_ok(), asked(&sound).1), (true, Ok(())));
        // As many layers as can be: only those count that there are bytes for.
        assert!(asked(&small(100, 3, cod(65535, 0, Some(0)), &[], 100)).0.unwrap() < 64 << 20);
        let fine = cod(1, 0, Some(0));
        assert_eq!(asked(&small(3000, 1, fine.clone(), &[], 100)).0, Err(ErrorKind::Damaged));
        assert!(asked(&small(2000, 1, fine.clone(), &[], 5 << 20)).0.is_ok(), "bytes for all its packets");
        assert_eq!(asked(&small(20_000, 3, fine.clone(), &[], 100)).0, Err(ErrorKind::Memory));
        // Said by the tile only.
        let own = asked(&small(3000, 1, cod(12, 5, None), &fine, 100));
        assert_eq!((own.0.is_ok(), own.1), (true, Err(ErrorKind::Damaged)));
        // Orders that change again and again.
        let changes = [&[0xFF, 0x5F, 0, 2 + 7 * 31][..], &[0; 7 * 31]].concat();
        let wander = small(3000, 60, [cod(20, 5, Some(0x66)), changes].concat(), &[], 100);
        assert_eq!(asked(&wander).0, Err(ErrorKind::Damaged));
        // Cut anywhere: no panic.
        let header = siz(3000, 3000, &[[7, 1, 1]; 3]).len();
        assert!((header..sound.len()).all(|n| asked(&sound[..n]).0.is_ok()));
    }

    #[test]
    fn tiles_must_have_bytes_too() {
        let many = |comps: usize, bytes: usize| {
            let mut d = siz(255, 255, &vec![[7, 1, 1]; comps]);
            (d[24..28]).copy_from_slice(&1u32.to_be_bytes());
            (d[28..32]).copy_from_slice(&1u32.to_be_bytes());
            d.resize(bytes, 0);
            d
        };
        assert_eq!(asked(&many(40, 262)).0, Err(ErrorKind::Damaged));
        assert_eq!(asked(&many(100, 442)).0, Err(ErrorKind::Damaged));
        assert!(asked(&many(40, 4 << 20)).0.is_ok());
        assert_eq!(asked(&many(1000, 4 << 20)).0, Err(ErrorKind::Memory));
    }
}
