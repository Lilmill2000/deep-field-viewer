//! Which keys are written, and that each is given back exactly (src/keys.rs). The registry of
//! this PC is never written to: all that is, is a file of this test's own (`RegLoadAppKey`),
//! which only this process sees, and its keys are handed to `switch` as the user's and
//! everybody's. Where Windows itself is asked, the roots are exchanged for them in this process.
#![cfg(windows)]

#[path = "../src/keys.rs"]
#[allow(dead_code)]
mod keys;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard};

use keys::{before, mode, switch, Mode, Of, World, CLASS, MACHINE, USER, WINDOWS};

#[link(name = "advapi32")]
unsafe extern "system" {
    fn RegLoadAppKeyW(file: *const u16, key: *mut usize, access: u32, options: u32, _: u32) -> u32;
    fn RegOverridePredefKey(root: usize, new: usize) -> u32;
    fn RegCreateKeyExW(key: usize, path: *const u16, _: u32, _: *const u16, _: u32, access: u32, _: *const u8, made: *mut usize, _: *mut u32) -> u32;
    fn RegOpenKeyExW(key: usize, path: *const u16, _: u32, access: u32, made: *mut usize) -> u32;
    fn RegSetValueExW(key: usize, name: *const u16, _: u32, kind: u32, data: *const u8, n: u32) -> u32;
    fn RegQueryValueExW(key: usize, name: *const u16, _: *const u32, kind: *mut u32, data: *mut u8, n: *mut u32) -> u32;
    fn RegDeleteTreeW(key: usize, path: *const u16) -> u32;
    fn RegEnumKeyExW(key: usize, i: u32, name: *mut u16, n: *mut u32, _: *const u32, _: *mut u16, _: *mut u32, _: *mut u8) -> u32;
    fn RegEnumValueW(key: usize, i: u32, name: *mut u16, n: *mut u32, _: *const u32, kind: *mut u32, data: *mut u8, size: *mut u32) -> u32;
    fn RegCloseKey(key: usize) -> u32;
}

const ROOT: usize = 0x8000_0000_u32 as i32 as isize as usize;
const ALL: u32 = 0xF_003F;
const MAKER: &str = "{e357fccd-a995-4576-b01f-234630154e96}";
const PROGRAM_A: &str = "{AAAAAAAA-0000-0000-0000-000000000001}";
const PROGRAM_B: &str = "{BBBBBBBB-0000-0000-0000-000000000002}";

static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// A registry in a file.
struct Hive {
    file: PathBuf,
    key: usize,
    user: usize,
    machine: usize,
    _alone: MutexGuard<'static, ()>,
}

fn key(root: usize, path: &str) -> usize {
    let mut made = 0;
    assert_eq!(unsafe { RegCreateKeyExW(root, wide(path).as_ptr(), 0, null(), 0, ALL, null(), &mut made, null_mut()) }, 0, "{path}");
    made
}

fn set(root: usize, path: &str, name: &str, kind: u32, bytes: &[u8]) {
    let k = key(root, path);
    assert_eq!(unsafe { RegSetValueExW(k, wide(name).as_ptr(), 0, kind, bytes.as_ptr(), bytes.len() as u32) }, 0);
    unsafe { RegCloseKey(k) };
}

fn bytes(text: &str) -> Vec<u8> {
    wide(text).iter().flat_map(|u| u.to_le_bytes()).collect()
}

fn text(root: usize, path: &str, name: &str, value: &str) {
    set(root, path, name, 1, &bytes(value));
}

/// `class` makes the pictures of `name` (`.ext`, or a program).
fn maker(root: usize, name: &str, class: &str) {
    text(root, &format!(r"Software\Classes\{name}\ShellEx\{MAKER}"), "", class);
}

fn remove(root: usize, path: &str) {
    unsafe { RegDeleteTreeW(root, wide(path).as_ptr()) };
}

/// Every key with its values: names, types and bytes.
type Tree = BTreeMap<String, Vec<(String, u32, Vec<u8>)>>;

fn tree(root: usize, path: &str, into: &mut Tree) {
    let mut k = 0;
    assert_eq!(unsafe { RegOpenKeyExW(root, wide(path).as_ptr(), 0, 0x2_0019, &mut k) }, 0, "{path}");
    let (mut values, mut keys) = (Vec::new(), Vec::new());
    loop {
        let (mut name, mut n, mut kind, mut data, mut size) = ([0u16; 300], 300, 0, [0u8; 4096], 4096);
        if unsafe { RegEnumValueW(k, values.len() as u32, name.as_mut_ptr(), &mut n, null(), &mut kind, data.as_mut_ptr(), &mut size) } != 0 {
            break;
        }
        values.push((String::from_utf16_lossy(&name[..n as usize]), kind, data[..size as usize].to_vec()));
    }
    loop {
        let (mut name, mut n) = ([0u16; 300], 300);
        if unsafe { RegEnumKeyExW(k, keys.len() as u32, name.as_mut_ptr(), &mut n, null(), null_mut(), null_mut(), null_mut()) } != 0 {
            break;
        }
        keys.push(String::from_utf16_lossy(&name[..n as usize]));
    }
    unsafe { RegCloseKey(k) };
    values.sort();
    into.insert(path.to_string(), values);
    for name in keys {
        tree(root, &if path.is_empty() { name } else { format!(r"{path}\{name}") }, into);
    }
}

impl Hive {
    fn new() -> Hive {
        static NUMBER: AtomicU32 = AtomicU32::new(0);
        let alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let file = std::env::temp_dir().join(format!("dfv-w15-{}-{}.hive", std::process::id(), NUMBER.fetch_add(1, Ordering::Relaxed)));
        let mut hive = 0;
        assert_eq!(unsafe { RegLoadAppKeyW(wide(&file.to_string_lossy()).as_ptr(), &mut hive, ALL, 0, 0) }, 0);
        let h = Hive { key: hive, user: key(hive, "user"), machine: key(hive, "machine"), file, _alone: alone };
        for root in [h.user, h.machine] {
            unsafe { RegCloseKey(key(root, r"Software\Classes")) };
        }
        h
    }

    /// Windows, as it is asked in this process, sees this registry from now on.
    fn in_place(&self) {
        let classes = key(self.user, r"Software\Classes");
        for (root, new) in [(ROOT, classes), (USER, self.user), (MACHINE, self.machine)] {
            assert_eq!(unsafe { RegOverridePredefKey(root, new) }, 0);
        }
        unsafe { RegCloseKey(classes) };
    }

    /// All but our own records, and what Windows itself writes down when it is asked in a registry
    /// that is new to it.
    fn state(&self) -> Tree {
        let mut all = Tree::new();
        tree(self.key, "", &mut all);
        all.retain(|k, _| !k.contains("DeepFieldViewer") && !k.contains(r"\Software\Microsoft"));
        all
    }

    fn records(&self) -> Vec<String> {
        let mut all = Tree::new();
        tree(self.key, "", &mut all);
        all.into_keys().filter(|k| k.contains(r"DeepFieldViewer.Thumbnails\")).collect()
    }

    /// The value without a name of the key `path`.
    fn get(&self, root: usize, path: &str) -> Option<String> {
        let (mut k, mut kind, mut data, mut size) = (0, 0, [0u16; 300], 600);
        if unsafe { RegOpenKeyExW(root, wide(path).as_ptr(), 0, 0x2_0019, &mut k) } != 0 {
            return None;
        }
        let there = unsafe { RegQueryValueExW(k, null(), null(), &mut kind, data.as_mut_ptr().cast(), &mut size) } == 0;
        unsafe { RegCloseKey(k) };
        there.then(|| String::from_utf16_lossy(&data[..size as usize / 2]).trim_end_matches('\0').to_string())
    }

    /// Who makes the pictures of `ext`, with the user's keys over everybody's: as Windows looks,
    /// which can't be shown two registries of ours in one.
    fn ask(&self, ext: &str, of: Of) -> Option<String> {
        let get = |path: &str| [self.user, self.machine].into_iter().find_map(|r| self.get(r, &format!(r"Software\Classes\{path}")));
        let program = get(ext).filter(|p| !p.is_empty());
        match of {
            Of::Program => program,
            Of::OldMaker => get(&format!(r"{ext}\ShellEx\{{BB2E617C-0920-11d1-9A0B-00C04FC2D6C1}}")),
            Of::Maker => {
                let places = [program.unwrap_or("-".into()), ext.into(), format!(r"SystemFileAssociations\{ext}"), r"SystemFileAssociations\image".into()];
                places.iter().filter_map(|p| get(&format!(r"{p}\ShellEx\{MAKER}"))).find(|c| !c.is_empty())
            }
        }
    }

    fn switch_in(&self, root: usize, mode: Mode) -> Result<keys::Done, u32> {
        let user = (root == self.machine).then_some(self.user);
        let world = World { ask: &|e, of| self.ask(e, of), windows_reads: &|e| e != ".jxl", user };
        switch(root, mode, Path::new(r"C:\Programs\Deep Field Viewer\dfv_thumbs-9.9.9.dll"), &EXTS, &world)
    }

    fn switch(&self, mode: Mode) -> keys::Done {
        self.switch_in(self.user, mode).unwrap()
    }
}

impl Drop for Hive {
    fn drop(&mut self) {
        unsafe {
            for root in [ROOT, USER, MACHINE] {
                RegOverridePredefKey(root, 0);
            }
            for k in [self.user, self.machine, self.key] {
                RegCloseKey(k);
            }
        }
        for end in ["", ".LOG1", ".LOG2"] {
            let _ = std::fs::remove_file(format!("{}{end}", self.file.display()));
        }
    }
}

const EXTS: [&str; 13] = [".jpg", ".jpeg", ".png", ".svg", ".psd", ".exr", ".tga", ".jxl", ".pcx", ".ico", ".old", ".fits", ".hdr"];

/// What a PC has: makers of Windows' and of other programs at every place, keys that
/// are there without one, values of other types.
fn usual() -> Hive {
    let h = Hive::new();
    for ext in [".png", ".jxl"] {
        maker(h.machine, ext, WINDOWS);
    }
    // (Windows' makers of these two stand with the program.)
    for ext in [".jpg", ".jpeg"] {
        text(h.machine, &format!(r"Software\Classes\{ext}"), "", "jpegfile");
    }
    maker(h.machine, "jpegfile", WINDOWS);
    text(h.machine, r"Software\Classes\.ico", "", "icofile");
    maker(h.machine, "icofile", WINDOWS);
    // The user has other programs: one with a value of another type, and more in its key.
    let svg = format!(r"Software\Classes\.svg\ShellEx\{MAKER}");
    set(h.user, &svg, "", 2, &bytes(PROGRAM_A));
    text(h.user, &svg, "Theirs", "stays");
    text(h.user, r"Software\Classes\.exr", "PerceivedType", "image");
    unsafe { RegCloseKey(key(h.user, r"Software\Classes\.tga\ShellEx")) };
    maker(h.user, ".pcx", "");
    text(h.user, r"Software\Classes\.fits\OpenWithProgids", "some.program", "");
    text(h.machine, r"Software\Classes\.old\ShellEx\{BB2E617C-0920-11d1-9A0B-00C04FC2D6C1}", "", PROGRAM_B);
    text(h.user, r"Software\Classes\CLSID\{11111111-0000-0000-0000-000000000000}", "", "another class");
    h
}

const MODES: [Mode; 3] = [Mode::Missing, Mode::All, Mode::Off];

#[test]
fn what_is_taken() {
    let h = usual();
    let missing = h.switch(Mode::Missing);
    assert_eq!(missing.taken, [".psd", ".exr", ".tga", ".jxl", ".pcx", ".fits", ".hdr"]);
    assert!(missing.left.is_empty());
    assert_eq!(h.ask(".png", Of::Maker).as_deref(), Some(WINDOWS));
    let all = h.switch(Mode::All);
    let but_old: Vec<&str> = EXTS.into_iter().filter(|e| *e != ".old").collect();
    assert_eq!((all.taken, all.left), (but_old.iter().map(|e| e.to_string()).collect(), vec![]));
    for ext in but_old {
        assert_eq!(h.ask(ext, Of::Maker).as_deref(), Some(CLASS), "{ext}");
    }
    let class = format!(r"Software\Classes\CLSID\{CLASS}");
    assert_eq!(h.get(h.user, &format!(r"{class}\InprocServer32")).unwrap(), r"C:\Programs\Deep Field Viewer\dfv_thumbs-9.9.9.dll");
    assert_eq!(h.get(h.user, &format!(r"Software\Classes\Wow6432Node\CLSID\{CLASS}\TreatAs")).unwrap(), WINDOWS);
    h.switch(Mode::Off);
    assert!(h.get(h.user, &class).is_none() && h.records().is_empty());
}

/// The DLL asks the one who was there before, also for types that share a program's key, and never itself.
#[test]
fn who_was_there_before() {
    let h = usual();
    h.in_place();
    for modes in [&[Mode::All][..], &[Mode::All, Mode::All], &[Mode::Missing, Mode::All]] {
        modes.iter().for_each(|m| drop(h.switch(*m)));
        let was = [".jpg", ".jpeg", ".png", ".ico", ".jxl"].map(before);
        assert_eq!(was, [(); 5].map(|_| Some(WINDOWS.to_string())));
        assert_eq!((before(".svg").as_deref(), before(".psd"), before(".old"), before(".nothing")), (Some(PROGRAM_A), None, None, None));
    }
    assert_eq!(mode(USER), Some(Mode::All));
    h.switch(Mode::Missing);
    assert_eq!((before(".png"), before(".jxl").as_deref()), (None, Some(WINDOWS)));
    // (A record that names ourselves, however it came there.)
    text(h.user, r"Software\DeepFieldViewer.Thumbnails\.jxl", "Before", &CLASS.to_lowercase());
    assert_eq!(before(".jxl"), None);
}

/// 3 + 9 + 27 + 81 ways: what is there depends on the last switch alone, and after "off" it is what
/// it was at first, to the byte.
#[test]
fn every_order_ends_the_same() {
    let h = usual();
    let first = h.state();
    let direct = MODES.map(|m| {
        h.switch(m);
        let s = h.state();
        h.switch(Mode::Off);
        assert_eq!(h.state(), first);
        s
    });
    assert!(direct[0] != first && direct[1] != direct[0] && direct[2] == first);
    for n in 0..81 {
        let order = [n / 27, n / 9 % 3, n / 3 % 3, n % 3];
        for m in order {
            h.switch(MODES[m]);
            assert_eq!(h.state(), direct[m], "{order:?}");
        }
    }
    h.switch(Mode::Off);
    assert!(h.state() == first && h.records().is_empty());
}

/// Others change what is ours meanwhile: that stays, and all else is given back.
#[test]
fn what_others_changed_is_theirs() {
    type Change = fn(&Hive);
    let changes: [(&str, Change); 9] = [
        ("another maker for a type nobody had", |h| maker(h.user, ".psd", PROGRAM_B)),
        ("another maker for a type another had", |h| maker(h.user, ".svg", PROGRAM_B)),
        ("another maker with the program", |h| maker(h.user, "jpegfile", PROGRAM_B)),
        ("one more value in a key of ours", |h| text(h.user, &format!(r"Software\Classes\.hdr\ShellEx\{MAKER}"), "More", "x")),
        ("one more key in a key of ours", |h| text(h.user, r"Software\Classes\.hdr\OpenWithProgids", "their.program", "")),
        ("the type is removed", |h| remove(h.user, r"Software\Classes\.psd")),
        ("a type that was there is removed", |h| remove(h.user, r"Software\Classes\.svg")),
        ("a program is installed for it", |h| text(h.user, r"Software\Classes\.psd", "", "Their.Program")),
        ("everybody gets a maker", |h| maker(h.machine, ".psd", PROGRAM_B)),
    ];
    for (what, change) in changes {
        for from in [Mode::Missing, Mode::All] {
            for then in [None, Some(Mode::All), Some(Mode::Missing)] {
                let h = usual();
                // (The same change without us. Keys of ours that hold something of theirs stay around it.)
                change(&h);
                let wanted = h.state();
                drop(h);
                let h = usual();
                h.switch(from);
                change(&h);
                then.map(|m| h.switch(m));
                h.switch(Mode::Off);
                assert_eq!(h.state(), wanted, "{what}, {from:?}, {then:?}");
                assert!(h.records().is_empty());
            }
        }
    }
}

/// The PC goes off after any of the writes: "off" gives all back, and "all" goes on from there.
#[test]
fn after_an_interruption() {
    for (from, to) in [(Mode::Off, Mode::All), (Mode::All, Mode::Missing), (Mode::Missing, Mode::Off)] {
        let h = usual();
        let first = h.state();
        h.switch(Mode::All);
        let all = h.state();
        let mut n = 0;
        loop {
            h.switch(from);
            keys::WRITES_LEFT.store(n, Ordering::SeqCst);
            let _ = h.switch_in(h.user, to);
            let ended = keys::WRITES_LEFT.swap(u32::MAX, Ordering::SeqCst) > 0;
            // Nobody has lost his pictures meanwhile: a type is ours only while our class is there.
            let class = h.get(h.user, &format!(r"Software\Classes\CLSID\{CLASS}\InprocServer32"));
            for ext in EXTS {
                assert!(h.ask(ext, Of::Maker).as_deref() != Some(CLASS) || class.is_some(), "{ext} after {n} writes");
            }
            if n % 2 == 0 {
                h.switch(Mode::All);
                assert!(h.state() == all, "{from:?} to {to:?}, {n} writes");
            }
            h.switch(Mode::Off);
            assert_eq!(h.state(), first, "{from:?} to {to:?}, {n} writes");
            n += 1;
            if ended {
                break;
            }
        }
        assert!(n > 20, "{n}");
    }
}

/// Installed for everybody, and a user who wants more.
#[test]
fn everybodys_and_ones_own() {
    let h = usual();
    let first = h.state();
    h.switch_in(h.machine, Mode::Missing).unwrap();
    let everybodys = h.state();
    let own = h.switch(Mode::All);
    assert!(own.taken.contains(&".jpg".to_string()) && !own.taken.contains(&".psd".to_string()), "{own:?}");
    h.switch(Mode::Off);
    assert_eq!(h.state(), everybodys);
    h.switch(Mode::All);
    h.switch_in(h.machine, Mode::Off).unwrap();
    h.switch(Mode::Off);
    assert_eq!(h.state(), first);
}

/// All types for everybody, as an administrator can have them: given back as exactly, in every order.
#[test]
fn everybodys_in_every_order() {
    let h = usual();
    let first = h.state();
    for n in 0..27 {
        for m in [n / 9, n / 3 % 3, n % 3] {
            let done = h.switch_in(h.machine, MODES[m]).unwrap();
            assert_eq!(done.taken.contains(&".jpg".to_string()), MODES[m] == Mode::All);
            // (What a user has of his own stands before it, and nothing of his is touched.)
            assert!(!done.taken.contains(&".svg".to_string()) && h.ask(".svg", Of::Maker).as_deref() == Some(PROGRAM_A));
            let users = |t: Tree| t.into_iter().filter(|(k, _)| k.starts_with("user")).collect::<Vec<_>>();
            assert_eq!(users(h.state()), users(first.clone()));
        }
        h.switch_in(h.machine, Mode::Off).unwrap();
        assert!(h.state() == first && h.records().is_empty(), "{n}");
    }
}

/// A new account, whose part of the registry has next to nothing.
#[test]
fn an_empty_registry() {
    let h = Hive::new();
    let first = h.state();
    assert_eq!(h.switch(Mode::All).taken.len(), EXTS.len());
    h.switch(Mode::Off);
    assert_eq!(h.state(), first);
}

/// As Windows itself sees it, which knows nothing of our simulation above.
#[test]
fn windows_is_asked() {
    let h = Hive::new();
    maker(h.user, ".png", WINDOWS);
    text(h.user, r"Software\Classes\.jpg", "", "jpegfile");
    text(h.user, r"Software\Classes\.jpeg", "", "jpegfile");
    maker(h.user, "jpegfile", WINDOWS);
    maker(h.user, r"SystemFileAssociations\.tga", PROGRAM_A);
    h.in_place();
    let first = h.state();
    assert_eq!(keys::ask_windows(".png", Of::Maker).as_deref(), Some(WINDOWS), "this process sees its own registry");
    assert_eq!((keys::ask_windows(".psd", Of::Maker), keys::ask_windows(".tga", Of::Maker).as_deref()), (None, Some(PROGRAM_A)));
    let world = World { ask: &keys::ask_windows, windows_reads: &|_| true, user: None };
    let go = |mode| switch(h.user, mode, Path::new(r"C:\x\dfv_thumbs.dll"), &EXTS, &world).unwrap();
    let missing = go(Mode::Missing);
    assert!(missing.left.is_empty() && missing.taken.contains(&".psd".to_string()), "{missing:?}");
    assert!(![".png", ".jpg", ".jpeg", ".tga"].iter().any(|e| missing.taken.contains(&e.to_string())), "{missing:?}");
    let all = go(Mode::All);
    assert_eq!((all.taken.len(), all.left.len()), (EXTS.len(), 0), "{all:?}");
    for ext in EXTS {
        assert_eq!(keys::ask_windows(ext, Of::Maker).as_deref(), Some(CLASS), "{ext}");
    }
    assert_eq!([".jpg", ".jpeg", ".tga"].map(before), [WINDOWS, WINDOWS, PROGRAM_A].map(|c| Some(c.to_string())));
    go(Mode::Off);
    assert_eq!(h.state(), first);
}

// ------------------------------------------------------------------------- what went wrong before

/// The administrator had the program for himself, with its thumbnails. Then it is installed for
/// everybody: others get what they would get without his own.
#[test]
fn everybodys_beside_ones_own() {
    for own in [Mode::Missing, Mode::All] {
        for everybodys in [Mode::Missing, Mode::All] {
            // (What everybody gets where nobody has his own. Two types aside that the user has
            // keys of: there Windows' answer is his alone.)
            let usual = || {
                let h = usual();
                [".svg", ".pcx"].iter().for_each(|e| remove(h.user, &format!(r"Software\Classes\{e}")));
                h
            };
            let h = usual();
            let alone = h.switch_in(h.machine, everybodys).unwrap();
            let machine = |h: &Hive| h.state().into_iter().filter(|(k, _)| k.starts_with("machine")).collect::<Tree>();
            let wanted = machine(&h);
            drop(h);

            let h = usual();
            let first = h.state();
            h.switch(own);
            let with_own = h.state();
            let done = h.switch_in(h.machine, everybodys).unwrap();
            assert_eq!(h.get(h.machine, &format!(r"Software\Classes\.exr\ShellEx\{MAKER}")).as_deref(), Some(CLASS));
            assert_eq!(done, alone, "{own:?}, {everybodys:?}");
            assert!(machine(&h) == wanted, "{own:?}, {everybodys:?}");
            h.switch_in(h.machine, Mode::Off).unwrap();
            assert_eq!(h.state(), with_own);
            h.switch_in(h.machine, everybodys).unwrap();
            h.switch(Mode::Off);
            h.switch_in(h.machine, Mode::Off).unwrap();
            assert_eq!(h.state(), first, "{own:?}, {everybodys:?}");
        }
    }
}

/// The records are gone, but not the entries (an uninstall whose `thumbnails off` didn't run deleted them all
/// the same). Whatever is switched next, the entries are as good as new, and "off" leaves nothing.
#[test]
fn entries_without_records() {
    for from in [Mode::Missing, Mode::All] {
        for then in MODES {
            let h = usual();
            h.switch(then);
            let wanted = h.state();
            h.switch(Mode::Off);
            let first = h.state();
            h.switch(from);
            remove(h.user, r"Software\DeepFieldViewer.Thumbnails");
            assert!(keys::anything(h.user) && h.ask(".exr", Of::Maker).as_deref() == Some(CLASS));
            h.switch(then);
            // (What the user himself had there, nobody knows any more: an add-on for .svg and an empty value.)
            let but = |mut t: Tree| {
                t.retain(|k, _| ![".svg", ".pcx", ".tga"].iter().any(|e| k.starts_with(&format!(r"user\Software\Classes\{e}"))) && !k.ends_with("CLSID") && !k.ends_with("Wow6432Node"));
                t
            };
            assert_eq!(but(h.state()), but(wanted), "{from:?}, {then:?}");
            h.switch(Mode::Off);
            assert_eq!(but(h.state()), but(first), "{from:?}, {then:?}");
            for ext in EXTS {
                assert!(h.ask(ext, Of::Maker).as_deref() != Some(CLASS), "{ext}");
            }
            remove(h.user, r"Software\DeepFieldViewer.Thumbnails");
            assert!(!keys::anything(h.user));
        }
    }
}

/// And those of the user's while everybody's are switched: others get theirs.
#[test]
fn everybodys_beside_entries_without_records() {
    let h = usual();
    h.switch(Mode::All);
    remove(h.user, r"Software\DeepFieldViewer.Thumbnails");
    let done = h.switch_in(h.machine, Mode::Missing).unwrap();
    assert!(done.taken.contains(&".exr".to_string()) && ![".png", ".jpg", ".ico"].iter().any(|e| done.taken.contains(&e.to_string())), "{done:?}");
}

/// A program's key that a type of DFV's shares with one that DFV doesn't open.
#[test]
fn a_programs_other_types() {
    let h = usual();
    // (The user's: Windows, asked in this process, sees one of the two registries.)
    for ext in [".psd", ".other"] {
        text(h.user, &format!(r"Software\Classes\{ext}"), "", "Their.Program");
    }
    maker(h.user, "Their.Program", PROGRAM_A);
    h.in_place();
    h.switch(Mode::All);
    assert_eq!((h.ask(".other", Of::Maker).as_deref(), before(".other").as_deref()), (Some(CLASS), Some(PROGRAM_A)));
    h.switch(Mode::Off);
    assert_eq!((h.ask(".other", Of::Maker).as_deref(), before(".other")), (Some(PROGRAM_A), None));
}

/// Keys that Windows lets nobody write to: when they are to be taken, and when they are to be given back.
#[test]
fn a_key_that_is_closed() {
    struct Closed;
    impl Drop for Closed {
        fn drop(&mut self) {
            *keys::DENIED.lock().unwrap() = None;
        }
    }
    let close = |part| {
        *keys::DENIED.lock().unwrap() = Some(part);
        Closed
    };
    let h = usual();
    let first = h.state();
    {
        let _closed = close(r"Classes\.png");
        let all = h.switch(Mode::All);
        assert!(all.left == [".png"] && all.stuck.is_empty() && all.taken.contains(&".psd".to_string()), "{all:?}");
        h.switch(Mode::Missing);
        assert_eq!(h.switch(Mode::Off), keys::Done::default());
        assert!(h.state() == first && h.records().is_empty());
    }
    h.switch(Mode::All);
    {
        let _closed = close(r"Classes\.png");
        // (It still names our class, which therefore stays.)
        let off = h.switch(Mode::Off);
        assert_eq!((off.taken, off.left, off.stuck), (vec![], vec![], vec![".png".to_string()]));
        assert_eq!((h.ask(".png", Of::Maker).as_deref(), h.ask(".psd", Of::Maker), h.records().len()), (Some(CLASS), None, 1));
        assert!(h.get(h.user, &format!(r"Software\Classes\CLSID\{CLASS}\InprocServer32")).is_some());
        let all = h.switch(Mode::All);
        assert!(all.taken.contains(&".png".to_string()) && all.stuck.is_empty(), "{all:?}");
        let missing = h.switch(Mode::Missing);
        assert!(!missing.taken.contains(&".png".to_string()) && missing.stuck == [".png"], "{missing:?}");
    }
    h.switch(Mode::Off);
    assert!(h.state() == first && h.records().is_empty());
}
