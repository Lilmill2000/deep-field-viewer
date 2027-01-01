//! Run lengths, as Radiance HDR, Photoshop and SGI write them: a byte that
//! says how many there are of the one that follows it, or how many different
//! ones follow.

use super::pnm::{in_order, room, Cut};
use super::{Out, Page};
use crate::export::jpeg::Stop;
use crate::export::Refusal;

/// A format's way of writing them.
pub struct Runs {
    /// The shortest run that is written as one.
    pub least: usize,
    /// The longest one, and the most bytes that are written as they are at a time.
    pub most: usize,
    pub most_other: usize,
    /// The byte in front of a run of so many, and in front of so many others.
    pub run: fn(usize) -> u8,
    pub other: fn(usize) -> u8,
}

impl Runs {
    /// The most that `n` bytes are packed: one more for each `most_other`.
    pub fn at_most(&self, n: usize) -> usize {
        n + n / self.most_other + 2
    }

    /// Append `src` to `out`.
    pub fn pack(&self, src: &[u8], out: &mut Vec<u8>) {
        // (The room is there at once.)
        out.reserve(self.at_most(src.len()));
        let mut others = 0;
        let mut at = 0;
        // (Two alike are never a run, in no format: in a photo they are everywhere.)
        debug_assert!(self.least > 2);
        while let Some(start) = three_alike(src, at) {
            at = start;
            let v = src[at];
            let end = at + src[at..].iter().take(self.most).position(|&s| s != v).unwrap_or(self.most.min(src.len() - at));
            if end - at >= self.least {
                self.as_they_are(&src[others..at], out);
                out.extend_from_slice(&[(self.run)(end - at), v]);
                others = end;
            }
            at = end;
        }
        self.as_they_are(&src[others..], out);
    }

    /// Write `n` lines of `line` bytes, each filled by `make` and packed by
    /// itself, on all cores; `end` stands behind each. `told` how many are
    /// done. How long every line came out.
    #[allow(clippy::too_many_arguments)]
    pub fn lines(
        &self,
        page: &Page,
        out: &mut dyn Out,
        n: u32,
        line: usize,
        make: &(dyn Fn(u32, &mut [u8]) + Sync),
        end: &[u8],
        told: &dyn Fn(u32),
    ) -> Result<Vec<u32>, Refusal> {
        let cut = Cut::new(n, line);
        let mut lengths = Vec::new();
        crate::room::more(&mut lengths, n as usize).map_err(Refusal::Words)?;
        let pack = |k: usize, buf: &mut Vec<u8>| {
            let band = cut.band(k);
            let done = band.end;
            // In front of the packed lines how long each is.
            buf.clear();
            room(buf, band.len() * (4 + self.at_most(line) + end.len()))?;
            buf.resize(band.len() * 4, 0);
            let mut raw = vec![0; line];
            for (i, y) in band.enumerate() {
                make(y, &mut raw);
                let from = buf.len();
                self.pack(&raw, buf);
                buf.extend_from_slice(end);
                let len = (buf.len() - from) as u32;
                buf[i * 4..][..4].copy_from_slice(&len.to_le_bytes());
            }
            Ok(done)
        };
        in_order(page, cut.bands(), 2 * page.threads.max(1), &pack, &mut |buf, done| {
            let (lens, packed) = buf.split_at((done as usize - lengths.len()) * 4);
            lengths.extend(lens.as_chunks().0.iter().map(|n| u32::from_le_bytes(*n)));
            out.write_all(packed).map_err(Stop::Io)?;
            told(done);
            Ok(())
        })?;
        Ok(lengths)
    }

    fn as_they_are(&self, src: &[u8], out: &mut Vec<u8>) {
        for src in src.chunks(self.most_other) {
            out.push((self.other)(src.len()));
            out.extend_from_slice(src);
        }
    }
}

/// Where from `at` on the first three bytes that are the same begin.
fn three_alike(src: &[u8], mut at: usize) -> Option<usize> {
    const LOW: u64 = u64::from_le_bytes([1; 8]);
    while let Some(ten) = src.get(at..at + 10) {
        let eight = |i: usize| u64::from_le_bytes(ten[i..i + 8].try_into().expect("8 bytes"));
        // 0 in each byte that is the same as the next two.
        let other = (eight(0) ^ eight(1)) | (eight(0) ^ eight(2));
        let zeros = other.wrapping_sub(LOW) & !other & (LOW << 7);
        if zeros != 0 {
            // (The lowest that is marked is a 0; those above it may not be.)
            return Some(at + zeros.trailing_zeros() as usize / 8);
        }
        at += 8;
    }
    Some(at + src.get(at..)?.windows(3).position(|t| t[0] == t[1] && t[1] == t[2])?)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// As a search byte by byte finds them, with bytes that differ by one bit among them.
    #[test]
    fn three_alike_are_found() {
        let mut dice = 1u32;
        for len in 0..200usize {
            for values in [2u32, 3, 255] {
                let src: Vec<u8> = (0..len)
                    .map(|_| {
                        dice = dice.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                        ((dice >> 16) % values) as u8
                    })
                    .collect();
                for at in 0..=len {
                    let want = (at..len.saturating_sub(2)).find(|&i| src[i] == src[i + 1] && src[i] == src[i + 2]);
                    assert_eq!(three_alike(&src, at), want, "{src:?} from {at}");
                }
            }
        }
    }

    /// Every length of run and of others, at every place of a row.
    #[test]
    fn there_and_back() {
        // (A run is a number under 128, others one from 128 on.)
        let way = Runs { least: 3, most: 127, most_other: 128, run: |n| n as u8, other: |n| (n + 127) as u8 };
        let back = |mut packed: &[u8]| {
            let mut out = Vec::new();
            while let [n, rest @ ..] = packed {
                let used = if *n < 128 {
                    assert!((3..128).contains(n));
                    out.extend(std::iter::repeat_n(rest[0], *n as usize));
                    1
                } else {
                    let n = *n as usize - 127;
                    out.extend_from_slice(&rest[..n]);
                    n
                };
                packed = &rest[used..];
            }
            out
        };
        for run in 1..400usize {
            for (before, after) in [(0, 0), (1, 0), (0, 1), (2, 5), (127, 1), (128, 3), (129, 200)] {
                let other = |n: usize| (0..n).map(|i| (i % 7) as u8);
                let src: Vec<u8> = other(before).chain(std::iter::repeat_n(9, run)).chain(other(after)).collect();
                let mut packed = vec![];
                way.pack(&src, &mut packed);
                assert_eq!(back(&packed), src, "{before} {run} {after}");
                let tail = if run % 127 < 3 { 2 + run % 127 } else { 0 };
                let most = before + before.div_ceil(128) + run.div_ceil(127) * 2 + after + after.div_ceil(128) + tail;
                assert!(packed.len() <= most, "{before} {run} {after}: {} bytes, {most}", packed.len());
            }
        }
        let mut packed = vec![];
        way.pack(&[], &mut packed);
        assert!(packed.is_empty());
    }
}
