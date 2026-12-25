//! What is started and asked for a file, with programs and a desktop of the tests'
//! own: nothing of the user's is opened.

use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt, OsStringExt};

use super::*;

fn line(c: &Command) -> Vec<String> {
    let text = |s: &std::ffi::OsStr| s.to_string_lossy().into_owned();
    std::iter::once(text(c.get_program())).chain(c.get_args().map(text)).collect()
}

/// A file that has gone, its folder too: the reason, and nothing is started.
#[test]
fn what_is_not_there() {
    let dir = std::env::temp_dir().join(format!("dfv-gone-{}", std::process::id()));
    let gone = "No such file or directory";
    let file = dir.join("-a picture.png");
    assert_eq!([reveal(&file), open_in_viewer(&file), open_with_default(&file)].map(Result::unwrap_err), [gone; 3]);
    assert_eq!(reveal(Path::new("/")), Err("it has no folder".into()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(&file, b"x").unwrap();
    let me = std::env::current_exe().unwrap().to_string_lossy().into_owned();
    assert_eq!(line(&viewer(&file).unwrap()), [me, file.to_string_lossy().into_owned()]);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// One more window comes from the AppImage's file, not from what is unpacked for this one.
#[test]
fn another_window_from_an_appimage() {
    let start = |me: &str, dir: Option<&str>, image: Option<&str>| to_start(me.into(), dir.map(Into::into), image.map(Into::into));
    let (me, dir, image) = ("/tmp/.mount_DeepFiAb12/usr/bin/dfv", Some("/tmp/.mount_DeepFiAb12"), Some("/home/x/Deep Field.AppImage"));
    assert_eq!(start(me, dir, image), Path::new("/home/x/Deep Field.AppImage"));
    for (dir, image) in [(None, None), (dir, None), (None, image), (Some(""), image), (Some("/tmp/.mount_Other"), image)] {
        assert_eq!(start(me, dir, image), Path::new(me));
    }
}

/// What comes of a program: it ends well, badly, not soon, or isn't there. (In a
/// process of its own: another test's program would take this one's off the list.)
#[test]
fn what_comes_of_it() {
    if !crate::viewer::steps::alone("viewer::os::shell::tests::what_comes_of_it") {
        return;
    }
    assert_eq!(run(Command::new("true")), Ok(()));
    assert!(run(Command::new("false")).unwrap_err().starts_with("false ended with "));
    assert_eq!(run(Command::new("dfv-no-such-program")).unwrap_err(), "dfv-no-such-program: No such file or directory");
    let mut long = Command::new("sleep");
    long.arg("3");
    let began = Instant::now();
    assert_eq!(run(long), Ok(()));
    let took = began.elapsed();
    assert!(took > Duration::from_millis(1900) && took < Duration::from_millis(2900), "{took:?}");
    let left = || STARTED.lock().unwrap().iter().filter(|c| Path::new(&format!("/proc/{}", c.id())).exists()).count();
    if cfg!(target_os = "linux") {
        assert_eq!(left(), 1);
        std::thread::sleep(Duration::from_millis(1500));
        assert_eq!(left(), 1, "it has ended, and is in the system's list still");
        assert_eq!(run(Command::new("true")), Ok(()));
        assert_eq!(left(), 0);
    }
}

/// On the Mac's runner: the calls are there and refuse what isn't a file. (What
/// they show on a screen is for a person to look at.)
#[cfg(target_os = "macos")]
#[test]
fn the_workspace_answers() {
    let nobody = std::env::temp_dir().join(format!("dfv-{}.dfv-no-such-kind", std::process::id()));
    assert_eq!(system::open(&nobody), Err("no program is set for its kind".into()));
}

#[cfg(target_os = "linux")]
mod linux {
    use super::super::system::{xdg_open, TEST};
    use super::*;
    use crate::viewer::os::dialogs::desktop::{by_glib, held, names, strictly, which, Desktop, ALL, FILES, ONLY_PORTAL};
    use crate::viewer::steps::alone;

    /// An `xdg-open` of the test's own: it writes down how many arguments it got and
    /// the first, and ends as told.
    fn program(dir: &Path, ends: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let (at, said) = (dir.join("xdg-open"), dir.join("said"));
        std::fs::write(&at, format!("#!/bin/sh\nprintf '%s %s\\n' \"$#\" \"$1\" >> '{}'\n{ends}\n", said.display())).unwrap();
        std::fs::set_permissions(&at, PermissionsExt::from_mode(0o755)).unwrap();
        TEST.set((at, Duration::from_secs(10)));
        let _ = std::fs::remove_file(&said);
        said
    }

    fn uri_of(path: &Path) -> String {
        crate::viewer::os::dialogs::bus::uri(path)
    }

    /// The file manager picks the file. Without one, or when it doesn't want to, the
    /// folder is opened: by xdg-open, else by the portal; without all of them it is said.
    #[test]
    fn who_shows_the_folder() {
        let Some(mut desk) = Desktop::start("reveal", ALL) else { return };
        let said = program(&desk.dir, "exit 0");
        let dir = desk.dir.join("some; pictures");
        std::fs::create_dir(&dir).unwrap();
        let file = dir.join("--help");
        std::fs::write(&file, b"x").unwrap();
        assert_eq!(reveal(&file), Ok(()));
        assert_eq!(std::mem::take(&mut desk.state().shown), [uri_of(&file)]);
        assert!(!said.exists());

        // It refuses; nobody has the name; there is no bus.
        let folder = format!("1 {}\n", uri_of(&dir));
        desk.state().no_files = true;
        assert_eq!(reveal(&file), Ok(()));
        assert_eq!(std::fs::read_to_string(&said).unwrap(), folder);
        desk.serve(ONLY_PORTAL);
        assert_eq!(reveal(&file), Ok(()));
        assert_eq!(std::fs::read_to_string(&said).unwrap(), folder.repeat(2));
        assert!(desk.state().opened.is_empty());

        // An xdg-open that can't, and none at all: the portal. It gets the picture, for
        // whose folder it looks itself.
        let of = |what: &str, at: &Path| (what.to_string(), which(std::fs::metadata(at).unwrap()));
        let both = [of("OpenDirectory", &file), of("OpenFile", &file)];
        program(&desk.dir, "exit 3");
        assert_eq!((reveal(&file), open_with_default(&file)), (Ok(()), Ok(())));
        TEST.set(("/nowhere/xdg-open".into(), Duration::from_secs(10)));
        assert_eq!((reveal(&file), open_with_default(&file)), (Ok(()), Ok(())));
        assert_eq!(std::mem::take(&mut desk.state().opened), [both.clone(), both].concat());
        // One without `OpenDirectory`, and a link, whose picture is elsewhere: the folder.
        let alone = [of("OpenFile", &dir)];
        desk.state().old = true;
        assert_eq!(reveal(&file), Ok(()));
        assert_eq!(std::mem::take(&mut desk.state().opened), alone);
        desk.state().old = false;
        std::os::unix::fs::symlink(desk.dir.join("bus.conf"), dir.join("link")).unwrap();
        assert_eq!(reveal(&dir.join("link")), Ok(()));
        assert_eq!(std::mem::take(&mut desk.state().opened), alone);
        // The file has gone: its folder is still shown.
        desk.serve(ALL);
        desk.state().no_files = false;
        std::fs::remove_file(&file).unwrap();
        assert_eq!(reveal(&file), Ok(()));
        assert_eq!(std::mem::take(&mut desk.state().opened), alone);
        assert!(desk.state().shown.is_empty());

        // Nobody.
        std::fs::write(&file, b"x").unwrap();
        desk.serve(&[]);
        let why = "/nowhere/xdg-open: No such file or directory";
        assert_eq!((reveal(&file), open_with_default(&file)), (Err(why.into()), Err(why.into())));
        program(&desk.dir, "exit 4");
        assert!(open_with_default(&file).unwrap_err().contains("ended with exit status: 4"));
        desk.kill();
        assert!(reveal(&file).unwrap_err().contains("ended with exit status: 4"));
    }

    /// One that never answers is not waited for for ever.
    #[test]
    fn a_file_manager_that_says_nothing() {
        let Some(desk) = Desktop::start("silent", ALL) else { return };
        let said = program(&desk.dir, "exit 0");
        TEST.with_borrow_mut(|t| t.1 = Duration::from_millis(200));
        // (Its thread waits for the state that the test holds.)
        let (file, began) = (desk.dir.join("bus.conf"), Instant::now());
        let hold = desk.state();
        assert_eq!(reveal(&file), Ok(()));
        drop(hold);
        assert!(began.elapsed() < Duration::from_secs(5));
        assert_eq!(std::fs::read_to_string(said).unwrap(), format!("1 {}\n", uri_of(&desk.dir)));
    }

    /// A thousand names of every byte: to the file manager and to xdg-open as they are.
    #[test]
    fn a_thousand_names() {
        let Some(desk) = Desktop::start("show-names", &[FILES]) else { return };
        let said = program(&desk.dir, "exit 0");
        let dir = desk.dir.join("in here");
        std::fs::create_dir(&dir).unwrap();
        let all = names();
        for name in &all {
            let file = dir.join(OsString::from_vec(name.clone()));
            std::fs::write(&file, b"x").unwrap_or_else(|e| panic!("{name:?}: {e}"));
            assert_eq!(reveal(&file), Ok(()));
        }
        let shown = std::mem::take(&mut desk.state().shown);
        let whole = |name: &Vec<u8>| [dir.as_os_str().as_bytes(), b"/", name].concat();
        assert_eq!(shown.len(), 1000);
        for (uri, name) in shown.iter().zip(&all) {
            assert_eq!(strictly(uri), whole(name));
        }
        // One word on the line of a program, never a switch. (Every tenth is really started.)
        for (i, name) in all.iter().enumerate() {
            let path = PathBuf::from(OsString::from_vec(whole(name)));
            let start = xdg_open(&path);
            let args: Vec<_> = start.get_args().collect();
            assert!(args.len() == 1 && args[0].as_bytes().starts_with(b"file:///"));
            assert_eq!(strictly(args[0].to_str().unwrap()), whole(name));
            if i % 10 == 0 || i < 28 {
                assert_eq!(open_with_default(&path), Ok(()));
                let line = std::fs::read_to_string(&said).unwrap();
                assert_eq!(line, format!("1 {}\n", args[0].to_str().unwrap()));
                std::fs::remove_file(&said).unwrap();
            }
        }
        for at in [&*dir, &desk.dir, Path::new("/"), &std::env::current_dir().unwrap()] {
            assert!(!at.join("dfv-was-here").exists(), "a shell has read a name");
        }
        assert!(by_glib(b"/a;b c").ends_with("/a;b%20c"));
    }

    #[test]
    fn nothing_is_left_behind() {
        if !alone("viewer::os::shell::tests::linux::nothing_is_left_behind") {
            return;
        }
        let Some(desk) = Desktop::start("show-left", ALL) else { return };
        program(&desk.dir, "exit 0");
        let file = desk.dir.join("bus.conf");
        let round = |n: usize| {
            for i in 0..n {
                desk.state().no_files = i % 2 == 0;
                assert_eq!((reveal(&file), open_with_default(&file)), (Ok(()), Ok(())));
            }
            held()
        };
        assert_eq!(round(5), round(100));
    }
}
