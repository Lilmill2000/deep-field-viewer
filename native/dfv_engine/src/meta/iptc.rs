//! The IPTC records (IIM 4): a row of data sets, each `1C`, its record, its
//! number, its length and its bytes. Photoshop, and after it every file format,
//! keeps them as image resource 1028.

use super::holders::{Source, What};
use super::{be16, copy, put, MAX_BLOCK};
use crate::sniff::Kind;

/// The records in `data`, a whole file of `kind`; None when it has none.
pub fn find(kind: Kind, data: &[u8]) -> Option<Vec<u8>> {
    found(&Source::new(kind, data, None))
}

pub(super) fn found(source: &Source) -> Option<Vec<u8>> {
    source.find(What::Iptc).filter(|b| b.first() == Some(&0x1C))
}

/// The data sets of record 2 that say where the picture was taken, or where
/// what it shows is: content location (code and name), city, sublocation,
/// province, country code and country.
const PLACES: [u8; 7] = [26, 27, 90, 92, 95, 100, 101];

/// The records for a saved picture: as they were, but without a preview of the
/// source and what record 3 on says of its samples; with `no_location` without
/// the place names. Records that break off keep what comes before. None when
/// nothing is left.
pub fn for_saving(block: &[u8], no_location: bool) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    out.try_reserve_exact(block.len().min(MAX_BLOCK)).ok()?;
    let mut rest = block;
    while let Some((record, number, len)) = data_set(rest) {
        let (set, after) = rest.split_at(len);
        rest = after;
        let dropped = match (record, number) {
            (2, 200..=202) | (3, _) | (7..=9, _) => true,
            (2, n) => no_location && PLACES.contains(&n),
            _ => false,
        };
        if !dropped {
            put(&mut out, set)?;
        }
    }
    (!out.is_empty()).then_some(out)
}

/// Whether the records can be read, the first of them at least.
pub fn is_sound(block: &[u8]) -> bool {
    data_set(block).is_some()
}

/// The data set at the start of `data`: its record, its number and its length
/// in all. None at the end, or where it isn't one or runs past it.
fn data_set(data: &[u8]) -> Option<(u8, u8, usize)> {
    let &[0x1C, record, number, high, _, ..] = data else { return None };
    let (head, len) = if high & 0x80 == 0 {
        (5, be16(data, 3)?)
    } else {
        // An extended one: the length's own length, then the length.
        let n = be16(data, 3)? & 0x7FFF;
        let digits = data.get(5..5 + n).filter(|_| (1..=8).contains(&n))?;
        (5 + n, digits.iter().try_fold(0usize, |v, &d| v.checked_mul(256)?.checked_add(d as usize))?)
    };
    let all = head.checked_add(len)?;
    (all <= data.len()).then_some((record, number, all))
}

/// The records as Photoshop's image resource 1028, which is what a JPEG's
/// APP13, a PNG's raw profile and a PSD hold.
pub fn resource(records: &[u8]) -> Option<Vec<u8>> {
    let mut out = copy(b"8BIM\x04\x04\0\0")?;
    put(&mut out, &u32::try_from(records.len()).ok()?.to_be_bytes())?;
    put(&mut out, records)?;
    put(&mut out, &[0][..records.len() % 2])?;
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(record: u8, number: u8, value: &[u8]) -> Vec<u8> {
        [&[0x1C, record, number][..], &(value.len() as u16).to_be_bytes(), value].concat()
    }

    #[test]
    fn places_go_and_the_rest_stays_as_it_is() {
        let kept = [set(1, 90, b"\x1b%G"), set(2, 0, &[0, 4]), set(2, 5, b"Title"), set(2, 25, b"sea"), set(2, 116, b"(c) me")];
        let places = [26, 27, 90, 92, 95, 100, 101].map(|n| set(2, n, b"Newtown"));
        let all = [kept.concat(), places.concat(), set(2, 120, b"caption")].concat();
        assert_eq!(for_saving(&all, false).as_deref(), Some(&all[..]));
        assert_eq!(for_saving(&all, true).unwrap(), [kept.concat(), set(2, 120, b"caption")].concat());
        assert_eq!(for_saving(&places.concat(), true), None);
    }

    #[test]
    fn previews_go_and_what_breaks_off_is_left_out() {
        // An extended length: 4 bytes long, 70,000 bytes of preview.
        let mut long = vec![0x1C, 2, 202, 0x80, 4];
        long.extend_from_slice(&70_000u32.to_be_bytes());
        long.resize(long.len() + 70_000, 7);
        let title = set(2, 5, b"Title");
        assert_eq!(for_saving(&[&long[..], &title].concat(), false).as_deref(), Some(&title[..]));
        for cut in 0..title.len() {
            assert_eq!(for_saving(&[&title[..], &title[..cut]].concat(), false).as_deref(), Some(&title[..]), "{cut}");
        }
        // A length of its length that no file has.
        for n in [0u8, 9, 255] {
            assert_eq!(for_saving(&[0x1C, 2, 5, 0x80, n, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF], false), None);
        }
        assert_eq!(for_saving(b"", false), None);
        assert_eq!(for_saving(b"not IPTC", false), None);
    }

    #[test]
    fn a_resource_has_an_even_length() {
        assert_eq!(resource(b"\x1C\x02\x05\0\x01a").unwrap(), b"8BIM\x04\x04\0\0\0\0\0\x06\x1C\x02\x05\0\x01a");
        assert_eq!(resource(b"abc").unwrap(), b"8BIM\x04\x04\0\0\0\0\0\x03abc\0");
    }
}
