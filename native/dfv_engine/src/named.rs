//! Files that come without their name: the body of a request to the server, bytes that a
//! program gives the library. A camera RAW is a TIFF underneath, and its name's ending is what
//! the engine goes by. Here it is told by its contents ([`by_content`]), and the file goes by
//! the ending found for as long as its [`Named`] is there: `sniff::extension` looks here first.
//!
//! Only for who knows that the name says nothing. The command line and the viewer never ask.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{PoisonError, RwLock};

use crate::first_look::HEAD_BYTES;
use crate::mapped::Mapped;
use crate::paths::long_path;
use crate::sniff::{is_tiff_magic, sniff, Kind};
use crate::tiff::ifd::{first_ifd, layout, Ifd, Layout, Numbers, Source, Value};

/// By the names that the engine opens.
static ALL: RwLock<Vec<(PathBuf, &'static str)>> = RwLock::new(Vec::new());
/// How many there are: nearly always none, and then nobody waits for the lock.
static THERE: AtomicUsize = AtomicUsize::new(0);

/// A file goes by another ending for as long as this is there.
pub struct Named(PathBuf, &'static str);

/// `file`, to be taken for one whose name ends in `ext` (".cr3").
pub fn name(file: &Path, ext: &'static str) -> Named {
    let file = long_path(file);
    ALL.write().unwrap_or_else(PoisonError::into_inner).push((file.clone(), ext));
    THERE.fetch_add(1, Ordering::Release);
    Named(file, ext)
}

impl Drop for Named {
    fn drop(&mut self) {
        let mut all = ALL.write().unwrap_or_else(PoisonError::into_inner);
        // (Of several for the same file only its own.)
        if let Some(at) = all.iter().position(|(file, ext)| *file == self.0 && *ext == self.1) {
            all.swap_remove(at);
            THERE.fetch_sub(1, Ordering::Release);
        }
    }
}

/// What `file` is to be taken for.
pub(crate) fn of(file: &Path) -> Option<&'static str> {
    if THERE.load(Ordering::Acquire) == 0 {
        return None;
    }
    let all = ALL.read().unwrap_or_else(PoisonError::into_inner);
    let found = |file: &Path| all.iter().find(|(named, _)| named == file).map(|(_, ext)| *ext);
    found(file).or_else(|| found(&long_path(file)))
}

/// The ending that the contents of `file` ask for; None: it isn't a camera RAW, or can't be
/// told from another TIFF, or can't be read (which the one who opens it says).
/// Its first bytes are looked at, and of a TIFF its first directories.
pub fn by_content(file: &Path) -> Option<&'static str> {
    let data = Mapped::open_view(file)?;
    if is_tiff_magic(&data) { of_tiff(&data) } else { of_mark(&data) }
}

/// The same for a file whose name says that it is something else: only of those RAWs that
/// nothing else begins like.
pub fn by_mark(file: &Path) -> Option<&'static str> {
    of_mark(&Mapped::open_view(file)?)
}

fn of_mark(data: &[u8]) -> Option<&'static str> {
    if sniff(&data[..data.len().min(HEAD_BYTES)], "") != Some(Kind::Raw) {
        return None;
    }
    Some(match data.get(..4)? {
        b"FUJI" => ".raf",
        b"FOVb" => ".x3f",
        b"\0MRM" => ".mrw",
        b"IIRO" | b"IIRS" | b"MMOR" => ".orf",
        b"IIU\0" => ".rw2",
        _ if data.get(4..8) == Some(b"ftyp") => ".cr3",
        // Canon's before CR2.
        _ => ".crw",
    })
}

/// How many directories are looked at: those in the first (DNGs have the sensor data as far as in
/// the fifth), and the next ones after it.
const BESIDE: usize = 16;
const IN_LINE: usize = 4;

/// A TIFF is a camera's RAW file if it says so of itself: by its maker's mark, or by samples
/// that are still those of a sensor (a colour filter's, or a DNG's linear ones). No other TIFF
/// has these, whatever its tags say of the camera: what a camera's program saved as a TIFF
/// stays one.
fn of_tiff(data: &[u8]) -> Option<&'static str> {
    // (Canon's directory comes right behind the mark. Without that it might be two pixels.)
    if data.get(4..12) == Some(b"\x10\0\0\0CR\x02\0") {
        return Some(".cr2");
    }
    if data.get(8..16).is_some_and(|m| (&m[..4] == b"IIII" && &m[5..] == b"waR") || (&m[..4] == b"MMMM" && &m[4..7] == b"Raw")) {
        return Some(".iiq");
    }
    let src: &dyn Source = &data;
    let lay = layout(src).ok()?;
    let first = first_ifd(src, lay).ok()?;
    let at = |offset: u64| if offset < 8 { None } else { first_ifd(src, Layout { first: offset, ..lay }).ok() };
    // (Of a tag that says it has millions of values none is read.)
    let numbers = |ifd: &Ifd, tag| match ifd.entry(tag).filter(|e| e.count <= 1024).map(|_| ifd.numbers(src, tag)) {
        Some(Ok(Numbers::Whole(v))) => v,
        _ => Vec::new(),
    };
    let sensor = |ifd: &Ifd| matches!(numbers(ifd, 262)[..], [32803 | 34892]);
    let mut found = sensor(&first) || numbers(&first, 330).into_iter().take(BESIDE).filter_map(at).any(|sub| sensor(&sub));
    let mut next = first.next;
    for _ in 0..IN_LINE {
        let Some(ifd) = next.filter(|_| !found).and_then(at) else { break };
        (found, next) = (sensor(&ifd), ifd.next);
    }
    found.then(|| maker(src, &first))
}

/// The usual ending of such a file of the camera's maker. (It is for the system's own codec, and
/// any RAW's ending is as good there and here.)
fn maker(src: &dyn Source, first: &Ifd) -> &'static str {
    const MAKERS: [(&[u8], &str); 10] = [
        (b"NIKON", ".nef"),
        (b"SONY", ".arw"),
        (b"PENTAX", ".pef"),
        (b"RICOH", ".pef"),
        (b"SAMSUNG", ".srw"),
        (b"SEIKO EPSON", ".erf"),
        (b"KODAK", ".dcr"),
        (b"EASTMAN KODAK", ".dcr"),
        (b"HASSELBLAD", ".3fr"),
        (b"MAMIYA", ".mef"),
    ];
    if first.has(50706) {
        return ".dng";
    }
    let make = match first.entry(271).filter(|e| e.count <= 1024).map(|_| first.value(src, 271)) {
        Some(Ok(Value::Bytes(make))) => make.to_ascii_uppercase(),
        _ => Vec::new(),
    };
    MAKERS.iter().find(|(name, _)| make.starts_with(name)).map_or(".dng", |(_, ext)| ext)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sniff::{extension, identify};

    /// A TIFF of these directories, one after the other: (tag, type, values), those of tag 330
    /// numbers of the directories in `subs`, which hang on no other.
    fn tiff(line: &[&[(u16, u16, &[u32])]], subs: &[&[(u16, u16, &[u32])]], mark: &[u8]) -> Vec<u8> {
        let all: Vec<_> = line.iter().chain(subs).collect();
        let size = |ifd: &[(u16, u16, &[u32])]| 6 + ifd.iter().map(|e| 12 + if e.2.len() > 1 { 4 * e.2.len() } else { 0 }).sum::<usize>();
        let first = 8 + mark.len();
        let at: Vec<u32> = all.iter().scan(first, |at, ifd| Some(std::mem::replace(at, *at + size(ifd)) as u32)).collect();
        let mut out = [&b"II*\0"[..], &(first as u32).to_le_bytes(), mark].concat();
        for (i, ifd) in all.iter().enumerate() {
            let mut behind = Vec::new();
            out.extend((ifd.len() as u16).to_le_bytes());
            for &(tag, typ, values) in ifd.iter() {
                let values: Vec<u32> = values.iter().map(|&v| if tag == 330 { at.get(line.len() + v as usize).copied().unwrap_or(v) } else { v }).collect();
                out.extend([&tag.to_le_bytes()[..], &typ.to_le_bytes(), &(values.len() as u32).to_le_bytes()].concat());
                if values.len() > 1 {
                    out.extend((at[i] + 6 + 12 * ifd.len() as u32 + behind.len() as u32).to_le_bytes());
                    values.iter().for_each(|v| behind.extend(v.to_le_bytes()));
                } else {
                    out.extend(values[0].to_le_bytes());
                }
            }
            let next = if i + 1 < line.len() { at[i + 1] } else { 0 };
            out.extend(next.to_le_bytes());
            out.extend(behind);
        }
        out
    }

    /// (A maker of four letters stands in the directory itself.)
    fn make(name: &[u8; 4]) -> [u32; 1] {
        [u32::from_le_bytes(*name)]
    }

    fn told(data: &[u8]) -> Option<&'static str> {
        if is_tiff_magic(data) { of_tiff(data) } else { of_mark(data) }
    }

    #[test]
    fn raws_are_told_by_their_samples_or_their_mark() {
        const RGB: (u16, u16, &[u32]) = (262, 3, &[2]);
        const CFA: (u16, u16, &[u32]) = (262, 3, &[32803]);
        const LINEAR: (u16, u16, &[u32]) = (262, 3, &[34892]);
        let sony = make(b"SONY");
        for (what, file, ext) in [
            ("a sensor's samples", tiff(&[&[CFA]], &[], b""), Some(".dng")),
            ("in the second of two within, by Sony", tiff(&[&[RGB, (271, 7, &sony), (330, 4, &[0, 1])]], &[&[RGB], &[CFA]], b""), Some(".dng")),
            ("in the one within", tiff(&[&[RGB, (330, 4, &[0])]], &[&[LINEAR]], b""), Some(".dng")),
            ("in the fourth of four within", tiff(&[&[RGB, (330, 4, &[0, 1, 2, 3])]], &[&[RGB], &[RGB], &[RGB], &[CFA]], b""), Some(".dng")),
            ("in the one behind", tiff(&[&[RGB], &[CFA]], &[], b""), Some(".dng")),
            ("in the fifth", tiff(&[&[RGB], &[RGB], &[RGB], &[RGB], &[CFA]], &[], b""), Some(".dng")),
            ("in the sixth, which isn't looked at", tiff(&[&[RGB], &[RGB], &[RGB], &[RGB], &[RGB], &[CFA]], &[], b""), None),
            ("Canon's", tiff(&[&[RGB]], &[], b"CR\x02\0\0\0\0\0"), Some(".cr2")),
            ("Phase One's", tiff(&[&[RGB]], &[], b"IIIITwaR"), Some(".iiq")),
            ("a TIFF", tiff(&[&[RGB, (271, 2, &sony)]], &[], b""), None),
            ("pages", tiff(&[&[RGB], &[RGB], &[RGB]], &[], b""), None),
            ("a TIFF with its smaller ones within", tiff(&[&[RGB, (330, 4, &[0, 1])], &[RGB]], &[&[RGB], &[RGB]], b""), None),
            ("a TIFF with 'CR' among its first pixels", tiff(&[&[RGB]], &[], b"CRCRCRCR"), None),
            ("no directory", b"II*\0\x08\0\0\0".to_vec(), None),
            ("a directory in itself", tiff(&[&[RGB, (330, 4, &[8, 8, 8])]], &[], b""), None),
        ] {
            assert_eq!(told(&file), ext, "{what}");
            // Cut anywhere it is the same or nothing, and never anything else.
            for n in 0..file.len() {
                assert!(told(&file[..n]).is_none_or(|e| Some(e) == ext), "{what} cut at {n}");
            }
        }
        for (file, ext) in [
            (&b"FUJIFILMCCD-RAW 0201"[..], ".raf"),
            (b"FOVb\0\0\x02\0", ".x3f"),
            (b"\0MRM\0\0\0\0", ".mrw"),
            (b"IIRO\x08\0\0\0", ".orf"),
            (b"IIRS\x08\0\0\0", ".orf"),
            (b"MMOR\0\0\0\x08", ".orf"),
            (b"IIU\0\x18\0\0\0", ".rw2"),
            (b"\0\0\0\x18ftypcrx \0\0\0\x01crx isom", ".cr3"),
            (b"II\x1a\0\0\0HEAPCCDR\x02\0", ".crw"),
        ] {
            assert_eq!(told(file), Some(ext));
        }
        for file in [&b""[..], b"I", b"II*\0", b"\0\0\0\x18ftypheic\0\0\0\0heic", b"\xFF\xD8\xFF\xE0", b"IIRO", b"a few words, and no picture"] {
            assert!(told(file).is_none_or(|ext| file == b"IIRO" && ext == ".orf"), "{file:?}");
        }
    }

    #[test]
    fn the_maker_gives_the_ending() {
        // (Longer than what stands in the directory itself.)
        let long = |name: &[u8]| -> Vec<u32> { name.chunks(4).map(|c| u32::from_le_bytes([c[0], *c.get(1).unwrap_or(&0), *c.get(2).unwrap_or(&0), *c.get(3).unwrap_or(&0)])).collect() };
        for (name, ext) in [(&b"NIKON CORPORATION"[..], ".nef"), (b"SONY", ".arw"), (b"RICOH IMAGING COMPANY, LTD.", ".pef"), (b"samsung", ".srw"), (b"Hasselblad", ".3fr"), (b"Leica Camera AG", ".dng")] {
            let values = long(name);
            // (Type 4, as the test's numbers are: only its bytes count.)
            assert_eq!(told(&tiff(&[&[(262, 3, &[32803]), (271, 4, &values)]], &[], b"")), Some(ext), "{name:?}");
            assert_eq!(told(&tiff(&[&[(262, 3, &[32803]), (271, 4, &values), (50706, 4, &[1])]], &[], b"")), Some(".dng"), "a DNG of {name:?}");
        }
    }

    /// A file made to take long: each of its directories has thousands of tags, and names more.
    #[test]
    fn a_hostile_one_takes_no_time() {
        let many: Vec<(u16, u16, &[u32])> = (1000..5000u16).map(|tag| (tag, 4, &[7u32][..])).collect();
        let within: Vec<u32> = vec![0; 1000];
        let mut first = many.clone();
        first.push((330, 4, &within));
        let file = tiff(&[&first, &first, &first, &first, &first, &first], &[&many], b"");
        let started = std::time::Instant::now();
        assert_eq!(told(&file), None);
        // (Without an end to it these are 6,000 directories of 4,000 tags.)
        assert!(started.elapsed().as_secs_f64() < 2.0, "{:?}", started.elapsed());
    }

    #[test]
    fn a_file_goes_by_it_while_that_is_there() {
        let file = std::env::temp_dir().join(format!("dfv-named-{}", std::process::id()));
        std::fs::write(&file, tiff(&[&[(262, 3, &[32803])]], &[], b"")).unwrap();
        assert_eq!((extension(&file).as_str(), identify(&file).unwrap()), ("", Some(Kind::Tiff)));
        let ext = by_content(&file).unwrap();
        {
            let _one = name(&file, ext);
            let two = name(&file, ".nef");
            assert!(matches!(identify(&file).unwrap(), Some(Kind::Raw | Kind::RawMaybe)));
            drop(two);
            assert_eq!(extension(&file), ".dng", "the other's is still there");
            assert_eq!(extension(&file.with_extension("tif")), ".tif");
        }
        assert_eq!((extension(&file).as_str(), identify(&file).unwrap()), ("", Some(Kind::Tiff)));
        std::fs::remove_file(&file).unwrap();
    }
}
