//! Where libvips stops reading a JPEG (P5-7 review).
//!
//! libvips decodes a JPEG's rows and never calls `jpeg_finish_decompress`:
//! a file whose only scan holds every component is read up to the end of
//! that scan, and nothing past it is looked at. TurboJPEG always finishes
//! (`tj3Decompress8`), so a damaged segment after the last row stopped it
//! where Python shows the picture. [`tail`] finds where the decoder stands
//! once the last row is out, so that TurboJPEG can be given the file up to
//! there, with an end marker of its own ([`Tail::cut`]). A file of several
//! scans is read to its end marker before the first row, by libvips too:
//! nothing is cut there.
//!
//! It also counts the warnings libjpeg gives over restart markers that are
//! lost or out of turn: libvips calls the hundredth warning an error, which
//! TurboJPEG has no such limit for (it gives the first warning's words and
//! no count).

use crate::error::Error;
use crate::jpeg::rare::VIPS_RAN_OUT;
use crate::jpeg::segments::segments_loose;
use crate::messages;

/// How many of libjpeg's warnings libvips takes before it calls the file an
/// error (probed with pyvips 8.18 on files of 98 to 120 lost restart
/// markers, 2026-12-21).
const MOST_WARNINGS: usize = 100;

/// How the data after a JPEG's headers ends, as libjpeg reads it for libvips.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Tail {
    /// One scan of every component: the rows come as it is read, and nothing
    /// after it is looked at.
    pub single: bool,
    /// One scan: the marker the decoder stands at after the last row (the
    /// index of its `FF`). None when the file ran out first.
    pub end: Option<usize>,
    /// The file ends before the scan does (one scan), or before the end
    /// marker (several).
    pub ran_out: bool,
    /// Restart markers were lost or out of turn.
    pub resynced: bool,
    /// The words of libjpeg's hundredth warning, when the restart markers
    /// alone give that many.
    pub hundredth: Option<String>,
}

impl Tail {
    /// The file up to where the decoder stands, with an end marker there:
    /// None when it has one there already, or is to be read as it is.
    pub fn cut(&self, data: &[u8]) -> Result<Option<Vec<u8>>, Error> {
        let Some(end) = self.end.filter(|&p| data.get(p + 1) != Some(&0xD9)) else { return Ok(None) };
        let mut copy = Vec::new();
        copy.try_reserve_exact(end + 2).map_err(|_| Error::memory(messages::NO_MEMORY_TO_READ))?;
        copy.extend_from_slice(&data[..end]);
        copy.extend_from_slice(&[0xFF, 0xD9]);
        Ok(Some(copy))
    }
}

/// Whether the frame `sof` (a SOFn marker) is progressive.
fn progressive(sof: u8) -> bool {
    matches!(sof, 0xC2 | 0xC6 | 0xCA | 0xCE)
}

/// The first scan's facts: whether it holds the whole picture, where its
/// data starts, and how many restart markers belong in it.
fn first_scan(data: &[u8]) -> Option<(bool, usize, u64)> {
    let segs = segments_loose(data).ok()?;
    let sof = segs.iter().find(|s| matches!(s.marker, 0xC0..=0xCF) && !matches!(s.marker, 0xC4 | 0xC8 | 0xCC))?;
    let sos = segs.last().filter(|s| s.marker == 0xDA)?;
    let f = &data[sof.start..sof.end];
    let comps = *f.get(5)? as usize;
    let single = !progressive(sof.marker) && *data[sos.start..sos.end].first()? as usize == comps;
    let every = segs
        .iter()
        .rfind(|s| s.marker == 0xDD)
        .and_then(|s| data[s.start..s.end].get(..2))
        .map_or(0, |b| (b[0] as u64) << 8 | b[1] as u64);
    let (h, w) = ((f[1] as u64) << 8 | f[2] as u64, (f[3] as u64) << 8 | f[4] as u64);
    // libjpeg's MCUs: a lossless file's data units are samples, not blocks;
    // one component alone is not interleaved.
    let unit = if matches!(sof.marker, 0xC3 | 0xC7 | 0xCB | 0xCF) { 1 } else { 8 };
    let (mut mh, mut mv) = (1, 1);
    if comps > 1 {
        for c in f.get(6..6 + 3 * comps)?.chunks_exact(3) {
            (mh, mv) = (mh.max((c[1] >> 4) as u64), mv.max((c[1] & 15) as u64));
        }
    }
    let mcus = w.div_ceil(mh * unit) * h.div_ceil(mv * unit);
    let restarts = if every == 0 { 0 } else { mcus.div_ceil(every).saturating_sub(1) };
    Some((single, sos.end, restarts))
}

/// Whether the first scan holds the whole picture (nothing past it is
/// needed, and libjpeg keeps no whole-picture buffer).
pub(crate) fn one_scan(data: &[u8]) -> bool {
    first_scan(data).is_some_and(|(single, ..)| single)
}

/// See the module's notes. None when the headers do not walk to a scan.
pub(crate) fn tail(data: &[u8]) -> Option<Tail> {
    let (single, start, restarts) = first_scan(data)?;
    if !single {
        return Some(Tail { single, end: None, ran_out: !ends(data, start), resynced: false, hundredth: None });
    }
    // libjpeg's restart markers (`read_restart_marker` and
    // `jpeg_resync_to_restart`, jdmarker.c), without the decoding between
    // them: the marker a segment ends at is the next one in the data.
    const HIT_MARKER: &str = "Corrupt JPEG data: premature end of data segment";
    let mut t = Tail { single, end: None, ran_out: false, resynced: false, hundredth: None };
    let mut warnings = 0;
    let mut pos = start;
    // The marker read and not passed (`unread_marker`), and whether the
    // decoder gave up on data until the next restart (`insufficient_data`).
    let mut pending: Option<(u8, usize)> = None;
    let mut starved = false;
    let mut want = 0u8;
    let warn = |t: &mut Tail, warnings: &mut usize, words: &dyn Fn() -> String| {
        *warnings += 1;
        if *warnings == MOST_WARNINGS {
            t.hundredth = Some(words());
        }
    };
    let next = |t: &mut Tail, warnings: &mut usize, pos: &mut usize| match next_marker(data, *pos) {
        Some(p) => {
            *pos = p + 2;
            (data[p + 1], p)
        }
        None => {
            // Past the end libjpeg is handed end markers.
            if !t.ran_out {
                t.ran_out = true;
                warn(t, warnings, &|| VIPS_RAN_OUT.into());
            }
            *pos = data.len();
            (0xD9, data.len())
        }
    };
    for _ in 0..restarts {
        let (mut m, mut at) = match pending.take() {
            Some(p) => p,
            None => next(&mut t, &mut warnings, &mut pos),
        };
        if m != 0xD0 + want {
            t.resynced = true;
            warn(&mut t, &mut warnings, &|| format!("Corrupt JPEG data: found marker 0x{m:02x} instead of RST{want}"));
            loop {
                let ahead = m.wrapping_sub(0xD0 + want) & 7;
                match m {
                    // Not a marker of a JPEG, or one of the last two restarts: on to the next.
                    0..=0xBF => {}
                    0xD0..=0xD7 if ahead >= 6 => {}
                    // The wanted one, or too far off: passed, and data read after it.
                    0xD0..=0xD7 if !matches!(ahead, 1 | 2) => break,
                    // Another marker, or one of the next two restarts: this
                    // segment is taken as empty.
                    _ => {
                        pending = Some((m, at));
                        break;
                    }
                }
                (m, at) = next(&mut t, &mut warnings, &mut pos);
            }
        }
        if pending.is_none() {
            starved = false;
        } else if !starved {
            starved = true;
            warn(&mut t, &mut warnings, &|| HIT_MARKER.into());
        }
        if t.hundredth.is_some() {
            return Some(t);
        }
        want = (want + 1) & 7;
    }
    let (_, at) = match pending {
        Some(p) => p,
        None => next(&mut t, &mut warnings, &mut pos),
    };
    t.end = Some(at).filter(|&p| p < data.len());
    Some(t)
}

/// The next marker from `from`: the index of the `FF` right before a byte
/// that is neither `00` (a stuffed zero) nor `FF` (fill).
fn next_marker(data: &[u8], from: usize) -> Option<usize> {
    let mut i = from;
    while i + 1 < data.len() {
        if data[i] == 0xFF && !matches!(data[i + 1], 0x00 | 0xFF) {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Whether libjpeg, reading on from the scan data at `from`, comes to the
/// end marker, or to a marker it stops at with an error, before the file
/// ends.
fn ends(data: &[u8], from: usize) -> bool {
    let mut i = from;
    while let Some(p) = next_marker(data, i) {
        match data[p + 1] {
            0xD0..=0xD7 | 0x01 => i = p + 2,
            m @ (0xC4 | 0xCC | 0xDA..=0xEF | 0xFE) => {
                let Some(len) = data.get(p + 2..p + 4) else { return false };
                // "Bogus DQT index", "Bogus DHT index": the first table's.
                match (m, data.get(p + 4)) {
                    (0xDB, Some(t)) if t & 15 > 3 => return true,
                    (0xC4, Some(t)) if t & 0xEF > 3 => return true,
                    _ => {}
                }
                i = p + 2 + ((len[0] as usize) << 8 | len[1] as usize).max(2);
                if i > data.len() {
                    return false;
                }
            }
            // The end marker, a second SOI or frame, or no marker libjpeg knows.
            _ => return true,
        }
    }
    false
}

/// Whether a JPEG's data goes on to its end marker (`jpeg_finish_decompress`
/// gets there: what Pillow needs, "image file is truncated" otherwise).
pub(crate) fn finishes(data: &[u8]) -> bool {
    first_scan(data).is_some_and(|(_, start, _)| ends(data, start))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `w` x 1 grey lossless frame, a restart interval of `every`, the
    /// scan's header, and `scan`.
    fn file(w: u8, h: u8, every: u8, scan: &[u8]) -> (Vec<u8>, usize) {
        let mut f = vec![0xFF, 0xD8, 0xFF, 0xDD, 0, 4, 0, every];
        f.extend([0xFF, 0xC3, 0, 11, 8, 0, h, 0, w, 1, 1, 0x11, 0]);
        f.extend([0xFF, 0xDA, 0, 8, 1, 1, 0, 1, 0, 0]);
        let start = f.len();
        f.extend_from_slice(scan);
        (f, start)
    }

    fn end(every: u8, scan: &[u8]) -> Tail {
        let (f, start) = file(1, 4, every, scan);
        let mut t = tail(&f).unwrap();
        t.end = t.end.map(|p| p - start);
        t
    }

    #[test]
    fn the_scan_ends_at_the_first_marker() {
        // A stuffed zero and fill bytes are not one.
        let t = end(0, &[1, 0xFF, 0, 2, 0xFF, 0xFF, 0xDB, 0, 9, 0xFF, 0xD9]);
        assert_eq!((t.end, t.ran_out, t.single, t.resynced), (Some(5), false, true, false));
        // Without a restart interval a restart marker ends the data too.
        assert_eq!(end(0, &[1, 0xFF, 0xD0, 2, 0xFF, 0xD9]).end, Some(1));
        let t = end(0, &[1, 2, 0xFF]);
        assert_eq!((t.end, t.ran_out), (None, true));
    }

    #[test]
    fn restart_markers_are_passed_as_libjpeg_passes_them() {
        // Four rows, a restart after each of the first three.
        let good = [1, 0xFF, 0xD0, 2, 0xFF, 0xD1, 3, 0xFF, 0xD2, 4, 0xFF, 0x20, 9, 0xFF, 0xD9];
        let t = end(1, &good);
        assert_eq!((t.end, t.resynced), (Some(10), false));
        // One too far off is taken for the wanted one.
        let mut far = good;
        far[5] = 0xD5;
        let t = end(1, &far);
        assert_eq!((t.end, t.resynced), (Some(10), true));
        // RST2 where RST1 was wanted stays until its turn comes.
        let lost = [1, 0xFF, 0xD0, 2, 0xFF, 0xD2, 4, 0xFF, 0x20, 0xFF, 0xD9];
        assert_eq!(end(1, &lost).end, Some(7));
        // RST0 again (a restart gone by) and FF 20 are read over.
        let past = [1, 0xFF, 0xD0, 2, 0xFF, 0xD0, 2, 0xFF, 0x20, 0xFF, 0xD1, 3, 0xFF, 0xD2, 4, 0xFF, 0xDB, 0xFF, 0xD9];
        assert_eq!(end(1, &past).end, Some(15));
        // Any other marker stays, and the decoder stands there at the end.
        let t = end(1, &[1, 0xFF, 0xD0, 2, 0xFF, 0xDB, 3, 0xFF, 0xD2, 4, 0xFF, 0xD9]);
        assert_eq!((t.end, t.resynced, t.ran_out), (Some(4), true, false));
        // The file ends among them.
        let t = end(1, &[1, 0xFF, 0xD0, 2]);
        assert_eq!((t.end, t.resynced, t.ran_out), (None, true, true));
    }

    #[test]
    fn the_hundredth_warning_is_an_error() {
        // `n` restart markers, each of them four off.
        let scan = |n: usize| -> Vec<u8> {
            (0..n).flat_map(|k| [1, 0xFF, 0xD0 + (k as u8 + 4) % 8]).chain([1, 0xFF, 0xD9]).collect()
        };
        let words = |n: usize| tail(&file(1, n as u8 + 1, 1, &scan(n)).0).unwrap().hundredth;
        assert_eq!(words(99), None);
        assert_eq!(words(100).as_deref(), Some("Corrupt JPEG data: found marker 0xd7 instead of RST3"));
        // An end marker too early: the first row it starves warns as well.
        let early = |n: u8| tail(&file(1, n, 1, &[1, 0xFF, 0xD9]).0).unwrap().hundredth;
        assert_eq!(early(99), None, "98 restarts and the empty data segment");
        assert_eq!(early(101).as_deref(), Some("Corrupt JPEG data: found marker 0xd9 instead of RST2"));
    }

    #[test]
    fn several_scans_are_read_to_the_end_marker() {
        // Two components, a scan of each.
        let mut f = vec![0xFF, 0xD8, 0xFF, 0xC0, 0, 14, 8, 0, 8, 0, 8, 2, 1, 0x11, 0, 2, 0x11, 0];
        for c in 1..=2 {
            f.extend([0xFF, 0xDA, 0, 8, 1, c, 0, 0, 63, 0, 0x55]);
        }
        let t = tail(&f).unwrap();
        assert_eq!((t.single, t.end, t.ran_out), (false, None, true));
        assert!(!finishes(&f));
        f.extend([0xFF, 0xD9]);
        assert!(!tail(&f).unwrap().ran_out && finishes(&f));
        assert_eq!(tail(&f).unwrap().cut(&f).unwrap(), None);
        // An error of libjpeg's before the file ends: it did not run out.
        let body = f.len() - 2;
        for (more, ran_out) in [(&[0xFF, 0xDB, 0, 67, 9][..], false), (&[0xFF, 0xDB, 0, 67], true), (&[0xFF, 0xC0, 0, 14], false), (&[0xFF, 0x20], false)] {
            f.truncate(body);
            f.extend_from_slice(more);
            assert_eq!(tail(&f).unwrap().ran_out, ran_out, "{more:02x?}");
        }
    }

    #[test]
    fn the_cut_file_has_an_end_marker_of_its_own() {
        let (f, start) = file(1, 4, 0, &[1, 2, 0xFF, 0xDB, 0, 9]);
        let cut = tail(&f).unwrap().cut(&f).unwrap().unwrap();
        assert_eq!(cut[start..], [1, 2, 0xFF, 0xD9]);
        let (f, _) = file(1, 4, 0, &[1, 2, 0xFF, 0xD9, 0, 9]);
        assert_eq!(tail(&f).unwrap().cut(&f).unwrap(), None);
    }
}
