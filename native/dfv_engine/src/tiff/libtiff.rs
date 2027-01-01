//! What libtiff makes of a page's StripOffsets and StripByteCounts (P5-7
//! review): the repairs `TIFFReadDirectory` makes when it opens the file and
//! the checks `TIFFFillStrip`/`TIFFFillTile` and `DumpModeDecode` make when
//! a piece is read, with their words (libtiff 4.7 as libvips 8.18 ships it;
//! each rule checked with crafted files through pyvips, 2026-12-21).

use super::ifd::Ifd;
use super::Page;

/// `TIFFWarningExtR` texts of `TIFFReadDirectory`.
pub const COUNTS_BOGUS: &str = "Bogus \"StripByteCounts\" field, ignoring and calculating from imagelength";
pub const COUNTS_WRONG: &str = "Wrong \"StripByteCounts\" field, ignoring and calculating from imagelength";
pub const COUNTS_MISSING: &str = "TIFF directory is missing required \"StripByteCounts\" field, calculating from imagelength";

/// The strips or tiles as libtiff takes them.
#[derive(Clone, Debug)]
pub(super) struct Counts {
    pub offsets: Vec<u64>,
    pub counts: Vec<u64>,
    /// libtiff's warning on a list that is too short for the picture
    /// (heard for strips too, but those then fail).
    pub few: Option<&'static str>,
    /// libtiff's warning, when it put counts of its own in place of the file's.
    pub said: Option<&'static str>,
    /// A single uncompressed strip is read as strips of about 8 KB
    /// (`ChopUpSingleUncompressedStrip`): their rows and their bytes.
    chopped: Option<(u64, u64)>,
    /// Bytes of a whole strip (`TIFFStripSize`) or tile, decoded.
    whole: u64,
    tiled: bool,
    file: u64,
}

/// `pieces`: how many the page takes, all planes together. `row`: a row's
/// decoded bytes in one plane (`TIFFScanlineSize`); `piece`: a whole strip's
/// or tile's. Err: libtiff can't open the file.
pub(super) fn counts(ifd: &Ifd, p: &Page, pieces: u64, row: u64, piece: u64, file: u64) -> Result<Counts, String> {
    let separate = p.planar == 2;
    let raw = p.compression == 1;
    let missing = ifd.entry(279).is_none() && ifd.entry(325).is_none();
    // libtiff pads a short list with zeros, and refuses a zero count when it
    // reads the piece; one with no offset is taken as missing as well. A
    // page can call for far more pieces than the file lists.
    let listed = if missing { p.offsets.len() } else { p.offsets.len().min(p.counts.len()) } as u64;
    let n = listed.min(pieces) as usize;
    let mut c = Counts {
        offsets: p.offsets[..n].to_vec(),
        counts: if missing { vec![0; n] } else { p.counts[..n].to_vec() },
        few: match (p.tiled(), (p.offsets.len() as u64) < pieces, !missing && (p.counts.len() as u64) < pieces) {
            (_, false, false) => None,
            (true, true, _) => Some("Incorrect count for \"TileOffsets\"; tag ignored"),
            (true, false, true) => Some("Incorrect count for \"TileByteCounts\"; tag ignored"),
            (false, true, _) => Some("Incorrect count for \"StripOffsets\"; tag ignored"),
            (false, false, true) => Some("Incorrect count for \"StripByteCounts\"; tag ignored"),
        },
        said: None,
        chopped: None,
        whole: piece,
        tiled: p.tiled(),
        file,
    };
    let at = |v: &[u64], i: usize| v.get(i).copied().unwrap_or(0);
    let (o0, c0, c1) = (at(&c.offsets, 0), at(&c.counts, 0), at(&c.counts, 1));
    if missing {
        // MissingRequired: more than one strip in a plane.
        if pieces > if separate { p.spp } else { 1 } {
            return Err("TIFF directory is missing required \"StripByteCounts\" field".into());
        }
        c.said = Some(COUNTS_MISSING);
    } else if pieces == 1 && !c.tiled {
        // ByteCountLooksBad: none; or, stored as plain numbers, more than
        // the file holds or fewer than the rows take.
        let bad = o0 != 0 && (c0 == 0 || raw && (o0 <= file && c0 > file - o0 || (c0 as u128) < row as u128 * p.height as u128));
        c.said = bad.then_some(COUNTS_BOGUS);
    } else if !separate && pieces > 2 && raw && c0 != c1 && c0 != 0 && c1 != 0 {
        c.said = Some(COUNTS_WRONG);
    }
    if raw && pieces == 1 && !c.tiled && row > 0 {
        let rows = (8192 / row).max(1);
        c.chopped = (rows < p.rowsperstrip.min(p.height)).then_some((rows, rows * row));
    }
    if c.said.is_none() {
        return Ok(c);
    }
    // EstimateStripByteCounts.
    if !raw {
        // What the file holds besides its header, the directory and the
        // values the directory points to; shared among the planes.
        let big = ifd.layout.big;
        let (head, entry, fits) = if big { (16 + 8 + 8, 20, 8) } else { (8 + 2 + 4, 12, 4) };
        let values: u64 = ifd
            .entries
            .iter()
            .map(|e| super::ifd::type_size(e.typ).unwrap_or(0).saturating_mul(e.count))
            .filter(|&n| n > fits)
            .fold(0, u64::saturating_add);
        let taken = (head + entry * ifd.entries.len() as u64).saturating_add(values);
        let mut space = if file < taken { file } else { file - taken };
        if separate {
            space /= p.spp.max(1);
        }
        c.counts.fill(space);
        if let (Some(last), Some(&o)) = (c.counts.last_mut(), c.offsets.last()) {
            if o.saturating_add(space) > file {
                *last = file.saturating_sub(o);
            }
        }
    } else if c.tiled {
        c.counts.fill(piece);
    } else {
        // Rows shared out evenly, whatever RowsPerStrip says.
        let per_plane = if separate { pieces / p.spp.max(1) } else { pieces };
        c.counts.fill(row.saturating_mul(p.height / per_plane.max(1)));
    }
    Ok(c)
}

impl Counts {
    /// The most bytes a piece takes in the file, as `piece` gives them.
    pub fn most(&self) -> u64 {
        let limit = (self.whole.saturating_mul(10)).saturating_add(4096).max(1 << 20);
        self.counts.iter().copied().max().unwrap_or(0).min(limit).min(self.file)
    }

    /// Whether piece `i` isn't in the file, and the file says so.
    pub fn left_out(&self, i: usize) -> bool {
        (self.counts.get(i), self.offsets.get(i)) == (Some(&0), Some(&0))
    }

    fn what(&self) -> &'static str {
        if self.tiled {
            "tile"
        } else {
            "strip"
        }
    }

    /// `TIFFFillStrip`/`TIFFFillTile`: where piece `i`'s bytes are, `before`
    /// being the row libtiff stands at (`tif_row`: the piece before's first,
    /// None at the start). A count out of all proportion is cut down, with a
    /// warning (`said`). Err: libtiff's words.
    pub fn piece(&self, i: usize, before: Option<u32>, said: &mut Vec<String>) -> Result<(u64, u64), String> {
        let what = self.what();
        let count = self.counts.get(i).copied().unwrap_or(0);
        if count == 0 || count > i64::MAX as u64 {
            return Err(format!("Invalid {what} byte count {count}, {what} {i}"));
        }
        let mut n = count;
        if n > 1 << 20 && self.whole != 0 && (n - 4096) / 10 > self.whole {
            n = self.whole * 10 + 4096;
            said.push(format!("Too large {what} byte count {count}, {what} {i}. Limiting to {n}"));
        }
        let o = self.offsets[i];
        let mut held = self.file.saturating_sub(o);
        if held < n {
            let mut before = before;
            if let Some((rows, bytes)) = self.chopped {
                // The first of its strips that is not all there.
                let k = held / bytes;
                n = bytes.min(n - k * bytes);
                held -= k * bytes;
                before = k.checked_sub(1).map(|k| (k * rows) as u32);
            }
            // tif_row starts at -1.
            let row = before.unwrap_or(u32::MAX);
            return Err(format!("Read error at scanline {row}; got {held} bytes, expected {n}"));
        }
        Ok((o, n))
    }
}

/// `DumpModeDecode`: `count` bytes stored for a piece of `want`, starting at
/// `row`. Its byte count is the most it gives, whatever lies after it.
pub(super) fn dump_mode(row: usize, count: u64, want: u64) -> Result<(), String> {
    if count < want {
        return Err(format!(
            "Not enough data for scanline {row}, expected a request for at most {count} bytes, got a request for {want} bytes"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counts_of(offsets: &[u64], counts: &[u64], whole: u64, file: u64) -> Counts {
        Counts {
            offsets: offsets.to_vec(),
            counts: counts.to_vec(),
            few: None,
            said: None,
            chopped: None,
            whole,
            tiled: false,
            file,
        }
    }

    /// Words from pyvips 8.18 on crafted files (2026-12-21).
    #[test]
    fn a_strips_place_as_libtiff_checks_it() {
        let mut said = Vec::new();
        let c = counts_of(&[8, 1000, 1900], &[992, 0, 200], 1024, 2000);
        assert_eq!(c.piece(0, None, &mut said), Ok((8, 992)));
        assert_eq!(c.piece(1, Some(0), &mut said), Err("Invalid strip byte count 0, strip 1".into()));
        assert_eq!(c.piece(2, Some(16), &mut said), Err("Read error at scanline 16; got 100 bytes, expected 200".into()));
        // The first strip: libtiff stands before the first row.
        assert_eq!(
            counts_of(&[1900], &[200], 1024, 2000).piece(0, None, &mut said),
            Err("Read error at scanline 4294967295; got 100 bytes, expected 200".into())
        );
        // One past the end of a short list.
        assert_eq!(c.piece(3, Some(32), &mut said), Err("Invalid strip byte count 0, strip 3".into()));
        assert!(said.is_empty());
        // Tiles by their name.
        let tiles = Counts { tiled: true, ..c };
        assert_eq!(tiles.piece(1, None, &mut said), Err("Invalid tile byte count 0, tile 1".into()));
    }

    #[test]
    fn a_count_out_of_all_proportion_is_cut_down() {
        let mut said = Vec::new();
        let c = counts_of(&[8, 8], &[1_500_000, 1 << 20], 1024, 2_000_000);
        assert_eq!(c.piece(0, None, &mut said), Ok((8, 14_336)));
        assert_eq!(said, ["Too large strip byte count 1500000, strip 0. Limiting to 14336"]);
        // Up to a mebibyte is left alone.
        assert_eq!(c.piece(1, None, &mut said), Ok((8, 1 << 20)));
        assert_eq!(said.len(), 1);
        // What a task may copy of a piece, whatever the file says.
        assert_eq!(c.most(), 1 << 20);
        assert_eq!(counts_of(&[8], &[u64::MAX], 1 << 20, 1 << 40).most(), 10 * (1 << 20) + 4096);
        assert_eq!(counts_of(&[8], &[u64::MAX], 1 << 20, 5000).most(), 5000);
    }

    /// A single uncompressed strip is read as strips of about 8 KB: the
    /// error is the first of those that is not all there.
    #[test]
    fn a_chopped_strip_fails_at_its_own_small_strip() {
        let c = Counts { chopped: Some((8, 8000)), ..counts_of(&[8], &[100_000], 100_000, 20_008) };
        assert_eq!(c.piece(0, None, &mut Vec::new()), Err("Read error at scanline 8; got 4000 bytes, expected 8000".into()));
    }

    #[test]
    fn a_plain_strip_gives_no_more_than_its_byte_count() {
        assert_eq!(dump_mode(16, 1024, 1024), Ok(()));
        assert_eq!(dump_mode(16, 1100, 1024), Ok(()));
        assert_eq!(
            dump_mode(16, 100, 1024),
            Err("Not enough data for scanline 16, expected a request for at most 100 bytes, got a request for 1024 bytes".into())
        );
    }
}
