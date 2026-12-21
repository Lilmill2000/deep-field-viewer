//! The target and its `.part` (PHASE2_DESIGN §4.6, §8.4): check_target,
//! replace and remove in a scratch folder under %TEMP%, the texts against
//! what imaging._check_target and _replace said in the same situations
//! (target.json, from tests/fixtures/make_export.py), and paths::split
//! against ntpath.split.

mod common;

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use common::{Json, Parser};
use dfv_engine::export::target::{check_target, part_path, remove, replace};
use dfv_engine::paths::{long_path, split};

fn load(name: &str) -> Json {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("target").join("fixtures").join("export").join(name);
    let text = fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(r"{} ({e}): run .venv\Scripts\python.exe native\dfv_engine\tests\fixtures\make_export.py", path.display())
    });
    Parser::parse(&text)
}

fn list(j: &Json) -> &[Json] {
    match j {
        Json::List(v) => v,
        other => panic!("not a list: {other:?}"),
    }
}

/// A scratch folder under %TEMP%, removed (read-only flags cleared) when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("dfv-export-target-{tag}-{}", std::process::id()));
        if dir.exists() {
            Scratch(dir.clone()).clean();
        }
        fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }
    fn p(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
    /// The text with this folder written `<dir>`, as make_export.py writes it.
    fn scrub(&self, text: &str) -> String {
        text.replace(&*self.0.to_string_lossy(), "<dir>")
    }
    fn clean(&self) {
        fn walk(p: &Path) {
            if let Ok(entries) = fs::read_dir(p) {
                for e in entries.flatten() {
                    let path = e.path();
                    if path.is_dir() {
                        walk(&path);
                    } else if let Ok(m) = fs::metadata(&path) {
                        let mut perm = m.permissions();
                        #[allow(clippy::permissions_set_readonly_false)]
                        perm.set_readonly(false);
                        let _ = fs::set_permissions(&path, perm);
                    }
                }
            }
        }
        let long = long_path(&self.0);
        walk(&long);
        let _ = fs::remove_dir_all(&long);
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        self.clean();
    }
}

fn put(path: &Path, data: &[u8]) {
    File::create(long_path(path)).unwrap().write_all(data).unwrap();
}

fn set_read_only(path: &Path, on: bool) {
    let mut perm = fs::metadata(path).unwrap().permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    perm.set_readonly(on);
    fs::set_permissions(path, perm).unwrap();
}

/// `attrib <flag> <path>` (+h / -h).
fn attrib(flag: &str, path: &Path) {
    let done = std::process::Command::new("attrib").arg(flag).arg(path).status().unwrap();
    assert!(done.success(), "attrib {flag} {}", path.display());
}

/// Opened as Python's `open(path, "rb")` opens it: sharing read and write, not delete.
fn hold(path: &Path) -> File {
    OpenOptions::new().read(true).share_mode(3).open(path).unwrap()
}

fn said(r: Result<(), dfv_engine::Error>, scratch: &Scratch) -> Option<String> {
    r.err().map(|e| scratch.scrub(&e.reason))
}

#[test]
fn target_texts_like_python() {
    let j = load("target.json");
    let want = j.at("cases");
    let w = |k: &str| want.at(k).str().map(str::to_string);
    let flag = |k: &str| matches!(want.at(k), Json::Bool(true));
    let t = Scratch::new("texts");

    // A folder by that name, and a folder that isn't there.
    fs::create_dir(t.p("a folder.png")).unwrap();
    assert_eq!(said(check_target(&t.p("a folder.png"), None), &t), w("folder"));
    assert_eq!(said(check_target(&t.p("no such folder").join("a.png"), None), &t), w("missing"));
    assert!(w("folder").is_some() && w("missing").is_some());

    // Read-only: refused up front; and replace onto it removes the part.
    put(&t.p("ro.png"), b"old");
    set_read_only(&t.p("ro.png"), true);
    assert_eq!(said(check_target(&t.p("ro.png"), None), &t), w("read_only"));
    put(&t.p("ro.png.part"), b"new");
    assert_eq!(said(replace(&t.p("ro.png.part"), &t.p("ro.png")), &t), w("replace_read_only"));
    assert_eq!(t.p("ro.png.part").exists(), flag("replace_read_only_part_left"));
    assert!(!t.p("ro.png.part").exists());
    assert_eq!(fs::read(t.p("ro.png")).unwrap(), b"old");
    set_read_only(&t.p("ro.png"), false);

    // Held open by another program: refused up front, no .part left; and
    // held after the check (os.replace = stuck): refused, the part removed,
    // the old file intact.
    put(&t.p("held.jpg"), b"old");
    {
        let _viewer = hold(&t.p("held.jpg"));
        assert_eq!(said(check_target(&t.p("held.jpg"), None), &t), w("held"));
        assert_eq!(t.p("held.jpg.part").exists(), flag("held_part_left"));
        assert!(!t.p("held.jpg.part").exists());
        put(&t.p("held.jpg.part"), b"new");
        assert_eq!(said(replace(&t.p("held.jpg.part"), &t.p("held.jpg")), &t), w("replace_held"));
        assert_eq!(t.p("held.jpg.part").exists(), flag("replace_held_part_left"));
        assert!(!t.p("held.jpg.part").exists());
    }
    assert!(flag("replace_held_old_kept"));
    assert_eq!(fs::read(t.p("held.jpg")).unwrap(), b"old");
    // Closed: replaced as usual.
    assert!(check_target(&t.p("held.jpg"), None).is_ok());
    put(&t.p("held.jpg.part"), b"new");
    replace(&t.p("held.jpg.part"), &t.p("held.jpg")).unwrap();
    assert_eq!(fs::read(t.p("held.jpg")).unwrap(), b"new");
    assert!(!t.p("held.jpg.part").exists());

    // The file being read from (the streaming road).
    put(&t.p("own.jpg"), b"old");
    put(&t.p("other.jpg"), b"old");
    assert_eq!(said(check_target(&t.p("own.jpg"), Some(&t.p("own.jpg"))), &t), w("reading"));
    assert_eq!(said(check_target(&t.p("own.jpg"), Some(&t.p("other.jpg"))), &t), w("reading_other"));
    // Also when it is named another way.
    let other_way = t.0.join(".").join("own.jpg");
    assert_eq!(said(check_target(&t.p("own.jpg"), Some(&other_way)), &t), w("reading"));
    assert!(w("reading").is_some());

    // The .part can't be made: a folder has its name.
    fs::create_dir(t.p("blocked.png.part")).unwrap();
    assert_eq!(said(check_target(&t.p("blocked.png"), None), &t), w("part_is_folder"));
    assert!(w("part_is_folder").is_some_and(|s| s.contains("(Permission denied)")));

    // Fine; a stale .part from a crash long ago is written over.
    assert_eq!(said(check_target(&t.p("fine.png"), None), &t), w("fine"));
    assert!(!t.p("fine.png").exists() && !t.p("fine.png.part").exists());
    put(&t.p("stale.png.part"), b"junk");
    assert_eq!(said(check_target(&t.p("stale.png"), None), &t), w("stale_part"));
    assert_eq!(t.p("stale.png.part").exists(), flag("stale_part_left"));
    put(&t.p("stale.png.part"), b"picture");
    replace(&t.p("stale.png.part"), &t.p("stale.png")).unwrap();
    assert_eq!(fs::read(t.p("stale.png")).unwrap(), b"picture");
    assert!(!t.p("stale.png.part").exists());
    // A hidden stale .part: CREATE_ALWAYS is refused, as Python's open(part, "wb") is.
    put(&t.p("hidden.png.part"), b"junk");
    attrib("+h", &t.p("hidden.png.part"));
    assert_eq!(said(check_target(&t.p("hidden.png"), None), &t), w("hidden_part"));
    assert!(w("hidden_part").is_some_and(|s| s.contains("(Permission denied)")));
    assert_eq!(t.p("hidden.png.part").exists(), flag("hidden_part_left"));
    assert_eq!(fs::read(t.p("hidden.png.part")).unwrap(), b"junk");
    attrib("-h", &t.p("hidden.png.part"));

    // Long names (the \\?\ prefix).
    let long = t.p(&format!("{}.tif", "n".repeat(230)));
    assert_eq!(said(check_target(&long, None), &t), w("long"));
    put(&part_path(&long), b"long");
    replace(&part_path(&long), &long).unwrap();
    assert_eq!(fs::read(long_path(&long)).unwrap(), b"long");
    assert!(!long_path(&part_path(&long)).exists());
    assert_eq!(said(check_target(&t.p(&"missing".repeat(30)).join("a.tif"), None), &t), w("long_missing"));
}

#[test]
fn remove_retries_and_missing_is_fine() {
    let t = Scratch::new("remove");
    remove(&t.p("not there.part"));
    put(&t.p("a.part"), b"x");
    remove(&t.p("a.part"));
    assert!(!t.p("a.part").exists());
    // Held without delete sharing: removed once it is let go (within the 2 s of tries).
    put(&t.p("b.part"), b"x");
    let held = hold(&t.p("b.part"));
    let path = t.p("b.part");
    let worker = std::thread::spawn(move || {
        let start = std::time::Instant::now();
        remove(&path);
        start.elapsed()
    });
    std::thread::sleep(std::time::Duration::from_millis(350));
    drop(held);
    let took = worker.join().unwrap();
    assert!(!t.p("b.part").exists());
    assert!(took.as_millis() >= 300, "{took:?}");
}

#[test]
fn split_like_ntpath() {
    let j = load("target.json");
    for case in list(j.at("split")) {
        let c = list(case);
        let p = c[0].str().unwrap();
        let (head, tail) = split(Path::new(p));
        assert_eq!(head.to_string_lossy(), c[1].str().unwrap(), "split({p:?}) head");
        assert_eq!(tail.to_string_lossy(), c[2].str().unwrap(), "split({p:?}) tail");
    }
}
