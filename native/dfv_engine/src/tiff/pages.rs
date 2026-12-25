//! The pages of a TIFF or BigTIFF (P6-F6): how many there are, and where the
//! directory of each lies.
//!
//! A file is a chain of directories, each naming the next. A page is one that
//! holds a picture of its own. Not a page:
//! - one that says it is a smaller copy (NewSubfileType's bit 0, or the old
//!   SubfileType 2: a pyramid, a GeoTIFF's overviews, a thumbnail) or a mask
//!   (its bit 2). Where all of them say so the first is the file's one page;
//! - the second of two when it says neither that nor that it is a page, but is the first one's shape at
//!   a quarter of its size or less, and no more than 256 pixels (`thumbnail`);
//! - one without a width or a height. (SubIFDs aren't in the chain at all.)
//!
//! The chain ends where it says so, at a directory that can't be one (as in
//! `ifd.rs`: tifffile's rules), past the end of the file, and where it comes
//! back to a directory it had already. But for the first of these the file is
//! damaged (`Chain::broken`): there may be pages behind that nobody finds.
//!
//! Of a directory its count, five tags and the next one's place are read, and
//! nothing else: some microseconds, but a tenth of a millisecond when that part
//! of the file is not in the PC's memory yet, and there can be 100,000 of them.
//! So a page is opened once it is found; the count goes on for a moment more
//! (`COUNT`) and is finished later by who tells it (`Store::count_pages`).

use std::cell::Cell;
use std::collections::HashSet;
use std::io;
use std::path::Path;
use std::sync::atomic::AtomicI32;
use std::time::{Duration, Instant};

use super::ifd::{self, FileSource, Layout, Source};
use crate::how::{self, Count};
use crate::work;

/// The directories that are followed; no program writes so many.
const MOST: usize = 1 << 20;
/// Bytes read for a directory, and where the next one lies as near as that,
/// for several.
const ONE: usize = 4 << 10;
const NEAR: u64 = 16 << 10;
const SEVERAL: usize = 64 << 10;
/// How long the count may keep an opening waiting once the page is found: the
/// pages of a usual scan or stack, when the file has been read lately.
pub(super) const COUNT: Duration = Duration::from_millis(1);
/// How long a page is looked for among directories of which none is one, and
/// how long a save over the file may take to see what would be lost.
const LOOK: Duration = Duration::from_secs(1);

/// A directory, as far as pages go.
#[derive(Clone, Copy, Debug)]
struct Directory {
    at: u64,
    /// As stored.
    width: u64,
    height: u64,
    /// Orientation 5 to 8: shown lying on its side.
    sideways: bool,
    page: bool,
    /// Says that it is a smaller copy of another.
    copy: bool,
    /// Says that it is one page of several.
    one_of: bool,
}

/// The chain, a directory after the other.
struct Chain<'a> {
    src: &'a dyn Source,
    lay: Layout,
    /// Where the next directory lies, and where the last one did.
    next: u64,
    last: u64,
    seen: HashSet<u64>,
    /// What was read of the file last, and from where.
    held: Vec<u8>,
    from: u64,
    /// It ended where it names another directory, which can't be read.
    broken: bool,
}

impl<'a> Chain<'a> {
    fn new(src: &'a dyn Source, lay: Layout) -> Chain<'a> {
        Chain { src, lay, next: lay.first, last: 0, seen: HashSet::new(), held: Vec::new(), from: 0, broken: false }
    }

    /// `n` bytes of the file from `at` on; None when it ends before that.
    fn bytes(&mut self, at: u64, n: usize) -> io::Result<Option<&[u8]>> {
        if at.checked_add(n as u64).is_none_or(|end| end > self.src.size()) {
            return Ok(None);
        }
        let within = |from: u64, len: usize| at >= from && at + n as u64 <= from + len as u64;
        if !within(self.from, self.held.len()) {
            let near = self.last != 0 && at.abs_diff(self.last) <= NEAR;
            let want = if near { SEVERAL } else { ONE }.max(n);
            self.held.clear();
            self.held.try_reserve_exact(want)?;
            self.held.resize(want, 0);
            let got = self.src.read_at(at, &mut self.held)?;
            self.held.truncate(got);
            self.from = at;
        }
        Ok(within(self.from, self.held.len()).then(|| &self.held[(at - self.from) as usize..][..n]))
    }

    fn step(&mut self) -> io::Result<Option<Directory>> {
        if self.next == 0 {
            return Ok(None);
        }
        let directory = self.directory()?;
        self.broken = directory.is_none();
        Ok(directory)
    }

    /// The next directory; None: it can't be one.
    fn directory(&mut self) -> io::Result<Option<Directory>> {
        let (at, lay) = (self.next, self.lay);
        if self.seen.len() >= MOST {
            return Ok(None);
        }
        if work::stopped() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        self.seen.try_reserve(1).map_err(|_| io::ErrorKind::OutOfMemory)?;
        if !self.seen.insert(at) {
            return Ok(None);
        }
        let (head, each, last) = (lay.tagno_size(), lay.tag_size(), lay.offset_size());
        let Some(count) = self.bytes(at, head)? else { return Ok(None) };
        let count = if lay.big { lay.u64(count) } else { lay.u16(count) as u64 };
        if count > 4096 {
            return Ok(None);
        }
        let (entries_at, len) = (at + head as u64, count as usize * each);
        // (The last one's next pointer may be cut off: it is a page all the same.)
        self.next = match self.bytes(entries_at + len as u64, last)? {
            Some(next) => lay.offset(next),
            None => 0,
        };
        self.last = at;
        let Some(entries) = self.bytes(entries_at, len)? else { return Ok(None) };
        let mut tags = [None; 5];
        for entry in entries.chunks_exact(each) {
            let tag = match lay.u16(entry) {
                254 => 0,
                255 => 1,
                256 => 2,
                257 => 3,
                274 => 4,
                _ => continue,
            };
            // (Listed twice, the first one counts.)
            if tags[tag].is_none() {
                tags[tag] = one(lay, entry);
            }
        }
        let [new, old, width, height, turn] = tags.map(|tag| tag.unwrap_or(0));
        let copy = if new != 0 { new & 1 != 0 } else { old == 2 };
        let page = !copy && new & 0b100 == 0 && width > 0 && height > 0;
        Ok(Some(Directory { at, width, height, sideways: (5..=8).contains(&turn), page, copy, one_of: new & 0b10 != 0 }))
    }
}

/// An entry's value, when it is one whole number.
fn one(lay: Layout, entry: &[u8]) -> Option<u64> {
    let (count, field) = if lay.big { (lay.u64(&entry[4..]), &entry[12..]) } else { (lay.u32(&entry[4..]) as u64, &entry[8..]) };
    match lay.u16(&entry[2..]) {
        _ if count != 1 => None,
        1 => Some(field[0] as u64),
        3 => Some(lay.u16(field) as u64),
        4 | 13 => Some(lay.u32(field) as u64),
        16 | 18 if lay.big => Some(lay.u64(field)),
        _ => None,
    }
}

/// Whether `small`, the second of two directories, is `large` once more, for a
/// list of files. (Digital cameras' TIFFs; the tag that says so came later.)
fn thumbnail(large: &Directory, small: &Directory) -> bool {
    let (w, h) = (small.width as u128, small.height as u128);
    let most = large.width.max(large.height) as u128;
    !small.one_of && w.max(h) <= 256 && w * 4 <= large.width as u128 && h * 4 <= large.height as u128 && (large.width as u128 * h).abs_diff(large.height as u128 * w) <= most
}

/// The file's pages in turn, `page` with its place among them: how many.
/// Before a directory is read `on` is asked whether to go on; if not, there
/// may be more pages. And whether the chain is broken behind them.
fn each(src: &dyn Source, lay: Layout, mut on: impl FnMut() -> bool, mut page: impl FnMut(u32, &Directory) -> io::Result<()>) -> io::Result<(Count, bool)> {
    let (mut pages, mut length, mut first, mut more) = (0, 0, None, false);
    // (The second is a page or not by whether there is a third.)
    let mut second: Option<Directory> = None;
    let mut chain = Chain::new(src, lay);
    loop {
        if length > 0 && chain.next != 0 && !on() {
            more = true;
            break;
        }
        let Some(directory) = chain.step()? else { break };
        length += 1;
        if let Some(second) = second.take() {
            page(pages, &second)?;
            pages += 1;
        }
        if length == 2 && first.as_ref().is_some_and(|first: &Directory| first.page && thumbnail(first, &directory)) {
            second = Some(directory).filter(|d| d.page);
            continue;
        }
        if directory.page {
            page(pages, &directory)?;
            pages += 1;
        }
        first.get_or_insert(directory);
    }
    if let (0, Some(first)) = (pages, first) {
        // None of them is a picture of its own: the first is what there is.
        page(0, &first)?;
    }
    Ok((Count { pages: pages.max(1), more }, chain.broken))
}

/// Where the directory of page `page` (from 0) lies, None when there is no
/// such page, and how many there are, counted for `within` once it is found.
/// The file's first, whatever it is, when it has no page at all: its reader
/// says what is wrong with it.
pub(super) fn find(src: &dyn Source, lay: Layout, page: u32, within: Duration) -> io::Result<(Option<u64>, Count)> {
    let asked = how::asked();
    if asked.at != 0 && asked.page == page {
        return Ok((Some(asked.at), Count { pages: page + 1, more: true }));
    }
    let (began, found) = (Instant::now(), Cell::new(None));
    let on = || match found.get() {
        Some((_, at)) => Instant::elapsed(&at) < within,
        // (Who asks for a page far down waits for it, and may stop it.)
        None => page > 0 || began.elapsed() < LOOK,
    };
    let (count, _) = each(src, lay, on, |n, directory| {
        if n == page {
            found.set(Some((directory.at, Instant::now())));
        }
        Ok(())
    })?;
    Ok((found.get().map(|(at, _)| at).or((page == 0).then_some(lay.first)), count))
}

/// Where the directory of page `page` (from 0) lies in the file `src`, for who
/// has opened it before; None when it isn't found.
pub(crate) fn place(src: &dyn Source, page: u32) -> Option<u64> {
    find(src, ifd::layout(src).ok()?, page, Duration::ZERO).ok()?.0
}

/// How many pages the file has, counted for `within` at most, or until `stop`.
pub(crate) fn count(file: &Path, within: Duration, stop: &AtomicI32) -> io::Result<Count> {
    let ((src, lay), began) = (open(file)?, Instant::now());
    work::stopping(stop, || each(&src, lay, || began.elapsed() < within, |_, _| Ok(()))).map(|(count, _)| count)
}

/// Where each of the file's pages lies, and whether it is damaged behind them.
pub(crate) fn places(file: &Path) -> io::Result<(Vec<u64>, bool)> {
    let (src, lay) = open(file)?;
    let mut places = Vec::new();
    let (_, broken) = each(&src, lay, || true, |_, directory| {
        places.push(directory.at);
        Ok(())
    })?;
    Ok((places, broken))
}

/// Whether the file holds more than page `page` and smaller copies: another
/// page, but also a mask, or a second picture that is no page for its size
/// (`thumbnail`), or what lies behind a damaged directory. A save over the file would
/// throw them away. True as well when that can't be told soon.
pub(crate) fn others(file: &Path, page: u32) -> bool {
    let look = || -> io::Result<bool> {
        let (src, lay) = open(file)?;
        let (shown, _) = find(&src, lay, page, Duration::ZERO)?;
        let (mut chain, began) = (Chain::new(&src, lay), Instant::now());
        while let Some(directory) = chain.step()? {
            if !directory.copy && Some(directory.at) != shown || began.elapsed() > LOOK {
                return Ok(true);
            }
        }
        Ok(chain.broken)
    };
    look().unwrap_or(true)
}

/// Whether the file holds more than its pages and smaller copies: what a save of all
/// its pages over it would throw away, pages behind a damaged directory among that.
/// True as well when that can't be told soon.
pub(crate) fn no_pages(file: &Path) -> bool {
    let look = || -> io::Result<bool> {
        let (src, lay) = open(file)?;
        let began = Instant::now();
        let on = || began.elapsed() < LOOK;
        let (pages, broken) = each(&src, lay, on, |_, _| Ok(()))?;
        let (mut chain, mut all) = (Chain::new(&src, lay), 0);
        while let Some(directory) = chain.step()? {
            all += !directory.copy as u32;
        }
        Ok(pages.more || broken || all > pages.pages)
    };
    look().unwrap_or(true)
}

/// Pages that follow one another and are of one size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Alike {
    pub pages: u32,
    /// As they are shown.
    pub width: u64,
    pub height: u64,
}

/// The sizes of a TIFF's pages, from the first on, and how many there are:
/// those that are found `within` that time.
pub fn sizes(file: &Path, within: Duration) -> io::Result<(Vec<Alike>, Count)> {
    let ((src, lay), began) = (open(file)?, Instant::now());
    let mut sizes: Vec<Alike> = Vec::new();
    let (count, _) = each(&src, lay, || began.elapsed() < within, |_, d| {
        let (width, height) = if d.sideways { (d.height, d.width) } else { (d.width, d.height) };
        match sizes.last_mut() {
            Some(last) if (last.width, last.height) == (width, height) => last.pages += 1,
            _ => {
                sizes.try_reserve(1)?;
                sizes.push(Alike { pages: 1, width, height });
            }
        }
        Ok(())
    })?;
    Ok((sizes, count))
}

fn open(file: &Path) -> io::Result<(FileSource, Layout)> {
    let fh = std::fs::File::open(file)?;
    let src = FileSource { size: fh.metadata()?.len(), file: fh };
    match ifd::layout(&src) {
        Ok(lay) => Ok((src, lay)),
        Err(ifd::IfdError::Io(e)) => Err(e),
        Err(ifd::IfdError::Structure(why) | ifd::IfdError::Variety(why)) => Err(io::Error::other(why)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A TIFF of nothing but directories: of each its tags, and which one is next.
    fn chain(little: bool, big: bool, pages: &[(&[(u16, u32)], usize)]) -> Vec<u8> {
        let put = |v: u64, n: usize| -> Vec<u8> {
            let b = v.to_le_bytes()[..n].to_vec();
            if little { b } else { b.into_iter().rev().collect() }
        };
        let (word, head, each) = if big { (8, 8, 20) } else { (4, 2, 12) };
        let mut at = vec![if big { 16 } else { 8 }];
        pages.iter().for_each(|(tags, _)| at.push(at.last().unwrap() + head + tags.len() * each + word));
        let mut out = if little { b"II".to_vec() } else { b"MM".to_vec() };
        out.extend(put(if big { 43 } else { 42 }, 2));
        if big {
            out.extend([put(8, 2), put(0, 2)].concat());
        }
        out.extend(put(at[0] as u64, word));
        for (tags, next) in pages {
            out.extend(put(tags.len() as u64, head));
            for &(tag, v) in *tags {
                out.extend([put(tag as u64, 2), put(4, 2), put(1, word), put(v as u64, 4), vec![0; word - 4]].concat());
            }
            out.extend(put(at.get(*next).map_or(*next, |&at| at) as u64, word));
        }
        out
    }

    fn found(file: &[u8], page: u32) -> (Option<usize>, u32) {
        let src: &dyn Source = &file;
        let lay = ifd::layout(src).ok().unwrap();
        let (at, count) = find(src, lay, page, LONG).unwrap();
        assert!(!count.more);
        // Found as soon as it is there, whatever comes behind it.
        let (soon, some) = find(src, lay, page, Duration::ZERO).unwrap();
        assert!(soon == at && some.pages <= count.pages && (some.more || some == count));
        // Which directory of those `chain` wrote, all of them of one length.
        (at.map(|at| at as usize), count.pages)
    }

    const LONG: Duration = Duration::from_secs(60);

    const PAGE: &[(u16, u32)] = &[(254, 0), (256, 1000), (257, 800)];
    const LESS: &[(u16, u32)] = &[(254, 1), (256, 500), (257, 400)];
    const MASK: &[(u16, u32)] = &[(254, 4), (256, 1000), (257, 800)];

    #[test]
    fn copies_and_masks_are_no_pages() {
        for (little, big) in [(true, false), (false, false), (true, true), (false, true)] {
            let (first, each) = if big { (16, 8 + 60 + 8) } else { (8, 2 + 36 + 4) };
            let file = chain(little, big, &[(LESS, 1), (PAGE, 2), (MASK, 3), (PAGE, 4), (LESS, 5), (PAGE, 0)]);
            // (The last one points at the first again: that is the end.)
            assert_eq!(found(&file, 0), (Some(first + each), 3), "{little} {big}");
            assert_eq!(found(&file, 1).0, Some(first + 3 * each));
            assert_eq!(found(&file, 2).0, Some(first + 5 * each));
            assert_eq!(found(&file, 3), (None, 3));
            // Nothing but copies: the first is the one page.
            let file = chain(little, big, &[(LESS, 1), (LESS, 0)]);
            assert_eq!((found(&file, 0), found(&file, 1)), ((Some(first), 1), (None, 1)));
        }
    }

    #[test]
    fn a_chain_that_breaks_isnt_one_that_ends() {
        for (little, big) in [(true, false), (false, true)] {
            let sound = chain(little, big, &[(PAGE, 1), (PAGE, 2), (PAGE, 0)]);
            let looped = sound.clone();
            let ends = |file: &[u8]| {
                let src: &dyn Source = &file;
                let (count, broken) = each(src, ifd::layout(src).unwrap(), || true, |_, _| Ok(())).unwrap();
                (count.pages, broken)
            };
            // (Which goes back to the first: 0 is the first directory here.)
            assert_eq!(ends(&looped), (3, true));
            let (head, each_tag, word) = if big { (8, 20, 8) } else { (2, 12, 4) };
            let directory = head + 3 * each_tag + word;
            let first = if big { 16 } else { 8 };
            let next = |n: usize| first + n * directory + head + 3 * each_tag;
            let with = |at: usize, bytes: &[u8]| {
                let mut file = sound.clone();
                file[at..][..bytes.len()].copy_from_slice(bytes);
                file
            };
            assert_eq!(ends(&with(next(2), &vec![0; word])), (3, false));
            // Past the end, and a directory of too many entries.
            assert_eq!(ends(&with(next(1), &vec![0x7F; word])), (2, true));
            assert_eq!(ends(&with(first + directory, &vec![0xFF; head])), (1, true));
            // Cut off among the last one's entries; behind them nothing is lacking.
            assert_eq!(ends(&sound[..next(2) - 5]), (2, true));
            assert_eq!(ends(&sound[..next(2) + 1]), (3, false));
        }
    }

    #[test]
    fn a_small_second_picture_of_the_first() {
        let of = |w, h| [(254u16, 0u32), (256, w), (257, h)];
        let pages = |second: [(u16, u32); 3], third: bool| {
            let (a, b) = (of(6000, 4000), second);
            let list: Vec<(&[(u16, u32)], usize)> = if third { vec![(&a, 1), (&b, 2), (&a, 0)] } else { vec![(&a, 1), (&b, 0)] };
            found(&chain(true, false, &list), 0).1
        };
        assert_eq!(pages(of(160, 107), false), 1);
        assert_eq!(pages(of(160, 107), true), 3, "one of three is a page");
        assert_eq!(pages(of(160, 120), false), 2, "another shape");
        assert_eq!(pages(of(600, 400), false), 2, "not for a list of files");
    }

    #[test]
    fn chains_that_end_badly() {
        let mut file = chain(true, false, &[(PAGE, 1), (PAGE, 1)]);
        assert_eq!(found(&file, 0).1, 2, "the second is its own next");
        file.truncate(file.len() - 2);
        assert_eq!(found(&file, 0).1, 2, "its next one is cut off");
        file.truncate(file.len() - 10);
        assert_eq!(found(&file, 0).1, 1, "its tags are cut off");
        let far = chain(true, false, &[(PAGE, 0xFFFF_FFF0)]);
        assert_eq!(found(&far, 0).1, 1);
        let far = chain(true, true, &[(PAGE, usize::MAX - 3)]);
        assert_eq!((found(&far, 0).1, found(&far, 1)), (1, (None, 1)));
        // 5,000 tags.
        let mut bad = chain(true, false, &[(PAGE, 1), (PAGE, 0)]);
        bad[8 + 42..8 + 44].copy_from_slice(&5000u16.to_le_bytes());
        assert_eq!(found(&bad, 0).1, 1);
        // Neither has a width.
        let none = chain(true, false, &[(&[(254, 0)], 1), (&[(254, 0)], 0)]);
        assert_eq!(found(&none, 0), (Some(8), 1));
    }
}
