//! JPEG XR: what a file's directory says, on every system, and its reader: on
//! Windows the system's own codec (`jxr/wic.rs`). F12 gives the other systems
//! theirs; until then the kind is refused there as one not read
//! ([`Kind::dropped`](crate::sniff::Kind::dropped)).

use super::le32;

#[cfg(windows)]
mod wic;
#[cfg(windows)]
pub use wic::{read, read_wic};

/// JPEG XR is read on this system (`kinds` asks, on every one): F12 turns the
/// others on.
pub const READY: bool = cfg!(windows);

/// The picture in `data`, a whole file.
#[cfg(not(windows))]
pub fn read(data: &[u8], budget: crate::budget::Budget) -> super::Read {
    let _ = (data, budget);
    Err(crate::small::Refused::Error(super::dropped_kind(crate::sniff::Kind::JpegXr)))
}

fn le16(d: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(d.get(at..at + 2)?.try_into().ok()?))
}

/// The tags of a JPEG XR file's first directory, as `_jxr_cut_short` reads
/// them (tag -> value or offset); None where `struct.unpack_from` would fail.
pub fn tags(data: &[u8]) -> Option<Vec<(u16, u16, u32, u32)>> {
    let at = le32(data, 4)? as usize;
    let count = le16(data, at)? as usize;
    let mut tags = Vec::with_capacity(count);
    for i in 0..count {
        let e = at.checked_add(2 + 12 * i)?;
        tags.push((le16(data, e)?, le16(data, e + 2)?, le32(data, e + 4)?, le32(data, e + 8)?));
    }
    Some(tags)
}

/// `formats._jxr_cut_short`.
pub fn cut_short(data: &[u8]) -> bool {
    let Some(tags) = tags(data) else { return true };
    // dict(): the last of a repeated tag wins.
    let get = |t: u16| tags.iter().rev().find(|e| e.0 == t).map_or(0u64, |e| e.3 as u64);
    let n = data.len() as u64;
    get(0xBCC0) + get(0xBCC1) > n || get(0xBCC2) >= n
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_jxr_directories_count_as_cut() {
        assert!(cut_short(b"II\xbc\x01"));
        assert!(cut_short(b"II\xbc\x01\x08\0\0\0\x01\0"));
    }
}
