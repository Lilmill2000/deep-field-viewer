//! What a codestream may ask of OpenJPEG before any of it is decoded: its
//! lists of tiles, precincts and code blocks, and its walk over the packets. A
//! header of 300 bytes can ask for gigabytes and minutes; a sound file has
//! bytes to show for what it asks (every packet takes one at least), and one
//! that hasn't is refused before anything is taken.
//!
//! What a tile asks is counted from the headers as OpenJPEG has read them
//! (`dfv_opj_count`): a second reader of the markers would take some damaged
//! ones otherwise than OpenJPEG does.

use super::boxes::Said;
use super::codestream::Trouble;
use crate::clib::openjpeg::{dfv_opj_layout, Needs};
use crate::error::Error;
use crate::messages;

/// Tables for all tiles of this size nobody has to answer for.
const LITTLE: u128 = 256 << 20;
/// Nor for so many precincts, a tenth of a second's work.
const FEW: f64 = (1 << 16) as f64;
/// Nor for the lists of all tiles, of this size: OpenJPEG makes them in a
/// second. (A blank picture of 1.8 gigapixels has so many, and next to no bytes.)
const LISTS: f64 = (1u64 << 30) as f64;
/// Bytes of lists for a byte of the file, at most: code blocks that hold
/// nothing take a bit or less.
const SPREAD: f64 = (1 << 14) as f64;
/// Steps of the walk over the packets that have none to show, at most. It
/// can't be stopped there. (A sound picture of 30,000 x 30,000 in one tile
/// and small precincts takes a tenth.) And for a byte of the file.
const STEPS: f64 = (1 << 28) as f64;
const STEPS_A_BYTE: f64 = 16.0;
/// How often the packets may ask whether a code block comes in yet, half a
/// second's work, and for a byte of the file. (One tile of 100 megapixels in colour,
/// with blocks of 32 x 32 and fifty layers, asks 20 million times.)
const BLOCKS: u64 = 1 << 24;
const BLOCKS_A_BYTE: u64 = 8;
/// Bytes that a run of a code block's bytes takes, in OpenJPEG's lists and in ours.
pub const SEGMENT: u128 = 128;
/// Components that a header's markers may speak of, all together.
pub const HEAVY: usize = 1 << 22;

/// Bytes OpenJPEG takes when it reads the header, for every tile there is to
/// be. An error when they are more than `share`, or than the file has use for.
pub fn tables(said: &Said, stream: &[u8], share: u128) -> Result<u128, Error> {
    let size = &said.size;
    let (across, down) = size.tiles();
    let mut sizes = [0; 16];
    // SAFETY: the shim writes that many numbers.
    unsafe { dfv_opj_layout(sizes.as_mut_ptr()) };
    let (tile, component) = (sizes[14] as u128, sizes[15] as u128);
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
    Ok(tables)
}

/// What the tiles of a file have asked for so far.
#[derive(Clone, Copy)]
pub struct Asked {
    /// Bytes of the codestream.
    len: usize,
    /// Bytes that OpenJPEG's lists may take.
    share: u128,
    all: Needs,
    /// Bytes of the lists it holds.
    held: f64,
}

impl Asked {
    pub fn new(len: usize, share: u128) -> Asked {
        Asked { len, share, all: Needs::default(), held: 0.0 }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn held(&self) -> u128 {
        self.held as u128
    }

    pub fn blocks(&self) -> u64 {
        BLOCKS + BLOCKS_A_BYTE * self.len as u64
    }

    /// One tile more: bytes of its lists, and whether those of the tiles
    /// before it have to go first.
    pub fn take(&mut self, tile: &Needs) -> Result<(u128, bool), Trouble> {
        let (len, share) = (self.len as f64, self.share as f64);
        let all = &mut self.all;
        *all = Needs { bytes: all.bytes + tile.bytes, precincts: all.precincts + tile.precincts, steps: all.steps + tile.steps };
        if tile.bytes > share {
            return Err(Trouble::Memory);
        }
        if all.steps > STEPS + STEPS_A_BYTE * len || all.precincts > FEW.max(len) || all.bytes > LISTS.max(SPREAD * len) {
            return Err(Trouble::TooMuch);
        }
        self.held += tile.bytes;
        let anew = self.held > share;
        if anew {
            self.held = tile.bytes;
        }
        Ok((tile.bytes as u128, anew))
    }
}
