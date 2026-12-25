//! Several files dropped on the window with the panel open (`../batch.rs`), and what a
//! drop does otherwise.

use std::collections::BTreeMap;
use std::ffi::OsString;

use super::super::panel::id;
use super::super::save::tests::{adobe, photo, tiff};
use super::super::{close, words};
use super::tests::{Rig, CTRL, NONE};
use super::*;
use crate::viewer::app_events::{closing, dropped};
use crate::viewer::app_start::pictures;
use crate::viewer::os::Ask;

/// The names and bytes of the files in `dir`.
fn files(dir: &std::path::Path) -> BTreeMap<String, Vec<u8>> {
    let all = std::fs::read_dir(dir).into_iter().flatten().map(|e| e.unwrap());
    let all = all.filter(|e| e.file_type().unwrap().is_file());
    all.map(|e| (e.file_name().to_string_lossy().into_owned(), std::fs::read(e.path()).unwrap())).collect()
}

/// Four pictures of several kinds and a bad one in the folder "in", another on the
/// screen, the panel open.
fn five(test: &str) -> (Rig, Vec<PathBuf>) {
    let dir = pictures(&format!("drops-{test}"), &[("1.tif", 300, 200, [9, 90, 200])]);
    let at = dir.join("in");
    std::fs::create_dir_all(&at).unwrap();
    std::fs::write(at.join("a.tif"), tiff(700, 500, 8, None, photo)).unwrap();
    std::fs::write(at.join("b.tif"), tiff(1200, 800, 16, Some(&adobe()), photo)).unwrap();
    let mut ppm = b"P6\n640 480\n255\n".to_vec();
    ppm.extend((0..640 * 480).flat_map(|i| photo(i % 640, i / 640)));
    std::fs::write(at.join("a.ppm"), ppm).unwrap();
    std::fs::write(at.join("d.svg"), "<svg xmlns='http://www.w3.org/2000/svg' width='90' height='60'><circle cx='40' cy='30' r='20' fill='#406080'/></svg>").unwrap();
    std::fs::write(at.join("bad.png"), b"not a picture at all").unwrap();
    let rig = Rig::of(dir, "1.tif", (1257, 1000), 96);
    let given = ["a.tif", "b.tif", "bad.png", "a.ppm", "d.svg"].map(|n| at.join(n)).to_vec();
    (rig, given)
}

/// The same with many large pictures, which are one file on the disk.
fn many(test: &str, n: usize) -> (Rig, Vec<PathBuf>) {
    let dir = pictures(&format!("drops-{test}"), &[("1.tif", 300, 200, [9, 90, 200]), ("2.tif", 300, 200, [90, 9, 200])]);
    std::fs::create_dir_all(dir.join("in")).unwrap();
    let first = dir.join("in/0.tif");
    std::fs::write(&first, tiff(3000, 2000, 8, None, photo)).unwrap();
    let mut given = vec![first.clone()];
    for i in 1..n {
        given.push(dir.join(format!("in/{i}.tif")));
        std::fs::hard_link(&first, &given[i]).unwrap();
    }
    (Rig::of(dir, "1.tif", (1257, 1000), 96), given)
}

impl Rig {
    fn drops(&self, files: &[PathBuf]) {
        dropped(files.to_vec());
        self.quiet();
    }

    /// What the panel says of them: the list, where they go, and the button.
    fn many(&self) -> Option<[String; 3]> {
        self.panel(|p| {
            let says = |id| p.host.tree.node(id).filter(|n| n.shown).map_or(String::new(), |n| n.words.clone());
            p.host.tree.node(id::MANY).unwrap().shown.then(|| [id::MANY_LIST, id::MANY_TO, id::MANY_GO].map(says))
        })
    }

    fn offered(&self, files: &[PathBuf]) -> [String; 3] {
        self.drops(files);
        self.until("the offer", |t| !t.many.looks());
        self.many().expect("an offer")
    }

    /// The button, long after it was pressed last.
    fn go(&self) {
        self.tool(|t| t.many.rested());
        self.click(id::MANY_GO);
    }

    fn converted(&self) {
        self.until("the end of them", |t| !t.many.converts());
    }

    /// The question's button.
    fn answers(&self, id: crate::viewer::ui::Id) {
        let q = self.tool(|t| t.many.asks()).expect("a question");
        let at = q.borrow().tree().node(id).map(|n| (n.rect.x + n.rect.w / 2, n.rect.y + n.rect.h / 2)).unwrap();
        let win = q.borrow().window();
        for what in [Pointer::Move, Pointer::Press, Pointer::Release] {
            win.hear(crate::viewer::os::Event::Pointer { what, x: at.0, y: at.1, mods: NONE });
        }
    }
}

/// Five files, one of them bad: four are saved, one is named with its reason; and they
/// are what `convert --to` writes with the same settings, names and bytes.
#[test]
fn four_are_saved_and_one_is_named() {
    let (rig, given) = five("five");
    rig.c();
    // (A crop box is the shown picture's, and none of theirs.)
    rig.click(id::CROP);
    let out = rig.dir.join("in").join(words::CONVERTED);
    let before = files(&rig.dir.join("in"));
    let [list, to, button] = rig.offered(&given);
    assert_eq!((list.as_str(), button.as_str()), ("a.tif\nb.tif\nbad.png\na.ppm\nd.svg", "Convert 5 pictures"));
    assert!(to.contains(&*out.to_string_lossy()) && to.contains("stays") && to.contains("crop box"), "{to}");
    assert_eq!(rig.name(), "1.tif");
    // What is chosen after that counts, and is said.
    for (n, (key, quality, srgb, options)) in
        [("jpeg", "81", true, "--quality 81 --colour srgb"), ("png", "", false, ""), ("jxl", "", false, "")].into_iter().enumerate()
    {
        if n > 0 {
            rig.offered(&given);
        }
        rig.format(key);
        if !quality.is_empty() {
            rig.put(id::QUALITY, quality);
        }
        rig.pick(id::COLOUR, srgb as usize);
        let ext = rig.panel(|p| p.model.format.ext);
        let to = rig.many().unwrap()[1].clone();
        assert!(to.starts_with(&format!("They will be saved as {}", rig.panel(|p| p.model.format.name()))) && to.contains(quality), "{to}");
        assert_eq!(files(&out).len(), n * 4, "nothing is written before the button");
        rig.go();
        rig.converted();
        // The same by the command line, into another folder.
        let there = rig.dir.join(format!("there-{key}"));
        let mut args: Vec<OsString> = vec!["convert".into()];
        args.extend(given.iter().map(OsString::from));
        args.extend(["--to".into(), key.into(), "--out".into(), there.clone().into()]);
        args.extend(options.split_whitespace().map(OsString::from));
        let crate::args::Command::Batch(b) = crate::args::parse(args).unwrap_or_else(|e| panic!("{}", e.text())) else { panic!() };
        assert_eq!(crate::batch::run(&b, &mut crate::trace::Trace::unread()), crate::EXIT_FAILED);
        let ours: BTreeMap<_, _> = files(&out).into_iter().filter(|f| f.0.ends_with(ext)).collect();
        assert_eq!(ours.keys().collect::<Vec<_>>(), ["a-2", "a", "b", "d"].map(|n| format!("{n}{ext}")).iter().collect::<Vec<_>>());
        assert!(ours == files(&there), "{key}: other bytes");
        let [list, to, button] = rig.many().unwrap();
        assert!(list.starts_with("Saved 4 pictures in ") && list.contains("1 couldn't be saved"), "{list}");
        assert!(list.contains("Can't open bad.png:\nThis") || list.contains("Can't open bad.png:\n"), "{list}");
        assert_eq!((to.as_str(), button.as_str()), ("", "OK"));
        assert!(rig.line().starts_with("Saved 4 pictures in "), "{}", rig.line());
        println!("{list}\n");
        rig.agrees();
        // Put away by the button.
        rig.go();
        assert_eq!(rig.many(), None);
    }
    assert!(files(&rig.dir.join("in")) == before, "the sources are as they were");
    // Once more: what is there stays, and these get numbers.
    let first = files(&out);
    rig.offered(&given);
    rig.go();
    rig.converted();
    let all = files(&out);
    assert!(first.iter().all(|(name, bytes)| all.get(name) == Some(bytes)) && all.len() == 16, "{:?}", all.keys());
    rig.end();
}

/// Without loss the quality says nothing: a JPEG goes into a PDF as it is, by the panel
/// (its box is off then) as by the command line, of many and of one.
#[test]
fn a_pdf_without_loss() {
    let (rig, mut given) = five("pdf");
    let jpeg = rig.dir.join("in/e.jpg");
    std::fs::write(&jpeg, super::super::save::tests::converted(&given[1], "e.jpg", "--format jpeg")).unwrap();
    given.truncate(2);
    given.push(jpeg.clone());
    rig.c();
    rig.offered(&given);
    rig.format("pdf");
    rig.put(id::QUALITY, "61");
    rig.click(id::LOSSLESS);
    assert_eq!(rig.panel(|p| p.model.quality(p.model.format)), (61, true));
    rig.go();
    rig.converted();
    let there = rig.dir.join("there");
    let mut args: Vec<OsString> = vec!["convert".into()];
    args.extend(given.iter().map(OsString::from));
    args.extend(["--to".into(), "pdf".into(), "--lossless".into(), "--out".into(), there.clone().into()]);
    let crate::args::Command::Batch(b) = crate::args::parse(args).unwrap_or_else(|e| panic!("{}", e.text())) else { panic!() };
    assert_eq!(crate::batch::run(&b, &mut crate::trace::Trace::unread()), crate::EXIT_DONE);
    let ours = files(&rig.dir.join("in").join(words::CONVERTED));
    assert!(ours.len() == 3 && ours == files(&there), "other bytes");
    let (pdf, own) = (&ours["e.pdf"], std::fs::read(&jpeg).unwrap());
    assert!(pdf.len() < own.len() + 4096, "{} of {}", pdf.len(), own.len());
    assert!(super::super::save::tests::converted(&jpeg, "one.pdf", "--format pdf --lossless --quality 61") == *pdf);
    rig.end();
}

/// Windows lets a process that has `SeRestorePrivilege` turned on make folders wherever it
/// likes, whatever the rules there say. An administrator has it, turned off; Git's Bash
/// turns it on for all it starts, and so for the tests on GitHub's machines, whose user
/// is an administrator (2026-12-25). For this process it is turned off again.
#[cfg(windows)]
fn nobodys_rules_passed_over() {
    #[repr(C)]
    struct Rights {
        count: u32,
        which: [u32; 2],
        on: u32,
    }
    #[allow(clashing_extern_declarations)]
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn OpenProcessToken(process: isize, access: u32, token: *mut isize) -> i32;
        fn LookupPrivilegeValueW(system: *const u16, name: *const u16, which: *mut [u32; 2]) -> i32;
        fn AdjustTokenPrivileges(token: isize, all_off: i32, to: *const Rights, room: u32, was: *mut Rights, len: *mut u32) -> i32;
    }
    #[allow(clashing_extern_declarations)]
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> isize;
        fn CloseHandle(handle: isize) -> i32;
    }
    let name: Vec<u16> = "SeRestorePrivilege\0".encode_utf16().collect();
    let (mut token, mut len) = (0, 0);
    let mut to = Rights { count: 1, which: [0; 2], on: 0 };
    let mut was = Rights { count: 0, which: [0; 2], on: 0 };
    // SAFETY: this process's own token, to ask and to adjust (0x28), and live numbers of the sizes the calls want.
    unsafe {
        assert_ne!(OpenProcessToken(GetCurrentProcess(), 0x28, &mut token), 0);
        assert_ne!(LookupPrivilegeValueW(std::ptr::null(), name.as_ptr(), &mut to.which), 0);
        assert_ne!(AdjustTokenPrivileges(token, 0, &to, size_of::<Rights>() as u32, &mut was, &mut len), 0);
        CloseHandle(token);
    }
    println!("SeRestorePrivilege was turned on: {}", was.count == 1 && was.on & 2 != 0);
}

/// Nothing can be saved beside them: that is said once, and they are offered again with
/// the user's Pictures folder. If that is no good either both are told.
#[test]
fn a_folder_that_takes_nothing() {
    let (rig, given) = five("denied");
    let (at, home) = (rig.dir.join("in"), rig.dir.join("home"));
    std::fs::create_dir_all(&home).unwrap();
    let theirs = home.clone();
    rig.tool(|t| t.many.pictures = Box::new(move || Some(theirs.clone())));
    // A file of that name is in the way.
    let (out, second) = (at.join(words::CONVERTED), home.join(words::CONVERTED));
    std::fs::write(&out, b"mine").unwrap();
    rig.c();
    rig.format("png");
    let refused = |rig: &Rig, why: &str| {
        let [list, to, button] = rig.offered(&given);
        assert!(!list.contains("Can't save") && to.contains(&*out.to_string_lossy()), "{list} {to}");
        rig.go();
        rig.converted();
        let [list, to, again] = rig.many().unwrap();
        assert!(list.starts_with(&crate::words::no_folder(&out.to_string_lossy(), why)) && list.ends_with("a.ppm\nd.svg"), "{list}");
        assert_eq!(list.matches("Can't").count(), 1, "{list}");
        assert!(to.contains(&*second.to_string_lossy()) && again == button, "{to}");
        assert!(!second.exists(), "nothing is written before the button");
        rig.agrees();
    };
    refused(&rig, "a file of that name is there");
    rig.go();
    rig.converted();
    assert_eq!((files(&second).len(), std::fs::read(&out).unwrap().as_slice()), (4, &b"mine"[..]));
    let [list, _, button] = rig.many().unwrap();
    assert!(list.starts_with("Saved 4 pictures in ") && list.contains(&*second.to_string_lossy()) && button == "OK", "{list}");
    rig.go();
    std::fs::remove_dir_all(&second).unwrap();
    // The second is no good either.
    refused(&rig, "a file of that name is there");
    std::fs::write(&second, b"mine too").unwrap();
    rig.go();
    rig.converted();
    let [list, to, button] = rig.many().unwrap();
    assert_eq!((list.matches("Can't save").count(), to.as_str(), button.as_str()), (2, "", "OK"), "{list}");
    rig.go();
    assert_eq!(rig.many(), None);
    std::fs::remove_file(&second).unwrap();
    std::fs::remove_file(&out).unwrap();
    // The user may not write there. (The panel is closed meanwhile: a box says it, and
    // the panel has the offer when it is opened.)
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        nobodys_rules_passed_over();
        let icacls = |what: &[&str]| {
            let done = std::process::Command::new("icacls").arg(&at).args(what).creation_flags(0x0800_0000).output().unwrap();
            assert!(done.status.success(), "{done:?}");
        };
        icacls(&["/deny", "*S-1-1-0:(WD,AD)"]);
        refused(&rig, "Permission denied");
        rig.key(Key::Escape, NONE);
        rig.offered(&given);
        rig.go();
        rig.c();
        rig.converted();
        let asked = rig.asked();
        icacls(&["/remove:d", "*S-1-1-0"]);
        let [Ask::Message { text, error: true, .. }] = &asked[..] else { panic!("{asked:?}") };
        assert!(text.contains("Permission denied") && text.ends_with(words::ANOTHER_FOLDER), "{text}");
        rig.c();
        assert!(rig.many().unwrap()[1].contains(&*second.to_string_lossy()));
        assert!(!out.exists());
    }
    rig.end();
}

/// All that is in a folder, dropped once more: what came of it before isn't a source.
/// By itself that folder is.
#[test]
fn what_was_converted_before() {
    let (rig, given) = five("again");
    let out = rig.dir.join("in").join(words::CONVERTED);
    std::fs::create_dir_all(&out).unwrap();
    std::fs::copy(&given[0], out.join("old.tif")).unwrap();
    rig.c();
    assert_eq!(rig.offered(&[out.clone(), given[0].clone()])[0], "a.tif");
    assert_eq!(rig.offered(&[out])[0], "old.tif");
    rig.end();
}

/// Stopped in the middle: what is finished stays, whole, and nothing else is left. The
/// viewer is used meanwhile.
#[test]
fn stopped_in_the_middle() {
    let (rig, given) = many("stop", 80);
    rig.c();
    rig.format("png");
    let out = rig.dir.join("in").join(words::CONVERTED);
    for by_key in [false, true] {
        let [list, _, button] = rig.offered(&given);
        assert_eq!((list.lines().last().unwrap(), button.as_str()), ("and 72 more", "Convert 80 pictures"));
        rig.go();
        // (A double click doesn't stop them again.)
        rig.click(id::MANY_GO);
        assert_eq!(rig.many().unwrap()[2], "Stop");
        // Zoomed, and paged.
        rig.wheel(rig.beside_the_box(), 120, NONE);
        let was = rig.name();
        rig.key(Key::PageDown, NONE);
        rig.v.until("the next picture", |a| a.pending_path.is_none() && a.loaded.is_some());
        assert_ne!(rig.name(), was);
        rig.until("some of them", |t| t.many.so_far().is_none_or(|n| n >= 2));
        assert!(rig.tool(|t| t.many.converts()), "over too soon");
        let asked = std::time::Instant::now();
        if by_key {
            assert!(rig.key(Key::Escape, NONE));
        } else {
            rig.go();
        }
        rig.converted();
        println!("stopped after {:.0} ms", asked.elapsed().as_secs_f64() * 1e3);
        let list = rig.many().unwrap()[0].clone();
        let there = files(&out);
        assert!(!there.is_empty() && there.len() < 80, "{}", there.len());
        assert!(list.starts_with(&format!("Cancelled: {} pictures not saved. Saved {} picture", 80 - there.len(), there.len())), "{list}");
        let whole = super::super::save::tests::converted(&given[0], "one.png", "--format png");
        assert!(there.iter().all(|(name, bytes)| name.ends_with(".png") && *bytes == whole), "{:?}", there.keys());
        rig.agrees();
        assert!(rig.is_open() && rig.key(Key::Escape, NONE) && rig.many().is_none() && rig.is_open(), "Esc puts the list away first");
        std::fs::remove_dir_all(&out).unwrap();
    }
    rig.end();
}

/// The panel is closed meanwhile: the status line says how far it is, and a box what
/// failed. Another drop waits, a single picture is opened.
#[test]
fn with_the_panel_closed() {
    let (rig, mut given) = many("closed", 30);
    given.push(rig.dir.join("in/bad.png"));
    std::fs::write(&given[30], b"nothing").unwrap();
    rig.c();
    rig.offered(&given);
    // Only offered it goes with the panel.
    rig.c();
    rig.c();
    assert_eq!(rig.many(), None);
    rig.offered(&given);
    rig.go();
    rig.drops(&given[..2]);
    assert_eq!(rig.line(), words::STILL_CONVERTING);
    rig.drops(&[rig.dir.join("2.tif")]);
    rig.until_there();
    assert_eq!(rig.name(), "2.tif");
    rig.c();
    assert!(!rig.is_open());
    if rig.tool(|t| t.many.converts()) {
        assert!(rig.line().starts_with("Converting: ") && rig.line().ends_with("(Esc stops)"), "{}", rig.line());
    }
    rig.converted();
    let asked = rig.asked();
    let [Ask::Message { text, error: true, .. }] = &asked[..] else { panic!("{asked:?}") };
    assert!(text.contains("Saved 30 pictures") && text.contains("bad.png:\n"), "{text}");
    assert!(rig.line().starts_with("Saved 30 pictures in "), "{}", rig.line());
    rig.c();
    assert_eq!((rig.many(), files(&rig.dir.join("in").join(words::CONVERTED)).len()), (None, 30));
    rig.end();
}

/// The window is closed meanwhile: it asks, as during a save.
#[test]
fn the_window_is_closed_meanwhile() {
    for (button, stays) in [(close::KEEP, true), (close::STOP, false), (close::FINISH, false)] {
        let (rig, given) = many("window", 200);
        let out = rig.dir.join("in").join(words::CONVERTED);
        rig.c();
        rig.format("png");
        rig.offered(&given);
        assert!(rig.tool(|t| t.many.asks()).is_none());
        rig.go();
        rig.until("one of them", |t| t.many.so_far().is_none_or(|n| n >= 1));
        assert!(!closing());
        rig.quiet();
        let q = rig.tool(|t| t.many.asks()).expect("it asks");
        assert_eq!(q.borrow().tree().node(0).unwrap().words, words::STILL_CONVERTING);
        assert!(!closing(), "asked once");
        rig.quiet();
        rig.answers(button);
        let win = rig.win();
        if button == close::FINISH {
            rig.until("the line", |t| t.many.hint() == Some(words::CLOSES_WHEN_CONVERTED));
            assert!(!rig.win().seen(|s| s.closed) && rig.line() == words::CLOSES_WHEN_CONVERTED, "{}", rig.line());
        }
        if stays {
            rig.until("the answer", |t| t.many.asks().is_none());
            assert!(rig.tool(|t| t.many.converts()), "over too soon");
            rig.converted();
            assert!(!win.seen(|s| s.closed));
        } else {
            assert!(!win.run(std::time::Duration::from_secs(60), || false));
            assert!(win.seen(|s| s.closed));
        }
        let n = files(&out).len();
        assert!(files(&out).keys().all(|name| name.ends_with(".png")) && if button == close::STOP { n < 200 } else { n == 200 }, "{n}");
        rig.v.end(rig.dir);
    }
    // The program ends with it at work: nothing half written.
    let (rig, given) = many("gone", 40);
    let out = rig.dir.join("in").join(words::CONVERTED);
    rig.c();
    rig.format("png");
    rig.offered(&given);
    rig.go();
    rig.until("one of them", |t| t.many.so_far().is_none_or(|n| n >= 1));
    let Rig { v, dir } = rig;
    drop(v);
    assert!(files(&out).keys().all(|name| name.ends_with(".png")));
    for _ in 0..200 {
        if std::fs::remove_dir_all(&dir).is_ok() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("something still has {} open", dir.display());
}

/// A folder is offered with what is in the folders in it; one without a picture says so.
#[test]
fn a_folder() {
    let dir = pictures("drops-folder", &[("1.tif", 300, 200, [1, 2, 3])]);
    std::fs::create_dir_all(dir.join("all/more")).unwrap();
    std::fs::create_dir_all(dir.join("none")).unwrap();
    for name in ["all/a.tif", "all/more/a.tif"] {
        std::fs::copy(dir.join("1.tif"), dir.join(name)).unwrap();
    }
    std::fs::write(dir.join("all/notes.txt"), b"x").unwrap();
    let rig = Rig::of(dir, "1.tif", (1257, 1000), 96);
    rig.c();
    let [list, to, button] = rig.offered(&[rig.dir.join("none")]);
    assert_eq!([list.as_str(), &to, &button], ["No picture was found in it.", "", "OK"]);
    rig.go();
    assert_eq!(rig.many(), None);
    let [list, _, button] = rig.offered(&[rig.dir.join("all")]);
    assert_eq!((list.replace('\\', "/").as_str(), button.as_str()), ("a.tif\nmore/a.tif", "Convert 2 pictures"));
    rig.go();
    rig.converted();
    let out = rig.dir.join(words::CONVERTED);
    assert_eq!((files(&out).len(), files(&out.join("more")).len()), (1, 1));
    rig.end();
}

/// Without the panel, and of one file with it, a drop is what it was: the first is
/// opened. Nothing of a batch is there, no thread and no timer.
#[test]
fn as_before() {
    let (rig, given) = five("before");
    let nothing = |rig: &Rig| rig.tool(|t| t.many.due().is_none() && t.many.look(&t.panel.model).is_none() && t.many.hint().is_none());
    rig.drops(&[given[0].clone(), given[1].clone()]);
    rig.until_there();
    assert_eq!((rig.name(), rig.is_open(), nothing(&rig)), ("a.tif".into(), false, true));
    rig.c();
    assert!(nothing(&rig));
    rig.drops(&given[3..4]);
    rig.until_there();
    assert_eq!((rig.name(), rig.is_open(), nothing(&rig)), ("a.ppm".into(), true, true));
    assert!(rig.line().starts_with("Loaded 640 "), "{}", rig.line());
    // While a save is asked about or made a drop is nothing, as ever.
    rig.tool(|t| t.saver.hold(true));
    rig.answer(crate::viewer::os::Answer::File { path: rig.dir.join("x.png"), filter: 0 });
    rig.key(Key::Char('s'), CTRL);
    if rig.tool(|t| t.saver.busy()) {
        rig.drops(&given);
        assert!(nothing(&rig));
        if rig.tool(|t| t.saver.state().busy) {
            super::super::save::Saver::let_go();
        }
        rig.quiet();
    }
    assert!(!rig.dir.join("in").join(words::CONVERTED).exists());
    rig.end();
}
