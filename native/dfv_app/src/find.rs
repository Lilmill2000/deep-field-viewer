//! The pictures `convert --to` is given (PHASE6_DESIGN 6.5): files, folders,
//! patterns (`*.jpg`, where the shell hasn't filled them in) and lists
//! (`@list.txt`, a name a line).
//!
//! - A file named by the user is taken as it is, whatever its name: opening it
//!   says what is wrong with it.
//! - In a folder, and for a pattern, only files whose extension is that of a
//!   kind that can be opened (`dfv_engine::kinds`) are taken, in the
//!   order the viewer and Explorer have (`viewer::folder::order`: `IMG_9` before `IMG_10`); hidden ones aren't, nor what a Mac puts beside
//!   a file on a foreign disk (`._IMG_9.jpg`).
//! - A picture that is online only (OneDrive, iCloud) is never
//!   opened by a folder walk, which would download it: it is told as left out.
//!   What the folder's listing says of it is enough to know; nothing is opened.
//! - What isn't a file at all (a pipe, a device) is left alone in a folder:
//!   opening one may wait for ever.
//! - A link to a file is a file. A link to a folder isn't entered, so no walk
//!   goes round in a circle or out of the folder given; it is told too. (One
//!   given by name is entered: that is what was asked for.)
//! - A file that is given twice is converted once. Two whose names only look
//!   alike (`A.png` and `a.png` where capitals count, names that aren't text)
//!   are two.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs::Metadata;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{self, AtomicI32};

use dfv_engine::kinds::{KindRow, KINDS};
use dfv_engine::paths::long_path;

use crate::files::{self, FileId};
use crate::names::fold;
use crate::viewer::folder::order;
use crate::words;

/// A picture to convert.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picture {
    pub path: PathBuf,
    /// Its folder below the one given, kept below the output folder.
    pub under: PathBuf,
    /// The file's size, 0 where it wasn't told.
    pub bytes: u64,
}

/// Why something in a folder was left out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Left {
    /// Its contents aren't on this computer.
    OnlineOnly,
    LinkToFolder,
    /// A folder whose name Windows' own way with names doesn't reach.
    OddName,
}

impl Left {
    pub const ALL: [Left; 3] = [Left::OnlineOnly, Left::LinkToFolder, Left::OddName];

    /// Its name in `--json`.
    pub fn key(self) -> &'static str {
        match self {
            Left::OnlineOnly => "online_only",
            Left::LinkToFolder => "link_to_folder",
            Left::OddName => "folder_name",
        }
    }
}

/// What was found.
#[derive(Debug, Default)]
pub struct Found {
    pub pictures: Vec<Picture>,
    pub left_out: Vec<(PathBuf, Left)>,
    /// What was asked for and isn't there or can't be read, and why.
    pub failed: Vec<(PathBuf, String)>,
}

/// Look through `inputs`. `recurse`: the folders inside the folders too.
/// `out`: the folder that is written to, which isn't walked into (what an
/// earlier run saved isn't a source), but may itself be given. `so_far` is told
/// now and then how many pictures were found. Once `stop` is other than 0 this
/// ends, with what it has.
pub fn find(inputs: &[OsString], recurse: bool, out: &Path, stop: &AtomicI32, so_far: &mut dyn FnMut(usize)) -> Found {
    let mut look = Look {
        recurse,
        exts: KINDS.iter().flat_map(|k| k.exts.iter().map(move |&e| (e, k))).collect(),
        out: Folder::of(out),
        seen: HashMap::new(),
        folders: HashMap::new(),
        listings: 0,
        full: false,
        found: Found::default(),
        stop,
        so_far,
    };
    for input in inputs {
        look.input(input, true);
    }
    look.found
}

/// Which folder it is, whatever way leads there.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Folder {
    Id(FileId),
    /// It has no number, or isn't there: its path, or as much as is known of it.
    Path(PathBuf),
}

impl Folder {
    /// None when it isn't there.
    pub fn of(dir: &Path) -> Option<Folder> {
        let dir = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
        files::file_id(dir).map(Folder::Id).or_else(|| std::fs::canonicalize(long_path(dir)).ok().map(Folder::Path))
    }
}

/// A picture that was taken: the name it has in its folder, the listing it was
/// in, and where it is in `Found::pictures`.
type Seen = (OsString, usize, usize);

struct Look<'a> {
    recurse: bool,
    /// Whose they are. (Whether that opens is asked for a file that has it: for HEIC, Linux
    /// loads a library then, which takes 9 MB of addresses and some milliseconds.)
    exts: HashMap<&'static str, &'static KindRow>,
    out: Option<Folder>,
    /// The pictures taken, by their folder and a name they may share.
    seen: HashMap<(Folder, String), Vec<Seen>>,
    /// Folders as given, and what they really are.
    folders: HashMap<PathBuf, Folder>,
    /// Folders read so far. 0 stands for no listing: a file given by name.
    listings: usize,
    /// There is no memory for more pictures: megabytes in one piece for 100,000.
    full: bool,
    found: Found,
    stop: &'a AtomicI32,
    so_far: &'a mut dyn FnMut(usize),
}

impl Look<'_> {
    fn stopped(&self) -> bool {
        self.full || self.stop.load(atomic::Ordering::Acquire) != 0
    }

    fn input(&mut self, input: &OsStr, lists: bool) {
        if self.stopped() {
            return;
        }
        let path = Path::new(input);
        // A file given by name: opening it will say why it can't be, if so.
        let named = |bytes| {
            let own = files::own_name(path).map_or_else(|| path.to_path_buf(), |name| path.with_file_name(name));
            Picture { path: own, under: PathBuf::new(), bytes }
        };
        match std::fs::metadata(long_path(path)) {
            Ok(m) if m.is_dir() => self.folder(path, Path::new(""), &[]),
            Ok(m) => self.take(named(m.len()), 0),
            Err(_) if lists && input.as_encoded_bytes().starts_with(b"@") => self.list(input),
            Err(_) if is_pattern(input) => self.pattern(path),
            Err(_) => self.take(named(0), 0),
        }
    }

    /// `@list.txt`: a file, folder or pattern on each line.
    fn list(&mut self, input: &OsStr) {
        // SAFETY: what follows an ASCII letter in bytes that came from an OsStr.
        let name = PathBuf::from(unsafe { OsStr::from_encoded_bytes_unchecked(&input.as_encoded_bytes()[1..]) });
        let data = match std::fs::read(long_path(&name)) {
            Ok(data) => data,
            Err(e) => {
                let why = format!("The list can't be read: {}", said(&e));
                return self.found.failed.push((name, why));
            }
        };
        // (Windows' PowerShell writes UTF-16.)
        let data = match data.strip_prefix(b"\xFF\xFE") {
            Some(wide) => {
                let units = wide.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]]));
                char::decode_utf16(units).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER)).collect::<String>().into_bytes()
            }
            None => data,
        };
        let data = data.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&data);
        for line in data.split(|&b| b == b'\n') {
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if !line.trim_ascii().is_empty() {
                self.input(&os_name(line), false);
            }
        }
    }

    /// Take a picture, unless it was taken before. `listing`: where it was.
    fn take(&mut self, picture: Picture, listing: usize) {
        if self.found.pictures.try_reserve(1).is_err() || self.seen.try_reserve(1).is_err() {
            self.full = true;
            return self.found.failed.push((picture.path, words::NO_ROOM_FOR_MORE.into()));
        }
        if let Some(name) = picture.path.file_name().map(OsStr::to_os_string) {
            let folder = self.real(picture.path.parent().unwrap_or(Path::new("")));
            let seen = self.seen.entry((folder, fold(&name))).or_default();
            let pictures = &self.found.pictures;
            // (What one listing holds is never one file twice.)
            let twice = |(was, its, at): &Seen| {
                *was == name || (*its != listing || listing == 0) && files::samefile(&pictures[*at].path, &picture.path)
            };
            if seen.iter().any(twice) {
                return;
            }
            seen.push((name, listing, pictures.len()));
        }
        self.found.pictures.push(picture);
        (self.so_far)(self.found.pictures.len());
    }

    /// The folder that `dir` is; just its path when it isn't there.
    fn real(&mut self, dir: &Path) -> Folder {
        if let Some(real) = self.folders.get(dir) {
            return real.clone();
        }
        let real = Folder::of(dir).unwrap_or_else(|| Folder::Path(dir.into()));
        self.folders.insert(dir.into(), real.clone());
        real
    }

    /// What `dir` holds that isn't hidden, in the order the viewer pages through it.
    fn listing(&mut self, dir: &Path) -> (Vec<Entry>, std::io::Result<()>) {
        self.listings += 1;
        (self.so_far)(self.found.pictures.len());
        let (stop, mut entries) = (self.stop, Vec::<Entry>::new());
        let read = std::fs::read_dir(long_path(dir)).and_then(|dir| {
            for e in dir.take_while(|_| stop.load(atomic::Ordering::Acquire) == 0) {
                entries.try_reserve(1)?;
                entries.push(Entry::new(&e?));
            }
            Ok(())
        });
        entries.retain(|e| !e.hidden);
        // (Each goes to its place in the list it lies in.)
        let order = order::in_order(entries.iter().map(|e| e.text.as_str()), |a, b| entries[a].name.cmp(&entries[b].name));
        let Some(mut place) = order else { return (Vec::new(), Err(std::io::ErrorKind::OutOfMemory.into())) };
        for i in 0..place.len() {
            // `place[i]`: where the one that belongs at `i` was at first. Those before `i` have
            // been swapped with theirs since: follow where it went.
            let mut from = place[i];
            while from < i {
                from = place[from];
            }
            place[i] = from;
            entries.swap(i, from);
        }
        (entries, read)
    }

    /// The pictures in `dir`, then with `recurse` those of its folders.
    /// `under`: the way from the folder given to this one. `like`: what the
    /// pictures' names have to match (nothing: any).
    fn folder(&mut self, dir: &Path, under: &Path, like: &[char]) {
        // (Folders lie in folders deeper than a thread's stack goes.)
        let mut next = vec![(dir.to_path_buf(), under.to_path_buf())];
        while let Some((dir, under)) = next.pop() {
            let inside = self.one_folder(&dir, &under, like);
            next.extend(inside.into_iter().rev());
        }
    }

    /// The pictures in `dir` itself. Gives the folders to go into.
    fn one_folder(&mut self, dir: &Path, under: &Path, like: &[char]) -> Vec<(PathBuf, PathBuf)> {
        let mut inside = Vec::new();
        let (entries, read) = self.listing(dir);
        let listing = self.listings;
        if let Err(e) = read {
            self.found.failed.push((dir.into(), format!("This folder can't be read: {}", said(&e))));
        }
        for e in entries.iter().filter(|e| e.file || e.link) {
            if self.stopped() {
                return inside;
            }
            if !self.exts.get(e.ext().as_str()).is_some_and(|k| k.ready()) || !(like.is_empty() || matches(like, &e.text)) {
                continue;
            }
            let path = dir.join(&e.name);
            // What a link leads to, the listing doesn't say.
            let (bytes, online) = match e.link.then(|| std::fs::metadata(long_path(&path))) {
                Some(Ok(m)) if !m.is_file() => continue,
                Some(Ok(m)) => (m.len(), online_only(&m)),
                _ => (e.bytes, e.online),
            };
            if online {
                self.found.left_out.push((path, Left::OnlineOnly));
            } else {
                self.take(Picture { path, under: under.into(), bytes }, listing);
            }
        }
        if !self.recurse {
            return inside;
        }
        for e in entries.iter().filter(|e| e.folder || e.link) {
            if self.stopped() {
                break;
            }
            let path = dir.join(&e.name);
            if e.link && std::fs::metadata(long_path(&path)).is_ok_and(|m| m.is_dir()) {
                self.found.left_out.push((path, Left::LinkToFolder));
            } else if e.folder && e.odd() {
                self.found.left_out.push((path, Left::OddName));
            } else if e.folder && !e.link && (self.out.is_none() || Some(self.real(&path)) != self.out) {
                inside.push((path, under.join(&e.name)));
            }
        }
        inside
    }

    /// `photos/2024-*/IMG*.jpg`: every part may be a pattern. With `recurse`
    /// the last one also goes for the folders below.
    fn pattern(&mut self, path: &Path) {
        let mut base = PathBuf::new();
        let mut parts: Vec<OsString> = Vec::new();
        for c in path.components() {
            if parts.is_empty() && !matches!(c, Component::Normal(p) if is_pattern(p)) {
                base.push(c);
            } else {
                parts.push(c.as_os_str().into());
            }
        }
        let mut dirs = vec![(base, PathBuf::new())];
        let last = parts.pop().unwrap_or_default();
        for part in parts {
            let like = folded(&part);
            let mut deeper = Vec::new();
            for (dir, under) in dirs {
                let mut names = self.listing(&dir).0;
                names.retain(|e| (e.folder || e.link) && !e.odd() && matches(&like, &e.text));
                deeper.extend(names.into_iter().map(|e| (dir.join(&e.name), under.join(&e.name))));
            }
            dirs = deeper;
        }
        let before = (self.found.pictures.len(), self.found.left_out.len(), self.found.failed.len());
        for (dir, under) in dirs {
            // (Without `recurse` all go into the one folder.)
            let under = if self.recurse { under } else { PathBuf::new() };
            self.folder(&dir, &under, &folded(&last));
        }
        if !self.stopped() && before == (self.found.pictures.len(), self.found.left_out.len(), self.found.failed.len()) {
            self.found.failed.push((path.into(), "No picture has a name like that.".into()));
        }
    }
}

/// One name of a folder's listing.
struct Entry {
    name: OsString,
    text: String,
    file: bool,
    folder: bool,
    link: bool,
    hidden: bool,
    online: bool,
    bytes: u64,
}

impl Entry {
    /// (Windows' listing holds all of this; elsewhere each file is asked for it.)
    fn new(e: &std::fs::DirEntry) -> Entry {
        let name = e.file_name();
        let meta = e.metadata().ok();
        let text = name.to_string_lossy().into_owned();
        let kind = e.file_type().ok();
        Entry {
            file: kind.is_none_or(|k| k.is_file()),
            folder: kind.is_some_and(|k| k.is_dir()),
            link: kind.is_some_and(|k| k.is_symlink()),
            hidden: text.starts_with("._") || meta.as_ref().is_some_and(|m| hidden(&text, m)),
            online: meta.as_ref().is_some_and(online_only),
            bytes: meta.map_or(0, |m| m.len()),
            name,
            text,
        }
    }

    /// Whether the name ends in a dot or a space, which Windows takes off: what it
    /// then finds, if anything, is another folder.
    fn odd(&self) -> bool {
        cfg!(windows) && self.text.ends_with(['.', ' '])
    }

    fn ext(&self) -> String {
        self.text.rfind('.').filter(|&dot| dot > 0).map_or_else(String::new, |dot| self.text[dot..].to_lowercase())
    }
}

#[cfg(windows)]
fn hidden(_name: &str, m: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const HIDDEN: u32 = 0x2;
    m.file_attributes() & HIDDEN != 0
}

#[cfg(not(windows))]
fn hidden(name: &str, m: &Metadata) -> bool {
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt;
        const UF_HIDDEN: u32 = 0x8000;
        if m.st_flags() & UF_HIDDEN != 0 {
            return true;
        }
    }
    let _ = m;
    name.starts_with('.')
}

/// Whether reading the file would first download it.
#[cfg(windows)]
fn online_only(m: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    online_attributes(m.file_attributes())
}

#[cfg(windows)]
fn online_attributes(a: u32) -> bool {
    const OFFLINE: u32 = 0x1000;
    const RECALL_ON_OPEN: u32 = 0x4_0000;
    const RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
    a & (OFFLINE | RECALL_ON_OPEN | RECALL_ON_DATA_ACCESS) != 0
}

/// macOS marks a file whose contents are in iCloud (or another provider's
/// cloud) "dataless". Linux has no such mark.
#[cfg(not(windows))]
fn online_only(m: &Metadata) -> bool {
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt;
        const SF_DATALESS: u32 = 0x4000_0000;
        return m.st_flags() & SF_DATALESS != 0;
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = m;
        false
    }
}

/// A system error's own words.
fn said(e: &std::io::Error) -> String {
    let text = e.to_string();
    let words = text.rsplit_once(" (os error").map_or(text.as_str(), |(w, _)| w);
    let words = words.trim_end().trim_end_matches('.');
    format!("{words}.")
}

/// A line of a list as a name: UTF-8, or on Linux and macOS whatever it is.
fn os_name(line: &[u8]) -> OsString {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        OsStr::from_bytes(line).into()
    }
    #[cfg(not(unix))]
    {
        String::from_utf8_lossy(line).into_owned().into()
    }
}

fn is_pattern(name: &OsStr) -> bool {
    name.as_encoded_bytes().iter().any(|b| matches!(b, b'*' | b'?'))
}

/// A name as `matches` compares it: on Linux capitals count.
fn folded(name: impl AsRef<OsStr>) -> Vec<char> {
    let text = name.as_ref().to_string_lossy();
    if cfg!(any(windows, target_os = "macos")) {
        text.chars().flat_map(char::to_lowercase).collect()
    } else {
        text.chars().collect()
    }
}

/// Whether `name` is like `pattern` (folded): `*` stands for any characters,
/// `?` for one.
fn matches(pattern: &[char], name: &str) -> bool {
    let name = folded(name);
    let (mut p, mut n) = (0, 0);
    // The last star, and how far it reaches.
    let mut star: Option<(usize, usize)> = None;
    while n < name.len() {
        match pattern.get(p) {
            Some('*') => {
                star = Some((p, n));
                p += 1;
            }
            Some(&c) if c == '?' || c == name[n] => {
                p += 1;
                n += 1;
            }
            _ => match &mut star {
                Some((at, reach)) => {
                    *reach += 1;
                    (p, n) = (*at + 1, *reach);
                }
                None => return false,
            },
        }
    }
    pattern[p..].iter().all(|&c| c == '*')
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scratch folder of its own for each test, with these files in it.
    fn scratch(name: &str, files: &[&str]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dfv-app-find-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for f in files {
            std::fs::create_dir_all(dir.join(f).parent().unwrap()).unwrap();
            std::fs::write(dir.join(f), b"x").unwrap();
        }
        dir
    }

    /// What is found, as "path < the part below the output folder".
    fn look(dir: &Path, inputs: &[&str], recurse: bool, out: &str) -> (Vec<String>, Found) {
        let full = |i: &&str| match i.strip_prefix('@') {
            Some(list) => format!("@{}", dir.join(list).display()).into(),
            None => dir.join(i).into_os_string(),
        };
        let found = find(&inputs.iter().map(full).collect::<Vec<_>>(), recurse, &dir.join(out), &AtomicI32::new(0), &mut |_| {});
        let text = |p: &Path| p.to_string_lossy().replace('\\', "/");
        let short = |p: &Picture| format!("{} < {}", text(p.path.strip_prefix(dir).unwrap()), text(&p.under));
        (found.pictures.iter().map(|p| short(p).trim_end_matches(" < ").to_string()).collect(), found)
    }

    /// (`IMG_009b` comes before `img_9` since P6-F22, as Explorer has it.)
    #[test]
    fn numbers_go_by_their_value() {
        let names = ["9.jpg", "10.jpg", "a.jpg", "b.jpg", "IMG.jpg", "IMG_1.jpg", "IMG_009b.jpg", "img_9.jpg", "IMG_10.jpg"];
        let dir = scratch("order", &names);
        assert_eq!(look(&dir, &["."], false, "o").0, names);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn stars_and_question_marks() {
        let like = |pattern: &str, name: &str| matches(&folded(pattern), name);
        for (p, yes, no) in [
            ("*.jpg", "a.jpg", "a.jpeg"),
            ("IMG_??.jpg", "IMG_12.jpg", "IMG_123.jpg"),
            ("*a*b*", "xxaxxbxb", "xxbxxa"),
            ("*", "", "\0never"),
            ("a*c.png", "abc.c.png", "abc.d.png"),
        ] {
            assert!(like(p, yes), "{p} {yes}");
            assert!(p == "*" || !like(p, no), "{p} {no}");
        }
        assert_eq!(like("*.JPG", "a.jpg"), cfg!(any(windows, target_os = "macos")));
    }

    #[test]
    fn folders_patterns_and_lists() {
        let dir = scratch(
            "all",
            &[
                "in/IMG_10.jpg", "in/IMG_9.JPG", "in/IMG_9.xmp", "in/._IMG_9.jpg", "in/notes.txt", "in/.jpg", "in/2/b.png",
                "in/10/c.tif", "in/2/out/old.png", "odd.name",
            ],
        );
        assert_eq!(look(&dir, &["in"], false, "o").0, ["in/IMG_9.JPG", "in/IMG_10.jpg"]);
        let all = ["in/IMG_9.JPG", "in/IMG_10.jpg", "in/2/b.png < 2", "in/10/c.tif < 10"];
        assert_eq!(look(&dir, &["in"], true, "in/2/out").0, all, "what was saved before isn't a source");
        assert_eq!(look(&dir, &["in/2/out"], true, "in/2/out").0, ["in/2/out/old.png"], "but one can ask for it");
        // Given twice, converted once; a file's name is the user's own affair.
        assert_eq!(look(&dir, &["odd.name", "in/IMG_10.jpg", "in", "in/../in"], false, "o").0, ["odd.name", "in/IMG_10.jpg", "in/IMG_9.JPG"]);
        assert_eq!(look(&dir, &["in/IMG*.*"], false, "o").0, ["in/IMG_9.JPG", "in/IMG_10.jpg"]);
        assert_eq!(look(&dir, &["in/*/*.png"], false, "o").0, ["in/2/b.png"]);
        assert_eq!(look(&dir, &["i*/*.png"], true, "o").0, ["in/2/b.png < in/2", "in/2/out/old.png < in/2/out"]);
        let (none, found) = look(&dir, &["in/*.webp"], true, "o");
        assert_eq!((none.len(), found.failed.len()), (0, 1), "{found:?}");
        // One that isn't there is told by the opening of it.
        assert_eq!(look(&dir, &["gone.jpg"], false, "o").0, ["gone.jpg"]);

        let lines = format!("{0}/in/2/b.png\r\n\r\n{0}/in/IMG*\n", dir.display());
        let wide: Vec<u8> = [0xFEFF].into_iter().chain(lines.encode_utf16()).flat_map(u16::to_le_bytes).collect();
        for list in [lines.as_bytes(), &[b"\xEF\xBB\xBF", lines.as_bytes()].concat(), &wide] {
            std::fs::write(dir.join("list.txt"), list).unwrap();
            assert_eq!(look(&dir, &["@list.txt"], false, "o").0, ["in/2/b.png", "in/IMG_9.JPG", "in/IMG_10.jpg"]);
        }
        let (_, found) = look(&dir, &["@no list"], false, "o");
        assert_eq!(found.failed.len(), 1);
        assert!(found.failed[0].1.starts_with("The list can't be read: ") && !found.failed[0].1.contains("os error"), "{found:?}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// `in/loop` leads back to `in`: told, not entered, unless given by name.
    #[test]
    fn a_link_to_a_folder_is_not_entered() {
        let dir = scratch("links", &["in/a.jpg", "in/sub/b.jpg"]);
        #[cfg(windows)]
        {
            let mut link = std::process::Command::new("cmd");
            link.args(["/c", "mklink", "/J"]).arg(dir.join("in").join("loop")).arg(dir.join("in"));
            std::os::windows::process::CommandExt::creation_flags(&mut link, 0x0800_0000); // CREATE_NO_WINDOW
            assert!(link.output().unwrap().status.success());
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.join("in"), dir.join("in/loop")).unwrap();
        let (names, found) = look(&dir, &["in"], true, "o");
        assert_eq!(names, ["in/a.jpg", "in/sub/b.jpg < sub"]);
        assert_eq!(found.left_out, [(dir.join("in").join("loop"), Left::LinkToFolder)]);
        assert_eq!(look(&dir, &["in/loop"], false, "o").0, ["in/loop/a.jpg"]);
        assert_eq!(look(&dir, &["in", "in/loop"], false, "o").0, ["in/a.jpg"], "the same picture");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Deeper than a walk that calls itself could go, and on Windows a folder that
    /// is told as left out.
    #[test]
    fn deep_folders_and_names_that_end_in_a_dot() {
        let dir = scratch("deep", &["in/z/z.jpg"]);
        let deep = if cfg!(target_os = "macos") { 400 } else { 600 }; // (A path there has 1,024 bytes at most.)
        let mut at = dir.join("in");
        for _ in 0..deep {
            at.push("d");
            std::fs::create_dir(long_path(&at)).unwrap();
        }
        std::fs::write(long_path(&at.join("a.jpg")), b"x").unwrap();
        let found = std::thread::scope(|s| {
            let small = std::thread::Builder::new().stack_size(128 << 10);
            small.spawn_scoped(s, || look(&dir, &["in"], true, "o").1).unwrap().join().unwrap()
        });
        let under: Vec<usize> = found.pictures.iter().map(|p| p.under.components().count()).collect();
        assert_eq!(under, [deep, 1], "in the order of the names");
        // (`remove_dir_all` calls itself.)
        std::fs::remove_file(long_path(&at.join("a.jpg"))).unwrap();
        for _ in 0..deep {
            std::fs::remove_dir(long_path(&at)).unwrap();
            at.pop();
        }
        #[cfg(windows)]
        {
            let odd = |name: &str| PathBuf::from(format!(r"\\?\{}\in\{name}", dir.display()));
            for name in ["z.", "y "] {
                std::fs::create_dir(odd(name)).unwrap();
                std::fs::write(odd(name).join("b.jpg"), b"x").unwrap();
            }
            let (names, found) = look(&dir, &["in"], true, "o");
            assert_eq!(names, ["in/z/z.jpg < z"]);
            let left = ["y ", "z."].map(|name| (dir.join("in").join(name), Left::OddName));
            assert_eq!(found.left_out, left);
            assert_eq!(look(&dir, &["in/z*/*.jpg"], false, "o").0, ["in/z/z.jpg"]);
            for name in ["z.", "y "] {
                std::fs::remove_file(odd(name).join("b.jpg")).unwrap();
                std::fs::remove_dir(odd(name)).unwrap();
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn links_to_files_and_odd_names() {
        use std::os::unix::ffi::OsStringExt;
        let dir = scratch("unix", &["in/a.jpg", "in/.hidden.jpg"]);
        std::os::unix::fs::symlink(dir.join("in/a.jpg"), dir.join("in/b.jpg")).unwrap();
        std::os::unix::fs::symlink(dir.join("nothing"), dir.join("in/c.jpg")).unwrap();
        let mut want = vec!["in/a.jpg", "in/b.jpg", "in/c.jpg"];
        // (A Mac's file system takes no name that isn't UTF-8.)
        let odd = dir.join("in").join(OsString::from_vec(b"d\xFF.jpg".to_vec()));
        if std::fs::write(&odd, b"x").is_ok() {
            want.push("in/d\u{FFFD}.jpg");
            assert!(look(&dir, &["in"], false, "o").1.pictures.iter().any(|p| p.path == odd));
        }
        assert_eq!(look(&dir, &["in"], false, "o").0, want);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Names that look alike as text are files of their own; one that is given
    /// by another name of it isn't.
    #[test]
    fn alike_but_not_the_same() {
        let dir = scratch("alike", &["in/k.jpg", "in/\u{212A}.jpg"]);
        #[allow(unused_mut)] // (macOS has none to add.)
        let mut names: Vec<OsString> = Vec::new();
        #[cfg(windows)]
        names.extend([0xD800, 0xD801].map(|c| std::os::windows::ffi::OsStringExt::from_wide(&[b'a'.into(), c, b'.'.into(), b'j'.into(), b'p'.into(), b'g'.into()])));
        #[cfg(target_os = "linux")]
        names.extend([0xE4, 0xF6, 0xFC].map(|c| std::os::unix::ffi::OsStringExt::from_vec(vec![b'B', b'_', c, b'.', b'j', b'p', b'g'])));
        #[cfg(target_os = "linux")]
        names.extend(["A.JPG", "A.jpg"].map(OsString::from));
        for name in &names {
            std::fs::write(dir.join("in").join(name), b"x").unwrap();
        }
        // (The folder twice, too.)
        let found = look(&dir, &["in", "in", "in/k.jpg"], false, "o").1.pictures;
        // (A Mac's file system takes the Kelvin sign for a K, and a K for a k.)
        let kelvin = std::fs::read_dir(dir.join("in")).unwrap().count() - names.len() - 1;
        assert_eq!(found.len(), names.len() + 1 + kelvin, "{found:?}");
        assert!(names.iter().all(|n| found.iter().any(|p| p.path.file_name() == Some(n))));
        let other = look(&dir, &["in/k.jpg", "in/K.jpg", "in"], false, "o").1.pictures;
        let more = kelvin + if std::fs::exists(dir.join("in/K.jpg")).unwrap() { 1 } else { 2 };
        assert_eq!(other.len(), names.len() + more, "{other:?}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The marks as the system sets them; and one that `attrib` can set.
    #[test]
    #[cfg(windows)]
    fn what_is_online_only_is_left_out() {
        assert!(!online_attributes(0x20) && !online_attributes(0x8_0020), "a plain file, and one kept on this PC");
        assert!(online_attributes(0x1620) && online_attributes(0x40_0020) && online_attributes(0x4_0000));
        let dir = scratch("cloud", &["in/a.jpg", "in/b.jpg", "in/c.jpg"]);
        for (mark, file) in [("+O", "b.jpg"), ("+H", "c.jpg")] {
            let mut attrib = std::process::Command::new("attrib");
            std::os::windows::process::CommandExt::creation_flags(&mut attrib, 0x0800_0000); // CREATE_NO_WINDOW
            assert!(attrib.arg(mark).arg(dir.join("in").join(file)).status().unwrap().success());
        }
        let (names, found) = look(&dir, &["in"], false, "o");
        assert_eq!(names, ["in/a.jpg"]);
        assert_eq!(found.left_out, [(dir.join("in").join("b.jpg"), Left::OnlineOnly)]);
        assert_eq!(look(&dir, &["in/*.jpg"], false, "o").0, ["in/a.jpg"]);
        assert_eq!(look(&dir, &["in/b.jpg"], false, "o").0, ["in/b.jpg"], "asked for by name");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
