//! The next picture in the folder (PHASE3_DESIGN §6.3), and which files
//! count: those of a kind that can be opened (`READ_EXTS`).
//!
//! **The order** is Explorer's on every system (`order.rs`): numbers by their
//! value, so `IMG_9` comes before `IMG_10`. On Windows since P6-F22; until then it
//! was 1.1.0's there, by `str.lower`, `IMG_10` first.
//!
//! **Windows**: the rest is a port of `neighbour()`
//! (deep_field_viewer.py:169-196). Python works on `str` paths with `ntpath.split` /
//! `ntpath.join` and steps round at the ends; a path in other capitals than the
//! folder's is found by `str.lower`, of which Rust's `str::to_lowercase` is the same
//! Unicode default case mapping (both with the final-sigma rule). A name that is not
//! valid UTF-16 (a lone surrogate) is taken with U+FFFD in its place, where
//! Python would keep the surrogate: such names are not made by Windows' own tools.
//!
//! **Linux and macOS** (P6-L5) have names as the bytes they are, and leave out
//! what is hidden and what is no file. `A.jpg` and `a.jpg` are two files where the
//! disk says so.
//!
//! There the window doesn't wait for a folder, either: one on a network drive
//! that is slow, or gone, is read by a thread of its own, and the window
//! goes on without it after `PATIENCE` (`Looking`).

use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use dfv_engine::kinds::KINDS;

use super::opener::Trigger;

pub mod order;

/// The extensions of every kind that can be opened here, as the kinds' table has
/// them: those that are paged onto and that the open dialog offers.
pub static READ_EXTS: LazyLock<Vec<&str>> = LazyLock::new(|| KINDS.iter().filter(|k| k.ready()).flat_map(|k| k.exts).copied().collect());

/// The pictures of a folder, in the order they are paged through.
pub struct Listing(Vec<sys::Picture>);

impl Listing {
    /// Those beside `path`; None when the folder can't be read.
    pub fn beside(path: &Path) -> Option<Listing> {
        #[cfg(test)]
        slow::wait(path);
        sys::list(path).map(Listing)
    }

    /// The picture `step` places from `path`, going round at the ends; None
    /// when there is no other. From a file that isn't there, or is no picture,
    /// it steps from where it would sort.
    pub fn step(&self, path: &Path, step: i64) -> Option<PathBuf> {
        sys::step(&self.0, path, step)
    }
}

/// Whether a name's ending is one of `READ_EXTS`.
fn is_picture(name: &[u8]) -> bool {
    let dot = name.iter().rposition(|&b| b == b'.');
    dot.is_some_and(|dot| READ_EXTS.iter().any(|e| name[dot..].eq_ignore_ascii_case(e.as_bytes())))
}

/// Which of `all` is `step` places from the file that is number `here`, or
/// that is none of them and has those before it for which `before` is true.
fn place<P>(all: &[P], here: Option<usize>, before: impl Fn(&P) -> bool, step: i64) -> Option<usize> {
    let n = all.len() as i64;
    let at = match here {
        Some(_) if n < 2 => return None,
        Some(i) => i as i64,
        None if n == 0 => return None,
        // Not there: the next is the first name that sorts after it, the
        // previous the last one before it (bisect_left on the keys).
        None => all.partition_point(before) as i64 - i64::from(step > 0),
    };
    Some((at + step).rem_euclid(n) as usize)
}

/// `Listing::step` of a listing made for it.
pub fn neighbour(path: &Path, step: i64) -> Option<PathBuf> {
    Listing::beside(path)?.step(path, step)
}

#[cfg(windows)]
pub use sys::{join, split};

/// Python's `neighbour`, but for the order.
#[cfg(windows)]
mod sys {
    use super::*;

    pub type Picture = String;

    fn is_sep(c: char) -> bool {
        c == '\\' || c == '/'
    }

    /// `ntpath.splitroot`: the byte lengths of the drive and of the root.
    fn split_root(p: &str) -> (usize, usize) {
        let norm: String = p.chars().map(|c| if c == '/' { '\\' } else { c }).collect();
        let b = norm.as_bytes();
        if b.first() == Some(&b'\\') {
            if b.get(1) == Some(&b'\\') {
                // UNC or a device path: \\server\share, \\?\UNC\server\share, \\?\C:
                let start = if norm.len() >= 8 && norm[2..8].eq_ignore_ascii_case("?\\UNC\\") { 8 } else { 2 };
                let Some(i) = norm[start..].find('\\').map(|i| i + start) else { return (p.len(), 0) };
                let Some(j) = norm[i + 1..].find('\\').map(|j| j + i + 1) else { return (p.len(), 0) };
                return (j, 1);
            }
            return (0, 1);
        }
        if b.get(1) == Some(&b':') && b[0].is_ascii() {
            let root = usize::from(b.get(2) == Some(&b'\\'));
            return (2, root);
        }
        (0, 0)
    }

    /// `ntpath.split`: (head, tail).
    pub fn split(p: &str) -> (String, String) {
        let (d, r) = split_root(p);
        let (dr, rest) = p.split_at(d + r);
        let i = rest.rfind(is_sep).map_or(0, |i| i + 1);
        let (head, tail) = rest.split_at(i);
        (format!("{dr}{}", head.trim_end_matches(is_sep)), tail.to_string())
    }

    /// `ntpath.join(folder, name)` for a plain name (no drive, no root).
    pub fn join(folder: &str, name: &str) -> String {
        let (d, r) = split_root(folder);
        let (drive, rest) = folder.split_at(d);
        let (root, path) = rest.split_at(r);
        let mut path = path.to_string();
        if path.chars().last().is_some_and(|c| !is_sep(c)) {
            path.push('\\');
        }
        path.push_str(name);
        if !path.is_empty() && root.is_empty() && drive.chars().last().is_some_and(|c| c != ':' && !is_sep(c)) {
            return format!("{drive}\\{path}");
        }
        format!("{drive}{root}{path}")
    }

    /// `str.lower`.
    pub fn lower(s: &str) -> String {
        s.to_lowercase()
    }

    /// The names beside `path` (`os.listdir`), sorted; None when they can't be listed.
    pub fn list(path: &Path) -> Option<Vec<Picture>> {
        let folder = split(&path.to_string_lossy()).0;
        if folder.is_empty() {
            return None; // os.listdir('') raises FileNotFoundError
        }
        if let Some(names) = names(&folder) {
            return sorted(names.into_iter());
        }
        let dir = std::fs::read_dir(folder).ok()?;
        sorted(dir.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()))
    }

    /// What is in `folder`, by name alone: without the short names (`DSC_00~1.JPG`) and
    /// in large pieces, which takes two thirds of the time of `read_dir`. None: it can't
    /// be read, or not in this way (an old server), and `read_dir` is to try.
    fn names(folder: &str) -> Option<Vec<String>> {
        use windows::core::PCWSTR;
        use windows::Win32::Storage::FileSystem::{
            FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW, FIND_FIRST_EX_LARGE_FETCH, WIN32_FIND_DATAW,
        };
        let all = dfv_engine::paths::long_path(Path::new(&join(folder, "*")));
        let all: Vec<u16> = all.to_string_lossy().encode_utf16().chain([0]).collect();
        let mut names = Vec::new();
        let mut room;
        let mut found = WIN32_FIND_DATAW::default();
        // SAFETY: a path that ends in a zero, and the structure that both calls fill, which
        // is there as long as they are; the search is closed once.
        unsafe {
            let search = FindFirstFileExW(PCWSTR(all.as_ptr()), FindExInfoBasic, (&raw mut found).cast(), FindExSearchNameMatch, None, FIND_FIRST_EX_LARGE_FETCH).ok()?;
            loop {
                let name = found.cFileName.split(|c| *c == 0).next().unwrap_or_default();
                // (A folder of 100,000 takes megabytes in one piece: it is asked for.)
                room = names.try_reserve(1).is_ok();
                if !room {
                    break;
                }
                names.push(String::from_utf16_lossy(name));
                if FindNextFileW(search, &mut found).is_err() {
                    break;
                }
            }
            let _ = FindClose(search);
        }
        room.then_some(names)
    }

    /// The pictures among `names`; None: no room for so many.
    pub fn sorted(names: impl Iterator<Item = String>) -> Option<Vec<Picture>> {
        let mut names: Vec<Picture> = order::all_of(names.filter(|n| is_picture(n.as_bytes())))?;
        // (`A.png` and `a.png` can be two files here, too.)
        let order = order::in_order(names.iter().map(|n| n.as_str()), |a, b| names[a].cmp(&names[b]))?;
        order::all_of(order.into_iter().map(|i| std::mem::take(&mut names[i])))
    }

    pub fn step(all: &[Picture], path: &Path, step: i64) -> Option<PathBuf> {
        let (folder, name) = split(&path.to_string_lossy());
        let alike = || {
            let lname = lower(&name);
            all.iter().position(|x| x.eq_ignore_ascii_case(&name) || !(x.is_ascii() && name.is_ascii()) && lower(x) == lname)
        };
        let here = all.iter().position(|x| *x == name).or_else(alike);
        place(all, here, |x| order::compare(x, &name).is_lt(), step).map(|i| join(&folder, &all[i]).into())
    }
}

/// Linux and macOS.
#[cfg(not(windows))]
mod sys {
    use std::ffi::{OsStr, OsString};
    use std::os::unix::ffi::OsStrExt;

    use super::*;
    use crate::files::samefile;

    /// What `order::key` gives, and the name itself: so no two are equal.
    pub type Picture = (Vec<u8>, OsString);

    fn keyed(name: OsString) -> Picture {
        (order::key(&name.to_string_lossy()), name)
    }

    /// The pictures beside `path`, sorted; None when they can't be listed.
    pub fn list(path: &Path) -> Option<Vec<Picture>> {
        let folder = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let files = std::fs::read_dir(folder).ok()?.filter_map(|e| e.ok()).filter_map(|e| {
            let name = e.file_name();
            // (A name that starts with a dot is a hidden one, here as in every
            // file manager; so are a Mac's `._IMG_1.jpg` on another system's disk.)
            let shown = !name.as_bytes().starts_with(b".");
            // A folder is none, nor what may never answer: a pipe, a device.
            // (The listing says it; what a link leads to, only opening does.)
            let file = shown && is_picture(name.as_bytes()) && e.file_type().is_ok_and(|t| t.is_file() || t.is_symlink());
            (file && !hidden(&e)).then(|| keyed(name))
        });
        let mut all: Vec<Picture> = order::all_of(files)?;
        all.sort_unstable();
        Some(all)
    }

    /// Finder's other mark for a hidden file. (It isn't in the listing: each
    /// picture is asked for it.)
    #[cfg(target_os = "macos")]
    fn hidden(e: &std::fs::DirEntry) -> bool {
        use std::os::macos::fs::MetadataExt;
        const UF_HIDDEN: u32 = 0x8000;
        e.metadata().is_ok_and(|m| m.st_flags() & UF_HIDDEN != 0)
    }

    #[cfg(not(target_os = "macos"))]
    fn hidden(_: &std::fs::DirEntry) -> bool {
        false
    }

    pub fn step(all: &[Picture], path: &Path, step: i64) -> Option<PathBuf> {
        let me = keyed(path.file_name()?.into());
        // Its name in capitals, or `é` as two characters in place of one, is
        // the same file on some disks and another one on others: they are asked.
        let alike = || {
            let from = all.partition_point(|x| x.0 < me.0);
            let same = |x: &Picture| samefile(path, &path.with_file_name(&x.1));
            all[from..].iter().take_while(|x| x.0 == me.0).position(same).map(|i| from + i)
        };
        let here = all.binary_search(&me).ok().or_else(alike);
        // (The rule above knows the accents of Europe and Vietnam. A Mac's disk takes both
        // ways of writing for one name in every script, and says which of them it has.)
        #[cfg(target_os = "macos")]
        let here = here.or_else(|| all.binary_search(&keyed(crate::viewer::os::name_on_disk(path)?)).ok());
        place(all, here, |x| *x < me, step).map(|i| path.with_file_name(&all[i].1))
    }
}

// ------------------------------------------------------------- without waiting

/// How long the window waits for a folder, or for a look at a file, before it
/// goes on without. (20,000 names of a disk of its own take a third of
/// that.) None: as long as it takes, as on Windows (nothing changes there; the
/// rest of this works there too, and is tested there).
const PATIENCE: Option<Duration> = if cfg!(windows) { None } else { Some(Duration::from_millis(50)) };

/// `PATIENCE`, and in a test's slow folder that of Linux on Windows, too.
pub fn patience() -> Option<Duration> {
    #[cfg(all(test, windows))]
    if slow::on() {
        return Some(Duration::from_millis(50));
    }
    PATIENCE
}

use later::within;
pub use later::Coming;

/// What a thread of its own finds.
#[cfg(any(test, not(windows)))]
mod later {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, TryRecvError};
    use std::sync::Arc;
    use std::time::Duration;

    pub struct Coming<T>(pub(super) Receiver<T>);

    impl<T> Coming<T> {
        /// What was found (None: nothing, the thread is gone), once it is there.
        pub fn now(&self) -> Option<Option<T>> {
            match self.0.try_recv() {
                Err(TryRecvError::Empty) => None,
                found => Some(found.ok()),
            }
        }
    }

    /// Have `look` done by a thread, and give what it finds within
    /// `patience`. Else where that will come, and `tell` is called once it has.
    /// None: no thread could be made.
    pub fn within<T: Send + 'static>(
        patience: Duration,
        look: impl FnOnce() -> T + Send + 'static,
        tell: impl FnOnce() + Send + 'static,
    ) -> Option<Result<T, Coming<T>>> {
        let (tx, rx) = channel();
        let late = Arc::new(AtomicBool::new(false));
        let is_late = late.clone();
        let work = move || {
            let _ = tx.send(look());
            if is_late.load(Ordering::SeqCst) {
                tell();
            }
        };
        std::thread::Builder::new().name("dfv-folder".into()).spawn(work).ok()?;
        super::super::steps::spawned();
        match rx.recv_timeout(patience) {
            Ok(found) => Some(Ok(found)),
            Err(RecvTimeoutError::Disconnected) => None,
            Err(RecvTimeoutError::Timeout) => {
                late.store(true, Ordering::SeqCst);
                // (It may have come just before the thread could know.)
                Some(rx.try_recv().map_err(|_| Coming(rx)))
            }
        }
    }
}

/// The program on Windows never waits so: there is no such thing as a
/// `Coming`, and what is done with one isn't in it (13 KB).
#[cfg(all(windows, not(test)))]
mod later {
    pub struct Coming<T>(std::convert::Infallible, std::marker::PhantomData<T>);

    impl<T> Coming<T> {
        pub fn now(&self) -> Option<Option<T>> {
            match self.0 {}
        }
    }

    pub fn within<T>(_: std::time::Duration, _: impl FnOnce() -> T, _: impl FnOnce()) -> Option<Result<T, Coming<T>>> {
        None
    }
}

/// `look` at a file, on the window's thread. Err: it takes too long, and
/// `tell` is called once it is there. (None: no thread could be made.)
pub fn look<T: Send + 'static>(
    patience: Option<Duration>,
    look: impl FnOnce() -> T + Send + 'static,
    tell: impl FnOnce() + Send + 'static,
) -> Result<T, Option<Coming<T>>> {
    match patience {
        None => Ok(look()),
        Some(p) => within(p, look, tell).ok_or(None)?.map_err(Some),
    }
}

/// Paging in a folder that hasn't answered yet.
#[derive(Default)]
pub struct Looking(Option<Asked>);

struct Asked {
    from: PathBuf,
    /// The keys pressed so far, together.
    step: i64,
    trigger: Trigger,
    found: Coming<Option<Listing>>,
}

/// The picture to open now, and what asked for it.
#[derive(Debug, PartialEq, Eq)]
pub struct Next {
    pub path: PathBuf,
    pub step: i64,
    pub trigger: Trigger,
}

impl Looking {
    /// Whether the folder of `from` is being looked at already: then `step`
    /// more are taken from there once it answers.
    pub fn more(&mut self, from: &Path, step: i64, trigger: Trigger) -> bool {
        match &mut self.0 {
            Some(a) if a.from == from => {
                a.step += step;
                a.trigger = trigger;
                true
            }
            _ => false,
        }
    }

    /// The picture `step` from `from`; None: there is none, or the folder
    /// is slow, and `tell` is called when `came` has it.
    pub fn next(
        &mut self,
        patience: Option<Duration>,
        from: &Path,
        step: i64,
        trigger: Trigger,
        tell: impl FnOnce() + Send + 'static,
    ) -> Option<Next> {
        self.0 = None;
        let path = match patience.and_then(|p| {
            let beside = from.to_path_buf();
            within(p, move || Listing::beside(&beside), tell)
        }) {
            None => neighbour(from, step),
            Some(Ok(found)) => found?.step(from, step),
            Some(Err(found)) => {
                self.0 = Some(Asked { from: from.into(), step, trigger, found });
                None
            }
        };
        path.map(|path| Next { path, step, trigger })
    }

    /// The folder has answered: the picture to open, if `here` is still where
    /// paging goes on from.
    pub fn came(&mut self, here: Option<&Path>) -> Option<Next> {
        let a = self.0.as_ref()?;
        if here != Some(&*a.from) {
            self.0 = None;
            return None;
        }
        let found = a.found.now()?.flatten();
        let a = self.0.take()?;
        // (Back and forth is where it was.)
        let path = found.filter(|_| a.step != 0)?.step(&a.from, a.step).filter(|p| *p != a.from)?;
        Some(Next { path, step: a.step, trigger: a.trigger })
    }
}

/// A test's folder that takes its time to answer, as one on a network does.
#[cfg(test)]
pub mod slow {
    use super::*;
    use std::sync::Mutex;

    static SLOW: Mutex<Option<(PathBuf, Duration)>> = Mutex::new(None);

    fn now() -> Option<(PathBuf, Duration)> {
        SLOW.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// Every look into `dir` takes `long` from now on (None: as long as it takes).
    pub fn set(dir: &Path, long: Option<Duration>) {
        *SLOW.lock().unwrap_or_else(|p| p.into_inner()) = long.map(|l| (dir.into(), l));
    }

    #[cfg(windows)]
    pub fn on() -> bool {
        now().is_some()
    }

    pub fn wait(path: &Path) {
        if let Some((_, long)) = now().filter(|(dir, _)| path.starts_with(dir)) {
            std::thread::sleep(long);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::app_events::key;
    use super::super::app_start::{pictures, Viewer};
    #[cfg(unix)]
    use super::super::os::Ask;
    use super::super::os::{Key, Mods};
    use super::*;
    use std::sync::mpsc::channel;
    use std::time::Instant;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dfv-folder-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// What is paged through from `first`, until it comes again.
    #[cfg(unix)]
    fn paged(first: &Path) -> Vec<PathBuf> {
        let mut out = vec![first.to_path_buf()];
        while let Some(next) = neighbour(out.last().unwrap(), 1).filter(|n| n != first) {
            assert_eq!(neighbour(&next, -1).as_ref(), out.last(), "and back");
            out.push(next);
        }
        out
    }

    /// On Linux and macOS: Explorer's order, and pictures that are files and
    /// not hidden.
    #[cfg(unix)]
    #[test]
    fn a_folder_of_everything() {
        let dir = folder("all");
        let pictures = ["_x.png", "0.PNG", "\u{c9}t\u{e9}.png", "IMG_9.jpg", "IMG_10.jpg", "img_11.JPG", "z.gif", "\u{416}.tif"];
        for name in pictures.iter().rev() {
            std::fs::write(dir.join(name), "").unwrap();
        }
        for name in [".hidden.png", "._IMG_9.jpg", "notes.txt", "png", "x.png.part", ".png"] {
            std::fs::write(dir.join(name), "").unwrap();
        }
        std::fs::create_dir(dir.join("a.png")).unwrap();
        let pipe = std::ffi::CString::new(dir.join("b.png").to_str().unwrap()).unwrap();
        // SAFETY: a name that ends in a zero.
        assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
        // A link is what it leads to, when it is opened.
        std::os::unix::fs::symlink("nowhere", dir.join("IMG_12.png")).unwrap();
        let mut want: Vec<PathBuf> = pictures.iter().map(|n| dir.join(n)).collect();
        want.insert(6, dir.join("IMG_12.png"));
        assert_eq!(paged(&want[0]), want);
        // From one that isn't there, or is no picture: where it would sort.
        for (from, next, previous) in [("IMG_9a.jpg", "IMG_10.jpg", "IMG_9.jpg"), ("notes.txt", "z.gif", "IMG_12.png"), ("~", "0.PNG", "_x.png")] {
            assert_eq!((neighbour(&dir.join(from), 1), neighbour(&dir.join(from), -1)), (Some(dir.join(next)), Some(dir.join(previous))), "{from}");
        }
        assert_eq!(neighbour(&want[0], -1).as_ref(), want.last());
        assert_eq!(neighbour(&want[0], 11), Some(want[2].clone()));
        // One alone has no other, but is one from elsewhere.
        std::fs::create_dir(dir.join("one")).unwrap();
        std::fs::write(dir.join("one/a.gif"), "").unwrap();
        assert_eq!(neighbour(&dir.join("one/a.gif"), 1), None);
        assert_eq!(neighbour(&dir.join("one/b.gif"), 1), Some(dir.join("one/a.gif")));
        assert_eq!(neighbour(&dir.join("none/b.gif"), 1), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Names that differ in capitals, or in how `\u{e9}` is written, or that are
    /// no text at all: each is a file of its own where the disk has it so.
    #[cfg(unix)]
    #[test]
    fn names_are_the_bytes_they_are() {
        use std::os::unix::ffi::OsStrExt;
        let dir = folder("bytes");
        let names: [&[u8]; 6] = [b"A.jpg", b"a.jpg", "e\u{301}.jpg".as_bytes(), "\u{e9}.jpg".as_bytes(), b"x\xfe.jpg", b"x\xff.jpg"];
        let at = |n: &[u8]| dir.join(std::ffi::OsStr::from_bytes(n));
        if names.iter().any(|n| std::fs::write(at(n), n).is_err()) {
            // (A Mac's disk takes text only.)
            std::fs::remove_dir_all(&dir).unwrap();
            return eprintln!("this disk has no such names: skipped");
        }
        // Where two of them are one file, it is there once.
        let there: Vec<PathBuf> = names.iter().map(|n| at(n)).filter(|p| std::fs::read_dir(&dir).unwrap().any(|e| e.unwrap().path() == *p)).collect();
        assert_eq!(paged(&there[0]), there);
        if there.len() == 6 {
            assert_eq!(neighbour(&at(b"X\xfe.jpg"), 1), Some(at(b"x\xfe.jpg")), "another name is no other file's");
        } else {
            assert_eq!(neighbour(&at(b"A.JPG"), 1), Some(there[1].clone()), "the same file by another name");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Finder gives a name as the disk has it, `open` and other programs as they like: a
    /// Mac's disk takes `が`, `한` and `é` as one letter or as its parts for the same.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_name_in_two_ways_of_writing() {
        let dir = folder("two-ways");
        // (On the disk by turns in one way and the other, and between two others.)
        let ways = [("\u{e9}t\u{e9}", "e\u{301}te\u{301}"), ("\u{304b}\u{3099}", "\u{304c}"), ("\u{d55c}", "\u{1112}\u{1161}\u{11ab}"), ("a\u{327}", "a\u{327}")];
        for (has, also) in ways {
            let at = |n: &str| dir.join(format!("{n}.png"));
            let all = [at("0"), at(has), at("\u{ffee}")];
            for f in &all {
                std::fs::write(f, "").unwrap();
            }
            let name = |p: &Path| p.file_name().map(|n| n.to_os_string());
            assert_eq!(crate::viewer::os::name_on_disk(&at(also)), name(&all[1]), "{also:?}");
            for from in [at(has), at(also)] {
                assert_eq!((neighbour(&from, 1), neighbour(&from, -1)), (Some(all[2].clone()), Some(all[0].clone())), "{from:?}");
            }
            assert_eq!(neighbour(&all[0], 1).as_ref(), Some(&all[1]));
            std::fs::remove_file(&all[1]).unwrap();
        }
        // A link has its own name; what isn't there has none.
        std::os::unix::fs::symlink("0.png", dir.join("link.png")).unwrap();
        assert_eq!(crate::viewer::os::name_on_disk(&dir.join("LINK.png")).as_deref(), Some("link.png".as_ref()));
        assert_eq!(crate::viewer::os::name_on_disk(&dir.join("none.png")), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// As many files as a full card has, in 60 ms at the most. The names are a camera's
    /// first; then some without zeros in front, which the disk doesn't give in
    /// order; then those with one that only Windows has the order of; then all with accents.
    #[test]
    #[ignore = "a measurement: run it alone"]
    fn twenty_thousand_files() {
        for (what, name) in [
            ("a camera's", (|i| format!("DSC_{:04} {}.JPG", i % 9999, i / 9999)) as fn(u32) -> String),
            ("without zeros", |i| format!("Holiday 2026 ({i}).jpg")),
            ("one in Japanese", |i| if i == 0 { "\u{306d}\u{3053}.jpg".into() } else { format!("Holiday 2026 ({i}).jpg") }),
            ("accented", |i| format!("Été à Paris ({i}).jpg")),
        ] {
            let dir = folder("many");
            for i in 0..20_000u32 {
                std::fs::write(dir.join(name(i * 7919 % 20_000)), "").unwrap();
            }
            let from = dir.join(name(5000));
            let mut ms: Vec<f64> = (0..41)
                .map(|_| {
                    let t = Instant::now();
                    assert!(neighbour(&from, 1).is_some());
                    t.elapsed().as_secs_f64() * 1e3
                })
                .collect();
            ms.sort_by(f64::total_cmp);
            println!("20,000 files, {what}, listed and ordered: {:.1} ms (the fastest {:.1}, the slowest {:.1})", ms[20], ms[0], ms[40]);
            std::fs::remove_dir_all(&dir).unwrap();
            assert!(ms[20] <= 60.0);
        }
    }

    #[test]
    fn what_takes_too_long_is_told_later() {
        assert_eq!(PATIENCE.map(|p| p.as_millis()), if cfg!(windows) { None } else { Some(50) });
        let long = Duration::from_secs(20);
        assert!(matches!(within(long, || 7, || panic!("it was in time")), Some(Ok(7))));
        assert!(matches!(look(None, || 7, || panic!("it was waited for")), Ok(7)));
        let (go, wait) = channel::<()>();
        let (told, tell) = channel();
        let t = Instant::now();
        let look = move || {
            let _ = wait.recv();
            7
        };
        let Some(Err(found)) = within(Duration::from_millis(5), look, move || told.send(()).unwrap()) else { panic!("it can't be") };
        assert!(t.elapsed() < long && found.now().is_none());
        go.send(()).unwrap();
        tell.recv_timeout(long).unwrap();
        assert_eq!(found.now(), Some(Some(7)));
    }

    #[test]
    fn keys_wait_for_a_folder_together() {
        let dir = folder("wait");
        let file = |n: usize| dir.join(format!("{n}.png"));
        for n in 1..=5 {
            std::fs::write(file(n), "").unwrap();
        }
        let here = file(2);
        // (Two keys on, then back again: nothing to open.)
        for (keys, step, open) in [(&[1, 1, 1, -1][..], 2, Some(4)), (&[1, -1], 0, None), (&[-1], -1, Some(1)), (&[1, 1, 1, 1, 1], 5, None)] {
            let (tx, found) = channel();
            let mut l = Looking(Some(Asked { from: here.clone(), step: keys[0], trigger: Trigger::Key, found: later::Coming(found) }));
            for &k in &keys[1..] {
                assert!(l.more(&here, k, Trigger::Arrow));
            }
            assert_eq!(l.came(Some(&here)), None, "not yet");
            assert!(l.0.is_some() && !Looking::default().more(&here, 1, Trigger::Key));
            tx.send(Listing::beside(&here)).unwrap();
            let trigger = if keys.len() > 1 { Trigger::Arrow } else { Trigger::Key };
            assert_eq!(l.came(Some(&here)), open.map(|n| Next { path: file(n), step, trigger }), "{keys:?}");
            assert!(l.0.is_none());
        }
        // Another picture was opened meanwhile, or the folder can't be read.
        for (now, answer) in [(Some(file(3)), Listing::beside(&here)), (None, None), (Some(here.clone()), None)] {
            let (tx, found) = channel();
            tx.send(answer).unwrap();
            let mut l = Looking(Some(Asked { from: here.clone(), step: 1, trigger: Trigger::Key, found: later::Coming(found) }));
            assert!(!l.more(&file(3), 1, Trigger::Key));
            assert_eq!(l.came(now.as_deref()), None);
            assert!(l.0.is_none());
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The window goes on while a folder takes a second to answer, and the
    /// keys pressed meanwhile count.
    #[test]
    fn a_slow_folder_holds_up_nothing() {
        const NONE: Mods = Mods { shift: false, ctrl: false };
        let dir = pictures("slow", &[("1.tif", 90, 60, [200, 0, 0]), ("2.tif", 90, 60, [0, 200, 0]), ("3.tif", 90, 60, [0, 0, 200])]);
        let v = Viewer::open(Some(dir.join("1.tif")), (300, 241));
        v.until_shown("1.tif");
        let second = Duration::from_secs(1);
        slow::set(&dir, Some(second));
        let t = Instant::now();
        for _ in 0..2 {
            assert!(key(v.win, Key::PageDown, NONE, false));
        }
        assert!(v.app(|a| a.pending_path.is_none()));
        // (Half of it, for a PC that is busy: it is 50 ms.)
        assert!(t.elapsed() < second / 2, "{:?}", t.elapsed());
        v.until_shown("3.tif");
        assert!(t.elapsed() >= second);
        // Another picture opened meanwhile: the answer comes too late for its keys.
        assert!(key(v.win, Key::PageDown, NONE, false));
        slow::set(&dir, None);
        v.app(|a| a.open_path(dir.join("2.tif"), Trigger::Open));
        v.until_shown("2.tif");
        v.win.run(second * 5 / 4, || false);
        v.until_shown("2.tif");
        v.end(dir);
    }

    /// What opening would wait for for ever is refused, by whatever way it is
    /// asked for, and the next picture opens.
    #[cfg(unix)]
    #[test]
    fn a_pipe_among_the_pictures() {
        const NONE: Mods = Mods { shift: false, ctrl: false };
        let dir = pictures("pipe-in", &[("1.tif", 90, 60, [200, 0, 0]), ("3.tif", 90, 60, [0, 0, 200])]);
        let pipe = std::ffi::CString::new(dir.join("pipe").to_str().unwrap()).unwrap();
        // SAFETY: a name that ends in a zero.
        assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
        std::os::unix::fs::symlink("pipe", dir.join("2.png")).unwrap();
        let v = Viewer::open(Some(dir.join("1.tif")), (300, 241));
        v.until_shown("1.tif");
        let refused = |name: &str| {
            v.until(name, |a| a.pending_path.is_none());
            let asked = v.win.seen(|s| std::mem::take(&mut s.asked));
            let [Ask::Message { text, .. }] = &asked[..] else { panic!("{asked:?}") };
            assert!(text.starts_with(&format!("Can't open {name}")), "{text}");
        };
        assert!(key(v.win, Key::PageDown, NONE, false));
        refused("2.png");
        assert!(key(v.win, Key::PageDown, NONE, false));
        v.until_shown("3.tif");
        for name in ["pipe", "2.png"] {
            v.app(|a| a.open_path(dir.join(name), Trigger::Drop));
            refused(name);
        }
        v.app(|a| a.open_path(dir.join("1.tif"), Trigger::Open));
        v.until_shown("1.tif");
        v.end(dir);
    }

    #[cfg(windows)]
    #[test]
    fn split_and_join_as_ntpath() {
        assert_eq!(split(r"C:\a\b.png"), (r"C:\a".into(), "b.png".into()));
        assert_eq!(split(r"C:\b.png"), (r"C:\".into(), "b.png".into()));
        assert_eq!(split(r"C:b.png"), ("C:".into(), "b.png".into()));
        assert_eq!(split(r"C:\a\\b.png"), (r"C:\a".into(), "b.png".into()));
        assert_eq!(split(r"C:\a\"), (r"C:\a".into(), "".into()));
        assert_eq!(split("C:/a/b.png"), ("C:/a".into(), "b.png".into()));
        assert_eq!(split(r"\\srv\share\x\y.tif"), (r"\\srv\share\x".into(), "y.tif".into()));
        assert_eq!(split(r"\\srv\share\y.tif"), (r"\\srv\share\".into(), "y.tif".into()));
        assert_eq!(split(r"\\?\C:\x\y.tif"), (r"\\?\C:\x".into(), "y.tif".into()));
        assert_eq!(split("b.png"), ("".into(), "b.png".into()));
        assert_eq!(join(r"C:\a", "b.png"), r"C:\a\b.png");
        assert_eq!(join(r"C:\", "b.png"), r"C:\b.png");
        assert_eq!(join("C:", "b.png"), "C:b.png");
        assert_eq!(join("C:/a/", "b.png"), "C:/a/b.png");
        assert_eq!(join(r"\\srv\share", "b.png"), r"\\srv\share\b.png");
        assert_eq!(join(r"\\srv\share\", "b.png"), r"\\srv\share\b.png");
    }

    #[cfg(windows)]
    fn neighbour_in(folder: &str, name: &str, names: &[&str], step: i64) -> Option<String> {
        let path = join(folder, name);
        let found = Listing(sys::sorted(names.iter().map(|s| s.to_string()))?).step(Path::new(&path), step)?;
        Some(found.to_str().unwrap().into())
    }

    /// The cases of tests/test_window_paging.py on a listing.
    #[cfg(windows)]
    #[test]
    fn neighbour_cases_of_the_python_test() {
        let d = r"C:\pics";
        let nb = |name: &str, step| neighbour_in(d, name, &["a.png", "B.png", "c.tif", "notes.txt", "d.jpg"], step);
        let at = |name: &str| Some(join(d, name));
        assert_eq!(nb("a.png", 1), at("B.png"));
        assert_eq!(nb("a.png", -1), at("d.jpg"));
        assert_eq!(nb("d.jpg", 1), at("a.png"));
        assert_eq!(nb("A.PNG", 1), at("B.png"));
        assert_eq!(nb("b.PNG", -1), at("a.png"));
        assert_eq!(nb("bb.png", 1), at("c.tif"));
        assert_eq!(nb("bb.png", -1), at("B.png"));
        assert_eq!(nb("zz.png", 1), at("a.png"));
        assert_eq!(nb("0.png", -1), at("d.jpg"));
        assert_eq!(nb("notes.txt", 1), at("a.png"), "a name that isn't a picture steps from where it would sort");
        assert_eq!(nb("a.png", 2), at("c.tif"));
        assert_eq!(nb("a.png", -6), at("c.tif"));
        assert_eq!(neighbour_in(d, "only.png", &["only.png"], 1), None);
        assert_eq!(neighbour_in(d, "ONLY.PNG", &["only.png"], 1), None);
        assert_eq!(neighbour_in(d, "other.png", &["only.png"], 1), at("only.png"));
        assert_eq!(neighbour_in(d, "x.png", &["a.txt"], 1), None);
        assert_eq!(neighbour(Path::new(r"C:\no\such\folder\dfv\x.png"), 1), None);
        assert_eq!(neighbour(Path::new("x.png"), 1), None, "os.listdir('') fails");
    }

    /// The folder's order is Explorer's, not that of `str.lower` which 1.1.0 had (`IMG_10`
    /// before `IMG_9`): decided on 2026-12-22 (P6-F22), as the user sees the folder
    /// there, and Linux and macOS have paged so since P6-L5.
    #[cfg(windows)]
    #[test]
    fn numbers_by_their_value_and_capitals_apart() {
        let d = r"C:\p";
        let list = ["IMG_10.jpg", "\u{e9}.png", "img_9.JPG", "z.png", "a.PNG", "IMG_009.jpg", "f1.tif", "A.png", "K.png", "\u{212a}.png"];
        let mut order = vec!["A.png".to_string()];
        for _ in 1..list.len() {
            let next = neighbour_in(d, order.last().unwrap(), &list, 1).unwrap();
            order.push(split(&next).1);
        }
        assert_eq!(order, ["A.png", "a.PNG", "\u{e9}.png", "f1.tif", "IMG_009.jpg", "img_9.JPG", "IMG_10.jpg", "K.png", "\u{212a}.png", "z.png"]);
        assert_eq!(neighbour_in(d, "z.png", &list, 1), Some(join(d, "A.png")), "round at the end");
        // One that isn't there, or no longer: from where it would be.
        for (name, next, previous) in [("IMG_9a.jpg", "IMG_10.jpg", "img_9.JPG"), ("IMG_11.jpg", "K.png", "IMG_10.jpg"), ("\u{306d}.jpg", "A.png", "z.png")] {
            assert_eq!([1, -1].map(|s| neighbour_in(d, name, &list, s)), [Some(join(d, next)), Some(join(d, previous))], "{name}");
        }
        // The same file in other capitals.
        assert_eq!(neighbour_in(d, "\u{c9}.PNG", &list, 1), Some(join(d, "f1.tif")));
        assert_eq!(sys::lower("\u{3a3}A\u{3a3}"), "\u{3c3}a\u{3c2}", "final sigma, as Python's str.lower");
        assert_eq!(sys::lower("\u{130}"), "i\u{307}");
    }

    /// Paging in the window: on, back and round at both ends in Explorer's
    /// order, with what is in the folder when the key is pressed, whether pictures are
    /// read ahead or not.
    #[test]
    fn the_window_pages_in_explorers_order() {
        const NONE: Mods = Mods { shift: false, ctrl: false };
        // (Not a kind that is shown straight from its file: Windows keeps such a file from being deleted.)
        let fill = |dir: &Path, names: &[&str]| {
            for n in names {
                std::fs::write(dir.join(n), [b"P6 90 60 255\n".to_vec(), vec![200; 90 * 60 * 3]].concat()).unwrap();
            }
        };
        for ahead in [false, true] {
            let test = if ahead { "order-ahead" } else { "order" };
            let dir = folder(test);
            fill(&dir, &["IMG_10.ppm", "IMG_9.ppm", "img_1.ppm", "IMG_100.ppm", "Z.ppm", "a.ppm"]);
            let from = dir.join("IMG_9.ppm");
            let v = if ahead { Viewer::open_ahead(from, (300, 241)) } else { Viewer::open(Some(from), (300, 241)) };
            v.until_shown("IMG_9.ppm");
            let ready = || {
                if ahead {
                    v.until("what is read ahead", |a| a.cache.idle());
                }
            };
            let page = |k: Key, names: &[&str]| {
                for name in names {
                    ready();
                    assert!(key(v.win, k, NONE, false));
                    v.until_shown(name);
                }
                ready();
            };
            page(Key::PageDown, &["IMG_10.ppm", "IMG_100.ppm", "Z.ppm", "a.ppm", "img_1.ppm", "IMG_9.ppm", "IMG_10.ppm"]);
            page(Key::PageUp, &["IMG_9.ppm", "img_1.ppm", "a.ppm", "Z.ppm", "IMG_100.ppm", "IMG_10.ppm"]);
            // Added between this one and the next, which may be there already; and before it.
            fill(&dir, &["IMG_11.ppm", "IMG_9b.ppm"]);
            page(Key::PageDown, &["IMG_11.ppm", "IMG_100.ppm"]);
            page(Key::PageUp, &["IMG_11.ppm", "IMG_10.ppm", "IMG_9b.ppm", "IMG_9.ppm"]);
            // The next one deleted, then the one on the screen.
            std::fs::remove_file(dir.join("IMG_9b.ppm")).unwrap();
            page(Key::PageDown, &["IMG_10.ppm"]);
            std::fs::remove_file(dir.join("IMG_10.ppm")).unwrap();
            page(Key::PageDown, &["IMG_11.ppm"]);
            // The next one renamed to the first, then the last to the next.
            std::fs::rename(dir.join("IMG_100.ppm"), dir.join("0.ppm")).unwrap();
            page(Key::PageDown, &["Z.ppm", "0.ppm", "a.ppm"]);
            std::fs::rename(dir.join("Z.ppm"), dir.join("a2.ppm")).unwrap();
            page(Key::PageDown, &["a2.ppm", "img_1.ppm"]);
            page(Key::PageUp, &["a2.ppm", "a.ppm", "0.ppm", "IMG_11.ppm"]);
            v.end(dir);
        }
    }

    /// Python's `formats.READ_EXTS`, where the kind is read, and some more.
    #[test]
    fn read_exts_are_those_of_the_kinds() {
        const PYTHON: &str = ".tif .tiff .btf .tf8 .fits .fit .fts .jpg .jpeg .jpe .jfif .png .webp .gif .svg .avif .heic .heif .jxl .jp2 .j2k .j2c .jpc .jpf .jpx \
            .jxr .wdp .hdp .qoi .bmp .dib .tga .dds .exr .hdr .pcx .apng .psd .psb .ico .cur .icns .ppm .pgm .pbm .pnm .pfm .pam .sgi .rgb .bw .xbm .xpm .ras .im \
            .msp .dcx .blp .pcd .dng .cr2 .cr3 .nef .nrw .arw .srf .sr2 .raf .orf .rw2 .pef .srw .erf .kdc .dcr .mrw .3fr .x3f";
        for ext in PYTHON.split_whitespace().chain([".jph", ".svgz", ".jls", ".wbmp"]) {
            let kind = KINDS.iter().find(|k| k.exts.contains(&ext)).unwrap_or_else(|| panic!("{ext}"));
            assert_eq!(READ_EXTS.contains(&ext), kind.ready(), "{ext}");
        }
    }
}
