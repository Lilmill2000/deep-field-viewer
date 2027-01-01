//! The names many pictures are saved under (PHASE6_DESIGN 6.5).
//!
//! `IMG_1.jpg` becomes `IMG_1.png`. Two that would get the same name
//! (`IMG_1.jpg` and `IMG_1.tif`; `a.jpg` and `A.jpg` of two folders) don't:
//! the first keeps it, the others are numbered, `IMG_1-2.png`. Which is which
//! doesn't depend on what an earlier run saved, so a second one with `skip`
//! leaves out just what is there. Capitals never tell two names apart: the
//! files may go to another system.
//!
//! These names are a plan. What a name leads to is the file system's to say
//! (capitals, short names, the forms of an accent), and another program may be
//! faster. So a finished picture is put in place where there is nothing yet
//! (`put`), and what is there otherwise is looked at as a file, not as a name:
//! `skip` leaves it, by default the picture gets the next number, and `replace`
//! puts it over a file that is nobody's. No picture is ever saved over another
//! one of this run, nor over one of the pictures to read but itself, and that
//! with `replace` alone.
//!
//! A picture whose pages become files has a name for each of them (`page`), and
//! its own is nobody's then: whether a file of that is there says nothing.

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

use dfv_engine::export::target;
use dfv_engine::paths::long_path;
use dfv_engine::Error;

use crate::batch::IfExists;
use crate::files::{self, FileId};
use crate::find::{Folder, Picture};

/// Where a picture goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
    Save(PathBuf),
    /// A file is there already and stays (`IfExists::Skip`).
    Taken(PathBuf),
}

impl Place {
    pub fn path(&self) -> &Path {
        match self {
            Place::Save(path) | Place::Taken(path) => path,
        }
    }
}

/// A name as names are compared: two that some system takes for one are the
/// same. (Letter by letter, as file systems do it: a word's last sigma is one
/// like the others.)
pub fn fold(name: &OsStr) -> String {
    name.to_string_lossy().chars().flat_map(char::to_uppercase).flat_map(char::to_lowercase).collect()
}

/// The `n`th name of `path`'s picture: `stem.png`, `stem-2.png`... A stem that is
/// too long for that is cut.
pub fn numbered(path: &Path, n: u32, ext: &str) -> OsString {
    ending(path, None, n, ext)
}

/// A page of a file of many, that becomes a file of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Page {
    /// Its number, from 0.
    pub n: u32,
    pub of: u32,
}

/// `numbered`, of page `page`: `stem-001.png`, `stem-001-2.png`... The numbers of
/// all pages are of one length, so that they stand in order in any list.
pub fn ending(path: &Path, page: Option<Page>, n: u32, ext: &str) -> OsString {
    let stem = path.file_stem().unwrap_or_default();
    let mut end = page.map_or(String::new(), |p| format!("-{:01$}", p.n + 1, p.of.to_string().len().max(3)));
    end += &if n > 1 { format!("-{n}{ext}") } else { ext.into() };
    let mut name = match stem.to_str() {
        Some(text) => fitting(text, LONGEST.saturating_sub(end.len())).into(),
        None => stem.to_os_string(),
    };
    name.push(end);
    name
}

/// The longest name: in UTF-16's units on Windows, in bytes elsewhere.
const LONGEST: usize = 255;

/// As much of `text` as is no longer than `most`, in whole characters.
fn fitting(text: &str, most: usize) -> &str {
    let mut long = 0;
    for (at, c) in text.char_indices() {
        long += if cfg!(windows) { c.len_utf16() } else { c.len_utf8() };
        if long > most {
            return &text[..at];
        }
    }
    text
}

/// A folder that is written to: what it holds, the pictures to read among
/// that, and the names given out.
#[derive(Default)]
struct Goal {
    there: HashSet<String>,
    sources: HashSet<String>,
    given: HashSet<String>,
    /// The last number given for a name.
    last: HashMap<String, u32>,
}

/// What is known of a picture's names.
struct Name {
    goal: Folder,
    /// Its own, and the one it gets if that is free, as they are compared.
    own: String,
    plain: String,
    /// Whether these are one, in one folder.
    itself: bool,
}

struct Plan {
    goals: HashMap<Folder, Goal>,
    names: Vec<Name>,
    places: Vec<Place>,
}

/// The names of `pictures` in the folder `out`.
pub struct Names<'a> {
    pictures: &'a [Picture],
    out: &'a Path,
    ext: &'a str,
    if_exists: IfExists,
    plan: Mutex<Plan>,
    /// The number behind each picture's name when its pages become files, once anyone asks.
    stems: OnceLock<Vec<u32>>,
    /// The files that `pictures` are, once anyone asks.
    sources: OnceLock<HashSet<FileId>>,
    /// The files that were saved, and where each is. (Once a file is gone, some
    /// systems give its number to the next one, which may be another program's. None: those
    /// that there was no memory to look at.)
    results: Mutex<HashMap<Option<FileId>, Vec<PathBuf>>>,
    /// Unfinished files that were in the folders before: of a run that was
    /// ended, or of one that is still at work.
    pub unfinished: Vec<PathBuf>,
}

/// What to do about a name that is taken.
#[derive(Debug, PartialEq)]
enum Taken {
    Leave,
    Next,
    Replace,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn is_there(path: &Path) -> bool {
    std::fs::symlink_metadata(long_path(path)).is_ok()
}

impl<'a> Names<'a> {
    /// Give each picture a name, in their order. `ext`: the format's, with its dot.
    pub fn new(pictures: &'a [Picture], out: &'a Path, ext: &'a str, if_exists: IfExists) -> Names<'a> {
        // The real folders: where each picture is, and where it goes. (One that isn't
        // there yet: as names are compared, `New` and `new` may become one.)
        let mut known: HashMap<PathBuf, Folder> = HashMap::new();
        let mut real = |dir: PathBuf| {
            let find = |dir: &PathBuf| Folder::of(dir).unwrap_or_else(|| Folder::Path(fold(dir.as_os_str()).into()));
            known.entry(dir).or_insert_with_key(find).clone()
        };
        let mut plan = Plan { goals: HashMap::new(), names: Vec::new(), places: Vec::new() };
        let (mut homes, mut unfinished) = (Vec::new(), Vec::new());
        for p in pictures {
            let (home, goal) = (real(p.path.parent().unwrap_or(Path::new("")).into()), real(out.join(&p.under)));
            let (own, plain) = (fold(p.path.file_name().unwrap_or_default()), fold(&numbered(&p.path, 1, ext)));
            plan.goals.entry(goal.clone()).or_insert_with(|| {
                let folder = out.join(&p.under);
                let names = std::fs::read_dir(long_path(&folder)).into_iter().flatten().flatten().map(|e| e.file_name());
                let note = |name: &OsString| if target::is_part(name) { unfinished.push(folder.join(name)) };
                Goal { there: names.inspect(note).map(|name| fold(&name)).collect(), ..Goal::default() }
            });
            plan.names.push(Name { itself: home == goal && own == plain, goal, own, plain });
            homes.push(home);
        }
        for (home, name) in homes.iter().zip(&plan.names) {
            if let Some(goal) = plan.goals.get_mut(home) {
                goal.sources.insert(name.own.clone());
            }
        }
        let (plan, stems, sources, results) = (Mutex::new(plan), OnceLock::new(), OnceLock::new(), Mutex::default());
        let names = Names { pictures, out, ext, if_exists, plan, stems, sources, results, unfinished };
        names.give_out();
        names
    }

    fn give_out(&self) {
        let plan = &mut *lock(&self.plan);
        let mut places: Vec<Option<Place>> = vec![None; self.pictures.len()];
        // First the pictures whose new name is their own (`a.png` saved as PNG in
        // its own folder), then the first of each name, then the others.
        for round in 0..3 {
            for (i, name) in plan.names.iter().enumerate() {
                if places[i].is_some() {
                    continue;
                }
                let goal = plan.goals.get_mut(&name.goal).expect("there for each picture");
                let plain = self.path(i, 1);
                if self.if_exists == IfExists::Skip && goal.sources.contains(&name.plain) && is_there(&plain) {
                    places[i] = Some(Place::Taken(plain));
                    continue;
                }
                let path = if round == 2 {
                    self.next_free(i, name, goal)
                } else if (round == 0 && !name.itself) || !self.free(goal, name, &name.plain) {
                    continue;
                } else {
                    goal.given.insert(name.plain.clone());
                    plain
                };
                let there = self.if_exists == IfExists::Skip
                    && goal.there.contains(&fold(path.file_name().unwrap_or_default()))
                    && is_there(&path);
                places[i] = Some(if there { Place::Taken(path) } else { Place::Save(path) });
            }
        }
        plan.places = places.into_iter().map(|p| p.expect("round 2 leaves none")).collect();
    }

    /// Where picture `i` goes with its `n`th name.
    fn path(&self, i: usize, n: u32) -> PathBuf {
        let p = &self.pictures[i];
        self.out.join(&p.under).join(numbered(&p.path, n, self.ext))
    }

    /// Whether the name `key` is free for the picture of `name`.
    fn free(&self, goal: &Goal, name: &Name, key: &str) -> bool {
        let kept = match self.if_exists {
            IfExists::Skip => false,
            IfExists::Rename => goal.there.contains(key),
            IfExists::Replace => goal.sources.contains(key) && !(name.itself && key == name.plain),
        };
        !kept && !goal.given.contains(key)
    }

    /// The next free number, given to picture `i`.
    fn next_free(&self, i: usize, name: &Name, goal: &mut Goal) -> PathBuf {
        let mut n = goal.last.get(&name.plain).copied().unwrap_or(1);
        loop {
            n += 1;
            let path = self.path(i, n);
            let key = fold(path.file_name().unwrap_or_default());
            if self.free(goal, name, &key) {
                goal.last.insert(name.plain.clone(), n);
                goal.given.insert(key);
                return path;
            }
        }
    }

    /// Where picture `i` goes, as things stand.
    pub fn place(&self, i: usize) -> Place {
        lock(&self.plan).places[i].clone()
    }

    /// Another number for picture `i`: its name is taken after all.
    fn renumber(&self, i: usize) {
        let plan = &mut *lock(&self.plan);
        let name = &plan.names[i];
        let goal = plan.goals.get_mut(&name.goal).expect("there for each picture");
        plan.places[i] = Place::Save(self.next_free(i, name, goal));
    }

    /// The number behind picture `i`'s name in those of its pages: 1, but where another
    /// one of this run has that name. What is in the folder doesn't count.
    fn stem(&self, i: usize) -> u32 {
        let stems = self.stems.get_or_init(|| {
            let plan = lock(&self.plan);
            let mut given = HashSet::new();
            let mut stems: Vec<u32> = plan.names.iter().map(|name| given.insert((&name.goal, name.plain.clone())) as u32).collect();
            let mut last = HashMap::new();
            for (i, name) in plan.names.iter().enumerate().filter(|(i, _)| stems[*i] == 0).collect::<Vec<_>>() {
                let n = last.entry((&name.goal, &name.plain)).or_insert(1);
                while stems[i] == 0 {
                    *n += 1;
                    if given.insert((&name.goal, fold(&numbered(&self.pictures[i].path, *n, self.ext)))) {
                        stems[i] = *n;
                    }
                }
            }
            stems
        });
        stems[i]
    }

    /// Where page `page` of picture `i` goes, its `n`th name. One that is another
    /// picture's by the plan is left to that; two pages may still want the same
    /// (`a.tif`'s first, `a-001.tif` having a second...), and `put` sees to it.
    pub fn page(&self, i: usize, page: Page, n: u32) -> PathBuf {
        let of = self.path(i, self.stem(i));
        let plan = lock(&self.plan);
        let given = &plan.goals[&plan.names[i].goal].given;
        let names = (1..).map(|n| ending(&of, Some(page), n, self.ext));
        let name = names.filter(|name| !given.contains(&fold(name))).nth(n as usize - 1);
        of.with_file_name(name.expect("there is always another"))
    }

    /// Whether page `page` of picture `i` needn't be converted: a file is there, and stays.
    pub fn page_is_there(&self, i: usize, page: Page) -> bool {
        let to = self.page(i, page, 1);
        self.if_exists == IfExists::Skip && is_there(&to) && self.taken(i, &to, true).is_ok_and(|t| t == Taken::Leave)
    }

    /// What to do about the file that is at `to`, where picture `i` should go, or a page of it.
    /// Err: there is no memory to look whose it is. (One that couldn't be looked at was taken for
    /// a stranger's and replaced, though it may be a picture still to be converted: P6-N3i.)
    fn taken(&self, i: usize, to: &Path, page: bool) -> Result<Taken, Error> {
        if self.if_exists == IfExists::Rename {
            return Ok(Taken::Next);
        }
        let at = files::sure_id(to)?;
        let saved: Vec<PathBuf> = if at.is_some() {
            let results = lock(&self.results);
            [at, None].iter().filter_map(|id| results.get(id)).flatten().cloned().collect()
        } else {
            Vec::new()
        };
        for ours in &saved {
            if files::sure_id(ours)? == at {
                return Ok(Taken::Next);
            }
        }
        Ok(match self.if_exists {
            IfExists::Rename => Taken::Next,
            IfExists::Skip => Taken::Leave,
            IfExists::Replace => {
                let sources = match self.sources.get() {
                    Some(sources) => sources,
                    None => {
                        let all: Result<_, Error> = self.pictures.iter().filter_map(|p| files::sure_id(&p.path).transpose()).collect();
                        let all = all?;
                        self.sources.get_or_init(|| all)
                    }
                };
                let others = at.is_some_and(|at| sources.contains(&at)) && (page || files::sure_id(&self.pictures[i].path)? != at);
                if others { Taken::Next } else { Taken::Replace }
            }
        })
    }

    /// Before picture `i` is converted: where it goes, or that it needn't be. An
    /// error if that can't be written over.
    pub fn ready(&self, i: usize) -> Result<Place, Error> {
        loop {
            let place = self.place(i);
            let to = place.path();
            // (By default `put` sees to it.)
            if self.if_exists == IfExists::Rename || !is_there(to) {
                return Ok(place);
            }
            match self.taken(i, to, false)? {
                Taken::Next => self.renumber(i),
                Taken::Leave => return Ok(Place::Taken(to.into())),
                Taken::Replace => return target::check_there(to, None).map(|()| place),
            }
        }
    }

    /// Put the finished file `part` of picture `i`, or of its page `page`, in its
    /// place, and say which it was: `Taken` if a file is there that stays. (The part
    /// is gone then, as after an error.)
    pub fn put(&self, i: usize, page: Option<Page>, part: &Path) -> Result<Place, Error> {
        // (Known before it is in place, so that no other picture takes it for a
        // stranger's file.)
        let look = |path: &Path| if self.if_exists == IfExists::Rename { Ok(None) } else { files::sure_id(path) };
        let id = look(part).inspect_err(|_| _ = files::remove(part))?;
        let mut n = 1;
        loop {
            let place = page.map_or_else(|| self.place(i), |page| Place::Save(self.page(i, page, n)));
            let to = place.path();
            self.saved(Ok(id), to);
            if target::put_new(part, to)? {
                self.saved(look(to), to);
                return Ok(place);
            }
            // (One at a time: the file looked at must still be that when it is replaced.)
            static ONE: Mutex<()> = Mutex::new(());
            let _one = lock(&ONE);
            match self.taken(i, to, page.is_some()).inspect_err(|_| _ = files::remove(part))? {
                Taken::Next if page.is_some() => n += 1,
                Taken::Next => self.renumber(i),
                Taken::Leave => {
                    let _ = files::remove(part);
                    return Ok(Place::Taken(to.into()));
                }
                Taken::Replace => {
                    target::replace(part, to)?;
                    self.saved(look(to), to);
                    return Ok(place);
                }
            }
        }
    }

    /// The file `id` of this run is at `path`, or will be. (Asked for twice, as some
    /// disks give a file another number with another name. Err: it is saved, but there was no
    /// memory to look at it there, and `taken` looks again.)
    fn saved(&self, id: Result<Option<FileId>, Error>, path: &Path) {
        if let Some(id) = id.map_or(Some(None), |id| id.map(Some)) {
            let mut results = lock(&self.results);
            let paths = results.entry(id).or_default();
            if !paths.iter().any(|p| p == path) {
                paths.push(path.into());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn told(place: &Place, out: &Path) -> String {
        let text = place.path().strip_prefix(out).unwrap().to_string_lossy().replace('\\', "/");
        if matches!(place, Place::Taken(_)) { format!("({text})") } else { text }
    }

    /// The places of `paths` (`folder/name`, `folder` the part below) in the
    /// scratch folder's `out`, as text below that.
    fn put(dir: &Path, out: &str, paths: &[(&str, &str)], how: IfExists) -> Vec<String> {
        let pictures: Vec<Picture> =
            paths.iter().map(|(under, path)| Picture { path: dir.join(path), under: under.into(), bytes: 1 }).collect();
        let out = dir.join(out);
        let names = Names::new(&pictures, &out, ".png", how);
        (0..pictures.len()).map(|i| told(&names.place(i), &out)).collect()
    }

    #[test]
    fn names_of_many() {
        let dir = std::env::temp_dir().join(format!("dfv-app-names-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for d in ["in/sub", "out/sub"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        for f in ["in/a.jpg", "in/a.png", "in/a.tif", "in/b.jpg", "in/sub/a.jpg", "in/A-2.webp"] {
            std::fs::write(dir.join(f), b"x").unwrap();
        }
        use IfExists::{Rename, Replace, Skip};
        let some = [("", "in/a.jpg"), ("", "in/a.png"), ("", "in/a.tif"), ("", "in/A-2.webp"), ("", "in/sub/a.jpg"), ("sub", "in/sub/a.jpg")];
        // An empty folder, or none: the same whatever is asked for.
        for (out, how) in [("out", Rename), ("out", Replace), ("out", Skip), ("new", Rename), ("new", Skip)] {
            assert_eq!(put(&dir, out, &some, how), ["a.png", "a-3.png", "a-4.png", "A-2.png", "a-5.png", "sub/a.png"], "{out} {how:?}");
        }
        // What is there already.
        for f in ["out/A.PNG", "out/a-3.png", "out/other.png"] {
            std::fs::write(dir.join(f), b"x").unwrap();
        }
        assert_eq!(put(&dir, "out", &some[..3], Rename), ["a-2.png", "a-4.png", "a-5.png"]);
        assert_eq!(put(&dir, "out", &some[..3], Replace), ["a.png", "a-2.png", "a-3.png"]);
        let there = if is_there(&dir.join("out/a.png")) { "(a.png)" } else { "a.png" }; // (whether capitals count)
        assert_eq!(put(&dir, "out", &some[..3], Skip), [there, "a-2.png", "(a-3.png)"]);
        // Into the pictures' own folder.
        let beside = [("", "in/a.jpg"), ("", "in/a.png"), ("", "in/a.tif"), ("", "in/b.jpg")];
        assert_eq!(put(&dir, "in", &beside, Rename), ["a-2.png", "a-3.png", "a-4.png", "b.png"]);
        assert_eq!(put(&dir, "in", &beside, Replace), ["a-2.png", "a.png", "a-3.png", "b.png"], "a.png only over itself");
        assert_eq!(put(&dir, "in", &beside, Skip), ["(a.png)", "(a.png)", "(a.png)", "b.png"]);
        // Two folders that Windows will make one.
        let two = [("New", "in/a.jpg"), ("new", "in/sub/a.jpg")];
        assert_eq!(put(&dir, "out", &two, Rename), ["New/a.png", "new/a-2.png"]);
        // Without a.png among them it is a file like any other.
        assert_eq!(put(&dir, "in", &beside[..1], Replace), ["a.png"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// What is there when the finished file comes, whatever the plan said.
    #[test]
    fn put_in_place() {
        use IfExists::{Rename, Replace, Skip};
        let dir = std::env::temp_dir().join(format!("dfv-app-put-{}", std::process::id()));
        for how in [Rename, Skip, Replace] {
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("out")).unwrap();
            for f in ["a.tif", "b.tif", "c.tif", "d.png"] {
                std::fs::write(dir.join(f), f).unwrap();
            }
            let pictures: Vec<Picture> =
                ["a.tif", "b.tif", "c.tif", "d.png"].iter().map(|f| Picture { path: dir.join(f), under: "".into(), bytes: 1 }).collect();
            let out = dir.join("out");
            let names = Names::new(&pictures, &out, ".png", how);
            let put = |i: usize, names: &Names| {
                let part = target::part_path(&out.join("x"));
                std::fs::write(&part, format!("new {i}")).unwrap();
                let place = names.put(i, None, &part).unwrap();
                assert!(!part.exists());
                told(&place, &out)
            };
            assert_eq!(told(&names.ready(1).unwrap(), &out), "b.png");
            // Another program's file, and one more name of a picture to read.
            std::fs::write(out.join("a.png"), "theirs").unwrap();
            std::fs::hard_link(dir.join("d.png"), out.join("c.png")).unwrap();
            let read = |f: &str| std::fs::read_to_string(out.join(f)).unwrap();
            assert_eq!(put(1, &names), "b.png");
            match how {
                Rename => {
                    assert_eq!([put(0, &names), put(2, &names)], ["a-2.png", "c-2.png"]);
                    assert_eq!([read("a.png"), read("a-2.png"), read("c.png"), read("c-2.png")], ["theirs", "new 0", "d.png", "new 2"]);
                }
                Skip => {
                    assert_eq!(told(&names.ready(0).unwrap(), &out), "(a.png)");
                    assert_eq!([put(0, &names), put(2, &names)], ["(a.png)", "(c.png)"]);
                    assert_eq!([read("a.png"), read("c.png")], ["theirs", "d.png"]);
                }
                Replace => {
                    assert_eq!(told(&names.ready(0).unwrap(), &out), "a.png");
                    assert_eq!([put(0, &names), put(2, &names)], ["a.png", "c-2.png"]);
                    assert_eq!([read("a.png"), read("c.png"), read("c-2.png")], ["new 0", "d.png", "new 2"]);
                    // Over itself it may go.
                    std::fs::hard_link(dir.join("d.png"), out.join("d.png")).unwrap();
                    assert_eq!(put(3, &names), "d.png");
                }
            }
            // One of this run's own, under a name it doesn't know for one.
            if how != Rename {
                let twice = Names::new(&pictures[..2], &out, ".gif", how);
                assert_eq!(put(0, &twice), "a.gif");
                std::fs::hard_link(out.join("a.gif"), out.join("b.gif")).unwrap();
                assert_eq!(told(&twice.ready(1).unwrap(), &out), "b-2.gif");
                assert_eq!(put(1, &twice), "b-2.gif");
                assert_eq!(read("b.gif"), "new 0");
                // A file with the number of one that is gone is another one.
                let after = Names::new(&pictures[..2], &out, ".ico", how);
                assert_eq!(put(0, &after), "a.ico");
                std::fs::rename(out.join("a.ico"), out.join("b.ico")).unwrap();
                assert_eq!(put(1, &after), if how == Skip { "(b.ico)" } else { "b.ico" });
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Whichever look at a file finds no memory: neither a picture of this run nor one that is
    /// still to be read is replaced, and no part is left.
    #[test]
    fn no_memory_to_look() {
        let dir = std::env::temp_dir().join(format!("dfv-app-look-{}", std::process::id()));
        let out = dir.join("out");
        let (mut told_so, mut saved) = (0, 0);
        for look in 0.. {
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&out).unwrap();
            let files = ["a.tif", "b.tif", "c.tif", "d.png"];
            for f in files {
                std::fs::write(dir.join(f), f).unwrap();
            }
            let pictures: Vec<Picture> = files.iter().map(|f| Picture { path: dir.join(f), under: "".into(), bytes: 1 }).collect();
            let names = Names::new(&pictures, &out, ".png", IfExists::Replace);
            let put = |i: usize| {
                let part = target::part_path(&out.join("x"));
                std::fs::write(&part, format!("new {i}")).unwrap();
                let place = names.put(i, None, &part);
                assert!(!part.exists());
                place.map(|place| told(&place, &out))
            };
            files::tests::no_memory_at(look);
            // a.png is this run's own, under b's name too; c's leads to a picture to be read.
            let a = put(0);
            if a.is_ok() {
                std::fs::hard_link(out.join("a.png"), out.join("b.png")).unwrap();
            }
            std::fs::hard_link(dir.join("d.png"), out.join("c.png")).unwrap();
            let (b, c) = (put(1), put(2));
            if a.is_ok() {
                assert_eq!(std::fs::read_to_string(out.join("b.png")).unwrap(), "new 0", "look {look}");
                assert!(b.as_ref().map_or(true, |to| to == "b-2.png"), "look {look}: {b:?}");
            }
            assert_eq!(std::fs::read_to_string(out.join("c.png")).unwrap(), "d.png", "look {look}");
            assert!(c.as_ref().map_or(true, |to| to == "c-2.png"), "look {look}: {c:?}");
            let refused = [&a, &b, &c].iter().filter(|r| r.is_err()).count();
            if !files::tests::was_refused() {
                assert_eq!(refused, 0);
                break;
            }
            match refused {
                0 => saved += 1,
                1 => told_so += 1,
                _ => panic!("look {look}: {refused} refused"),
            }
        }
        // (Look 0 is none, and three are at what is in its place already.)
        assert!(told_so >= 8 && saved == 4, "{told_so} {saved}");

        // Known by its place alone.
        let pictures = ["a.tif", "b.tif"].map(|f| Picture { path: dir.join(f), under: "".into(), bytes: 1 });
        let names = Names::new(&pictures, &out, ".gif", IfExists::Replace);
        for f in ["a.gif", "x"] {
            std::fs::write(out.join(f), f).unwrap();
        }
        names.saved(Err(Error::memory("")), &out.join("a.gif"));
        std::fs::hard_link(out.join("a.gif"), out.join("b.gif")).unwrap();
        assert_eq!(told(&names.put(1, None, &out.join("x")).unwrap(), &out), "b-2.gif");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn odd_names() {
        // The last sigma, a Kelvin, and what a system may write as two letters.
        assert_eq!(fold("\u{39f}\u{394}\u{39f}\u{3a3}".as_ref()), fold("\u{3bf}\u{3b4}\u{3bf}\u{3c2}".as_ref()));
        assert_eq!(fold("\u{212A}".as_ref()), fold("k".as_ref()));
        for (name, new) in [("scan", "scan.png"), ("a.b.jpg", "a.b.png"), (".jpg", ".jpg.png")] {
            assert_eq!(numbered(Path::new(name), 1, ".png"), new);
        }
        assert_eq!(numbered(Path::new("a.jpg"), 12, ".png"), "a-12.png");
        // Too long with the number, or with the new ending: whole characters go.
        let long = "\u{1F600}".repeat(if cfg!(windows) { 127 } else { 63 });
        let cut = |n: usize| long.chars().take(long.chars().count() - n).collect::<String>();
        assert_eq!(numbered(Path::new(&long), 1, ".png"), (cut(if cfg!(windows) { 2 } else { 1 }) + ".png").as_str());
        assert_eq!(numbered(Path::new(&long), 1000, ".png"), (cut(if cfg!(windows) { 4 } else { 2 }) + "-1000.png").as_str());
        assert_eq!(numbered(Path::new(&("a".repeat(251) + ".jpg")), 1, ".png"), ("a".repeat(251) + ".png").as_str());
    }
}
