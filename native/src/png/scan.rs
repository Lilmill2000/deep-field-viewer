//! Finding the slabs of a PNG that the parallel writer made.
//!
//! Only chunk headers are read, so this costs microseconds, and an ordinary
//! PNG is turned away at its first IDAT. Anything that is not a complete,
//! well-formed slab file is "not ours": the app then opens it the ordinary
//! way, which copes with (or reports) whatever is wrong with it.

/// What the app needs to know to read the slabs. Mirrored in native.py.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PngInfo {
    pub width: u32,
    pub height: u32,
    /// Rows in every slab but the last.
    pub rows_per: u32,
    /// dfSL version: 1 = every row uses the Sub filter, 2 = any filter.
    pub version: u32,
    /// Slabs of pixels (the closing IDAT that holds the Adler-32 is not counted).
    pub n_slabs: u32,
    /// pHYs: pixels per unit, and 1 when the unit is the metre. All zero without a pHYs chunk.
    pub phys_x: u32,
    pub phys_y: u32,
    pub phys_unit: u32,
    /// Where the compressed ICC profile lies in the file (a zlib stream); length 0 = none.
    pub icc_offset: u64,
    pub icc_len: u64,
}

pub enum Scan {
    /// A slab file: its header facts and the (offset, length) of each slab's IDAT payload.
    Slabs(PngInfo, Vec<(u64, u64)>),
    /// Not a file to read slab by slab, and why.
    NotOurs(&'static str),
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

pub fn scan(file: &[u8]) -> Scan {
    use Scan::NotOurs;
    if file.len() < 8 || &file[..8] != b"\x89PNG\r\n\x1a\n" {
        return NotOurs("not a PNG file");
    }
    let mut info = PngInfo::default();
    let mut seen_header = false;
    let mut idat: Vec<(u64, u64)> = Vec::new();
    let mut at = 8usize;
    let mut ended = false;
    // Every turn moves on by at least 12 bytes, so this ends.
    while file.len() - at >= 8 {
        let size = be32(&file[at..]) as usize;
        let tag = &file[at + 4..at + 8];
        let data = at + 8;
        // Each chunk must lie in the file whole, CRC included.
        let Some(next) = data.checked_add(size).and_then(|e| e.checked_add(4)).filter(|e| *e <= file.len()) else {
            return NotOurs("the file ends in the middle of a chunk");
        };
        let body = &file[data..data + size];
        if !seen_header && tag != b"IHDR" {
            return NotOurs("no IHDR chunk at the start");
        }
        match tag {
            b"IHDR" => {
                if seen_header || size != 13 {
                    return NotOurs("bad IHDR chunk");
                }
                seen_header = true;
                info.width = be32(body);
                info.height = be32(&body[4..]);
                // 8 bits, RGB, deflate, standard filters, not interlaced
                if body[8..13] != [8, 2, 0, 0, 0] {
                    return NotOurs("not a plain 8-bit RGB PNG");
                }
                if info.width == 0 || info.height == 0 || info.width > 0x7FFF_FFFF || info.height > 0x7FFF_FFFF {
                    return NotOurs("impossible image size");
                }
            }
            b"dfSL" => {
                if size < 5 || info.rows_per != 0 {
                    return NotOurs("bad dfSL chunk");
                }
                info.version = body[0] as u32;
                info.rows_per = be32(&body[1..]);
                if !(1..=2).contains(&info.version) || info.rows_per == 0 {
                    return NotOurs("a dfSL chunk of a kind this version does not know");
                }
            }
            b"iCCP" => {
                // keyword, NUL, compression method (0), then the zlib stream
                if let Some(nul) = body.iter().take(80).position(|&b| b == 0) {
                    if body.get(nul + 1) == Some(&0) {
                        info.icc_offset = (data + nul + 2) as u64;
                        info.icc_len = (size - nul - 2) as u64;
                    }
                }
            }
            b"pHYs" if size == 9 => {
                info.phys_x = be32(body);
                info.phys_y = be32(&body[4..]);
                info.phys_unit = body[8] as u32;
            }
            b"IDAT" => {
                if info.rows_per == 0 {
                    return NotOurs("an ordinary PNG (no dfSL chunk)");
                }
                idat.push((data as u64, size as u64));
            }
            b"IEND" => {
                ended = true;
                break;
            }
            _ => {}
        }
        at = next;
    }
    // A missing IEND is forgiven when every chunk before it is whole; a file
    // that stops anywhere else is not.
    if !ended && at != file.len() {
        return NotOurs("the file ends in the middle of a chunk");
    }
    if info.rows_per == 0 {
        return NotOurs("an ordinary PNG (no dfSL chunk)");
    }
    let slabs = info.height.div_ceil(info.rows_per) as usize;
    // One IDAT a slab and a last one for the four bytes of the Adler-32. A
    // file that an editor rewrote but left the dfSL chunk in fails this.
    if idat.len() != slabs + 1 || idat[slabs].1 != 4 {
        return NotOurs("the IDAT chunks do not match the dfSL chunk");
    }
    idat.truncate(slabs);
    info.n_slabs = slabs as u32;
    Scan::Slabs(info, idat)
}
