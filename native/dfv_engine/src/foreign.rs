//! What is no picture this viewer opens, and never will be (PHASE6_DESIGN 6.1,
//! tier 3): a file that `identify` has no kind for is looked at once more, so
//! that it is told by its name rather than as an unknown one. Known by their
//! contents only; the screens of home computers have none to go by.
//!
//! Asked when an open has failed already: no picture waits for it.

use std::path::Path;

use crate::first_look::{self, HEAD_BYTES};
use crate::messages;
use crate::sniff::{extension, read_up_to};

/// What such a file is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Foreign {
    /// Drawings and pages, of a program that can export them.
    Drawing(&'static str),
    /// Pictures packed in a way only their makers' programs read.
    Packed(&'static str),
    /// A body in many slices.
    Volume(&'static str),
    Video,
}

const DRAWINGS: [(&[u8], &str); 11] = [
    (b"%!PS", "a PostScript"),
    (b"\x04%!PS", "a PostScript"),
    (b"\xC5\xD0\xD3\xC6", "a PostScript"),
    (b"\xD7\xCD\xC6\x9A", "a WMF"),
    (b"\x01\0\x09\0\0\x03", "a WMF"),
    (b"\x02\0\x09\0\0\x03", "a WMF"),
    (b"AC10", "an AutoCAD"),
    (b"BEGMF", "a CGM"),
    (b"BegMF", "a CGM"),
    (b"\0\xFFKA", "an Affinity"),
    (b"\x06\x06\xED\xF5\xD8\x1D\x46\xE5\xBD\x31\xEF\xE7\xFE\x74\xB7\x1D", "an InDesign"),
];
const VIDEOS: [&[u8]; 7] =
    [b"\x1A\x45\xDF\xA3", b"\x30\x26\xB2\x75\x8E\x66\xCF\x11", b"\0\0\x01\xBA", b"\0\0\x01\xB3", b"FLV\x01", b".RMF", b"OggS\0"];

/// Brands of pictures in an ISO file.
const STILLS: [&[u8]; 7] = [b"avci", b"avcs", b"mif2", b"miaf", b"jpeg", b"j2ki", b"jp2 "];

/// What the file is that begins with `head` and that has no kind.
#[cold]
pub fn of(head: &[u8], ext: &str) -> Option<Foreign> {
    let at = |from: usize, what: &[u8]| head.get(from..).is_some_and(|rest| rest.starts_with(what));
    let known = DRAWINGS.iter().find(|(magic, _)| at(0, magic));
    // (AutoCAD's has its version in two more digits.)
    let known = known.filter(|(magic, _)| *magic != b"AC10" || head.get(4..6).is_some_and(|v| v.iter().all(u8::is_ascii_digit)));
    if let Some((_, name)) = known {
        return Some(Foreign::Drawing(name));
    }
    let corel = at(0, b"RIFF") && head.get(8..11).is_some_and(|k| k.eq_ignore_ascii_case(b"cdr"));
    Some(match ext {
        _ if at(0, b"\x01\0\0\0") && at(40, b" EMF") => Foreign::Drawing("an EMF"),
        // (From X4 on a CorelDRAW file is a ZIP, as many others are.)
        _ if corel || ext == ".cdr" && at(0, b"PK\x03\x04") => Foreign::Drawing("a CorelDRAW"),
        ".cgm" if head.first() == Some(&0) && head.get(1).is_some_and(|b| b & 0xE0 == 0x20) => Foreign::Drawing("a CGM"),
        _ if at(0, b"AT&TFORM") => Foreign::Packed("a DjVu"),
        _ if at(0, b"msid") => Foreign::Packed("a MrSID"),
        ".ecw" if at(0, b"e") => Foreign::Packed("an ECW"),
        _ if at(344, b"n+1\0") || at(344, b"ni1\0") || at(4, b"n+2\0\r\n\x1A\n") => Foreign::Volume("a NIfTI"),
        _ if at(0, b"NRRD0") => Foreign::Volume("an NRRD"),
        ".mha" | ".mhd" if at(0, b"ObjectType") => Foreign::Volume("a MetaImage"),
        // (`ftyp`: `sniff` has taken those that are pictures. The others stand
        // first in QuickTime's older files.)
        // (A length stands before it, which no text begins with. A still picture that says
        // no more than its codec's brand is only unknown.)
        _ if head.first() == Some(&0) && [&b"ftyp"[..], b"moov", b"mdat", b"wide"].iter().any(|kind| at(4, kind)) => {
            if at(4, b"ftyp") && STILLS.iter().any(|brand| at(8, brand)) {
                return None;
            }
            Foreign::Video
        }
        _ if at(0, b"RIFF") && at(8, b"AVI ") || VIDEOS.iter().any(|magic| at(0, magic)) => Foreign::Video,
        // (A transport stream says no more than this, once in each packet.)
        _ if [0, 188, 376].iter().all(|&i| at(i, b"G")) => Foreign::Video,
        _ => return None,
    })
}

/// The words for a file without a kind.
#[cold]
pub(crate) fn words(path: &Path) -> String {
    let file = crate::paths::long_path(path);
    let head = first_look::open(&file).and_then(|mut fh| read_up_to(&mut fh, HEAD_BYTES, &file));
    head.ok().and_then(|head| of(&head, &extension(&file))).map_or_else(|| messages::NOT_A_PICTURE.to_string(), messages::foreign)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sniff::sniff;

    /// `head` with `what` at `from`.
    fn with(from: usize, what: &[u8]) -> Vec<u8> {
        [&vec![0x11; from], what, &[0x11; 600]].concat()
    }

    #[test]
    fn what_is_no_picture_is_told_by_its_contents() {
        use Foreign::*;
        let emf = [&b"\x01\0\0\0\x6C\0\0\0"[..], &[0; 32], b" EMF", &[0; 600]].concat();
        let ts = [&b"G"[..], &[0; 187], b"G", &[0; 187], b"G", &[0; 187]].concat();
        for (head, ext, want) in [
            (with(0, b"%!PS-Adobe-3.0\n"), ".bin", Drawing("a PostScript")),
            (with(0, b"\xD7\xCD\xC6\x9A"), ".bin", Drawing("a WMF")),
            (with(0, b"\x01\0\x09\0\0\x03"), ".bin", Drawing("a WMF")),
            (emf, ".bin", Drawing("an EMF")),
            (with(0, b"RIFF\x11\x11\x11\x11CDRAvrsn"), ".bin", Drawing("a CorelDRAW")),
            (with(0, b"PK\x03\x04"), ".cdr", Drawing("a CorelDRAW")),
            (with(0, b"AC1032"), ".bin", Drawing("an AutoCAD")),
            (with(0, b"\0\x2A"), ".cgm", Drawing("a CGM")),
            (with(0, b"\0\xFFKA"), ".bin", Drawing("an Affinity")),
            (with(0, b"AT&TFORM"), ".bin", Packed("a DjVu")),
            (with(0, b"msid"), ".bin", Packed("a MrSID")),
            (with(0, b"e\x02"), ".ecw", Packed("an ECW")),
            (with(344, b"n+1\0"), ".nii", Volume("a NIfTI")),
            (with(344, b"ni1\0"), ".hdr", Volume("a NIfTI")),
            (with(0, b"NRRD0004\n"), ".bin", Volume("an NRRD")),
            (with(0, b"\0\0\0\x18ftypisom\0\0\x02\0isomiso2"), ".bin", Video),
            (with(0, b"\0\0\0\x14ftypqt  \0\0\0\0qt  "), ".mov", Video),
            (with(0, b"\0\0\0\x08wide\0\0\x11\x11mdat"), ".mov", Video),
            (with(0, b"RIFF\x11\x11\x11\x11AVI LIST"), ".bin", Video),
            (with(0, b"\x1A\x45\xDF\xA3"), ".bin", Video),
            (ts, ".mts", Video),
        ] {
            assert_eq!(sniff(&head, ext), None, "{want:?}: no kind of picture is it");
            assert_eq!(of(&head, ext), Some(want));
        }
        for (head, ext) in [(with(0, b"PK\x03\x04"), ".docx"), (with(0, b"e"), ".txt"), (with(0, b"\0\x2A"), ".bin"), (Vec::new(), ".cgm"), (vec![b'G'; 100], ".txt"),
            (with(0, b"The moov atom"), ".txt"), (with(0, b"AC10 is a room"), ".txt"), (with(0, b"OggS is a name"), ".txt"), (with(0, b"\0\0\0\x18ftypavci\0\0\0\0"), ".heic")] {
            assert_eq!(of(&head, ext), None, "{ext}");
        }
    }
}
