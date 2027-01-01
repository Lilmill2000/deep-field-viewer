//! The questions against a desktop of the tests' own (`desktop`): every way they can
//! end, and that the window lives meanwhile.

use std::cell::Cell;
use std::io::Write;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::time::{Duration, Instant};

use super::bus::{self, Addresses, Message, Out, Why, TEST_BUS};
use super::desktop::{by_glib, held, last, names, read_with, strictly, which, Desktop, Does, Got, ALL, ONLY_PORTAL};
use super::portal::Limits;
use super::*;
use crate::viewer::app_events;
use crate::viewer::app_start::{pictures, Viewer};
use crate::viewer::os::{Event, Filter, Key, Mods, Pointer};
use crate::viewer::steps::alone;

thread_local! {
    /// This test's own patience.
    pub static LIMITS: Cell<Option<Limits>> = const { Cell::new(None) };
}

const NOW: Duration = Duration::ZERO;
const LONG: Duration = Duration::from_secs(30);

fn patience(ms: u64) {
    LIMITS.set(Some(Limits { bus: Duration::from_millis(ms), portal: Duration::from_millis(ms), soon: NOW }));
}

fn filters() -> Vec<Filter> {
    let f = |label: &str, patterns: &[&str]| Filter { label: label.into(), patterns: patterns.iter().map(|p| p.to_string()).collect() };
    vec![f("PNG (*.png)", &["*.png"]), f("JPEG (*.jpg *.jpeg)", &["*.jpg", "*.jpeg"]), f("All files (*.*)", &["*.*"])]
}

fn open_in(folder: &Path) -> Ask {
    Ask::Open { title: "Open image".into(), folder: folder.into(), filters: filters() }
}

fn save_as(start: PathBuf, chosen: usize) -> Ask {
    Ask::Save { title: "Save as".into(), start, filters: filters(), chosen }
}

/// The window's messages until the question has its answer.
fn wait(win: Win) -> Answer {
    let mut said = None;
    assert!(
        win.run(LONG, || {
            said = said.take().or_else(|| answer(win));
            said.is_some()
        }),
        "no answer"
    );
    assert!(answer(win).is_none(), "it comes once");
    said.unwrap()
}

fn asked(win: Win, question: &Ask) -> Answer {
    assert_eq!(ask(win, question), Answer::Later);
    wait(win)
}

fn file(path: impl Into<PathBuf>, filter: usize) -> Answer {
    Answer::File { path: path.into(), filter }
}

/// The box that is up now, if one is.
fn up() -> Option<Win> {
    Some(BOX.with_borrow(|b| b.1)).filter(|b| b.there())
}

/// The window's messages until a box is up.
fn a_box(win: Win) -> Win {
    let mut at = None;
    assert!(win.run(LONG, || {
        assert!(answer(win).is_none());
        at = up();
        at.is_some()
    }));
    at.unwrap()
}

fn press(win: Win, key: Key) {
    win.hear(Event::Key { key, mods: Mods::default(), repeat: false });
}

/// What the box over `win` says, once it is there; then OK is pressed.
fn told(win: Win) -> String {
    let b = a_box(win);
    let words = BOX.with_borrow(|b| b.0.clone());
    press(b, Key::Enter);
    assert_eq!(wait(win), Answer::Cancelled);
    assert!(up().is_none());
    words
}

#[test]
fn a_file_is_chosen() {
    let Some(desk) = Desktop::start("chosen", ALL) else { return };
    let win = Win::open((400, 300), 96);
    // The filter picked, another one, none said. (What the portal calls it is ours.)
    desk.next(NOW, Does::Pick(b"a.png".to_vec(), Some(0)));
    desk.next(NOW, Does::Pick(b"b.jpg".to_vec(), Some(1)));
    desk.next(NOW, Does::Pick(b"c".to_vec(), None));
    let folder = Path::new("/tmp/some folder");
    assert_eq!(asked(win, &open_in(folder)), file("/tmp/some folder/a.png", 0));
    assert_eq!(asked(win, &open_in(folder)), file("/tmp/some folder/b.jpg", 1));
    assert_eq!(asked(win, &open_in(folder)), file("/tmp/some folder/c", 0));
    let png = ("PNG (*.png)".to_string(), vec!["*.[pP][nN][gG]".to_string()]);
    let jpg = ("JPEG (*.jpg *.jpeg)".to_string(), vec!["*.[jJ][pP][gG]".to_string(), "*.[jJ][pP][eE][gG]".to_string()]);
    let all = ("All files (*.*)".to_string(), vec!["*".to_string()]);
    let got = Got {
        member: "OpenFile".into(),
        title: "Open image".into(),
        modal: true,
        folder: Some(b"/tmp/some folder".to_vec()),
        filters: vec![png.clone(), jpg.clone(), all],
        filter: Some(png),
        ..Default::default()
    };
    assert_eq!(desk.state().got, [got.clone(), got.clone(), got.clone()]);
    desk.state().got.clear();

    // To save: the name offered, its filter first. A folder that isn't said from
    // the root on isn't said at all.
    desk.next(NOW, Does::Pick(b"new.jpg".to_vec(), Some(1)));
    assert_eq!(asked(win, &save_as("/tmp/some folder/old.jpg".into(), 1)), file("/tmp/some folder/new.jpg", 1));
    desk.next(NOW, Does::Pick(b"/tmp/x.png".to_vec(), None));
    assert_eq!(asked(win, &save_as("old.png".into(), 9)), file("/tmp/x.png", 9));
    let save = Got { member: "SaveFile".into(), title: "Save as".into(), name: Some("old.jpg".into()), filter: Some(jpg), ..got };
    let bare = Got { name: Some("old.png".into()), folder: None, filter: None, ..save.clone() };
    assert_eq!(desk.state().got, [save, bare]);
}

/// Closed by the user: no words. An end that comes as soon as the portal has
/// answered was no user's, however long it took to answer; a later one may have been.
#[test]
fn none_is_chosen() {
    let Some(desk) = Desktop::start("none", ALL) else { return };
    let win = Win::open((400, 300), 96);
    patience(20_000);
    let question = open_in(Path::new("/tmp"));
    for (n, says) in [(1, Answer::Cancelled), (2, Answer::Ended), (3, Answer::Ended)] {
        desk.next(NOW, Does::End(n));
        assert_eq!(asked(win, &question), says, "{n}");
    }
    LIMITS.set(Some(Limits { soon: LONG, ..Default::default() }));
    desk.next(NOW, Does::End(1));
    assert_eq!(asked(win, &question), Answer::Cancelled);
    // (The bus had to start it: longer than an end is "soon".)
    LIMITS.set(Some(Limits { soon: Duration::from_secs(1), ..Default::default() }));
    for slow in [0, 1200] {
        desk.state().slow = Duration::from_millis(slow);
        desk.next(NOW, Does::End(2));
        assert_eq!(ask(win, &question), Answer::Later);
        assert!(told(win).contains("xdg-desktop-portal"), "{slow}");
    }
    desk.state().slow = NOW;
    // As it ships: the dialog's program ends with the dialog open.
    LIMITS.set(None);
    for late in [350, 1000] {
        desk.next(Duration::from_millis(late), Does::End(2));
        assert_eq!(asked(win, &question), Answer::Ended, "{late}");
    }
    assert!(up().is_none());
}

/// Every way there can be no dialog: what the user reads, with the way round it.
#[test]
fn there_is_no_dialog() {
    let win = Win::open((400, 300), 96);
    let (open, save) = (open_in(Path::new("/tmp")), save_as("/tmp/a.png".into(), 0));
    let says = |question: &Ask, what: &str| {
        assert_eq!(ask(win, question), Answer::Later);
        let words = told(win);
        let way = if matches!(question, Ask::Save { .. }) { format!("{} convert picture.jpg picture.png", crate::words::program()) } else { "Drop a picture on this window".into() };
        assert!(words.contains(what) && words.contains(&way), "{words}");
    };
    // No bus: nothing is named, nothing is there, or no bus is.
    let dir = std::env::temp_dir().join(format!("dfv-nobus-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("file"), b"x").unwrap();
    for at in [None, Some("unix:path=/nowhere/bus".into()), Some(format!("tcp:host=x;unix:path={}/file", dir.display())), Some("rubbish".into())] {
        TEST_BUS.set(at.map(Into::into));
        says(&open, "no session bus");
        says(&save, "no session bus");
    }
    // One that says nothing, and one that talks nonsense.
    let quiet = UnixListener::bind(dir.join("quiet")).unwrap();
    TEST_BUS.set(Some(format!("unix:path={}/quiet", dir.display()).into()));
    patience(200);
    says(&open, "doesn't answer");
    let talks = std::thread::spawn(move || {
        for words in ["OK 1234\r\nAGREE_UNIX_FD\r\nnonsense from here on, and more of it than a head has", "REJECTED\r\n", "\u{ff}\u{ff}"] {
            // (The first one waiting is the question from before.)
            let mut s = quiet.accept().unwrap().0;
            let _ = s.write_all(words.as_bytes());
            if words.starts_with("OK") {
                let mut s = quiet.accept().unwrap().0;
                let _ = s.write_all(words.as_bytes());
                std::thread::sleep(Duration::from_millis(300));
            }
        }
    });
    patience(5000);
    says(&open, "can't be read");
    says(&open, "no session bus");
    says(&open, "no session bus");
    talks.join().unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    // A bus with nobody on it who does it.
    let Some(mut desk) = Desktop::start("nobody", &[]) else { return };
    says(&open, "xdg-desktop-portal");
    // A portal that refuses, that has no file dialog, that doesn't answer or not in
    // time, that says something else.
    desk.serve(ONLY_PORTAL);
    desk.next(NOW, Does::Refuse("org.freedesktop.portal.Error.NotAllowed"));
    says(&open, "can't be opened: Not today.\n");
    desk.next(NOW, Does::Refuse("org.freedesktop.DBus.Error.UnknownMethod"));
    says(&save, "xdg-desktop-portal");
    patience(200);
    desk.next(NOW, Does::Mute);
    says(&open, "doesn't answer");
    patience(20_000);
    desk.next(NOW, Does::Odd);
    says(&open, "can't be read");
    let odd = [vec![], vec![""], vec!["/tmp/a"], vec!["file:relative"], vec!["file://host"], vec!["http://a/b"], vec!["file:///a%00b"], vec!["file:///a%4"], vec!["file:///%+1"], vec!["file:///%zz"]];
    for uris in odd {
        desk.next(NOW, Does::Uris(uris.iter().map(|u| u.to_string()).collect()));
        says(&open, "can't be read");
    }
    // It goes: before it has answered, with its dialog open, and the bus with it.
    desk.next(NOW, Does::DieFirst);
    says(&open, "has gone");
    desk.serve(ONLY_PORTAL);
    desk.next(Duration::from_millis(50), Does::Die);
    says(&save, "has gone");
    desk.serve(ONLY_PORTAL);
    desk.next(NOW, Does::Open);
    assert_eq!(ask(win, &open), Answer::Later);
    assert!(win.run(LONG, || desk.state().got.len() > 16 && desk.state().does.is_empty()));
    desk.kill();
    assert!(told(win).contains("has gone"));
}

/// The window lives while the question is open: it draws, it opens what was
/// chosen when that comes after three seconds, and it can give the question up.
#[test]
fn the_window_lives_meanwhile() {
    let Some(desk) = Desktop::start("lives", ALL) else { return };
    let dir = pictures("lives", &[("a.tif", 40, 30, [200, 30, 40]), ("b.tif", 40, 30, [20, 180, 60])]);
    let v = Viewer::open(Some(dir.join("a.tif")), (640, 480));
    let win = v.win;
    v.until_shown("a.tif");
    win.seen(|s| s.real = true);
    let ctrl_o = || app_events::key(win, Key::Char('o'), Mods { ctrl: true, shift: false }, false);
    let asks = |n: usize| assert!(win.run(LONG, || desk.state().got.len() == n), "asked");

    desk.next(Duration::from_secs(3), Does::Pick(b"b.tif".to_vec(), Some(0)));
    let began = Instant::now();
    ctrl_o();
    let (mut turns, mut paints, mut longest, mut last) = (0, win.seen(|s| s.paints), NOW, Instant::now());
    let before = paints;
    v.until("the picture chosen", |a| {
        longest = longest.max(last.elapsed());
        last = Instant::now();
        turns += 1;
        a.picture.as_ref().is_some_and(|p| p.store.header().path.ends_with("b.tif")) || {
            // Something to draw each time it was drawn.
            let now = win.seen(|s| s.paints);
            if now != paints || turns == 1 {
                paints = now;
                win.invalidate(None);
            }
            false
        }
    });
    assert!(began.elapsed() >= Duration::from_secs(3));
    // (Loosely: a PC with fifteen busy programs pauses by itself.)
    assert!(paints - before > 100 && longest < Duration::from_millis(500), "{} paints, {longest:?} at most between two turns", paints - before);
    eprintln!("3 s with the dialog open: {} paints, {:.1} ms at most between two turns", paints - before, longest.as_secs_f64() * 1e3);
    assert_eq!(desk.state().got[0].folder.as_deref(), Some(std::os::unix::ffi::OsStrExt::as_bytes(dir.as_os_str())));
    v.until_shown("b.tif");

    // It hears nothing else: no key, no wheel, no click; not even asked to.
    desk.next(NOW, Does::Open);
    ctrl_o();
    asks(2);
    let view = v.app(|a| a.view);
    assert!(!app_events::key(win, Key::Char('1'), Mods::default(), false) && !app_events::key(win, Key::PageDown, Mods::default(), false));
    app_events::wheel(win, 300, 200, 120, Mods::default());
    ctrl_o();
    assert_eq!(v.app(|a| (a.view, a.modal, a.chrome.texts.msg.contains("Esc here closes it"))), (view, true, true));
    // Esc gives it up: the dialog goes, the window is itself again.
    assert!(app_events::key(win, Key::Escape, Mods::default(), false));
    v.until("given up", |a| !a.modal);
    assert!(win.run(LONG, || desk.state().closed == 1));
    assert!(!v.app(|a| a.chrome.texts.msg.contains("Esc here")));
    assert!(app_events::key(win, Key::Char('1'), Mods::default(), false));

    // Without a dialog: the words, and a picture dropped on the window ends those.
    desk.next(NOW, Does::Refuse("org.freedesktop.DBus.Error.ServiceUnknown"));
    ctrl_o();
    let b = a_box_of(win);
    app_events::dropped(vec![dir.join("a.tif")]);
    v.until_shown("a.tif");
    assert!(win.run(LONG, || !b.there()));

    // Closed with the dialog open: it goes first, then the window.
    desk.next(NOW, Does::Open);
    ctrl_o();
    asks(4);
    win.close();
    win.run(LONG, || false);
    assert!(win.seen(|s| s.closed));
    let end = Instant::now() + LONG;
    while desk.state().closed < 2 && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(desk.state().closed, 2);
    v.end(dir);
}

/// (As `a_box`, with a viewer that takes the answers itself.)
fn a_box_of(win: Win) -> Win {
    let mut at = None;
    assert!(win.run(LONG, || {
        at = up();
        at.is_some()
    }));
    at.unwrap()
}

/// A name without an ending gets its filter's. What that makes may be there already.
#[test]
fn endings_and_replacing() {
    let Some(desk) = Desktop::start("replace", ALL) else { return };
    let win = Win::open((400, 300), 96);
    let dir = desk.dir.join("pictures");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("there.png"), b"x").unwrap();
    let question = save_as(dir.join("shot.png"), 0);
    let typed = |name: &str, filter: Option<usize>| desk.next(NOW, Does::Pick(name.into(), filter));
    for (name, filter, makes, picked) in [
        ("new", Some(0), "new.png", 0),
        ("new", Some(1), "new.jpg", 1),
        ("new", Some(2), "new.png", 0), // (the portal's third has other words: the one it began with)
        ("a.b", Some(0), "a.b", 0),
        ("there.png", Some(0), "there.png", 0), // (the dialog has asked)
        (".hidden", Some(0), ".hidden.png", 0),
        // Another filter was picked, and the name still has the first one's ending.
        ("shot.png", Some(1), "shot.jpg", 1),
        ("other.x.PNG", Some(1), "other.x.jpg", 1),
        ("shot.jpeg", Some(1), "shot.jpeg", 1),
        ("shot.webp", Some(1), "shot.webp", 1),
    ] {
        typed(name, filter);
        assert_eq!(asked(win, &question), file(dir.join(makes), picked), "{name}");
    }
    // Three seconds later, the window's messages going on meanwhile.
    desk.next(Duration::from_secs(3), Does::Pick(b"late".to_vec(), Some(0)));
    let (began, mut turns) = (Instant::now(), 0);
    assert_eq!(ask(win, &question), Answer::Later);
    let mut said = None;
    assert!(win.run(LONG, || {
        turns += 1;
        said = answer(win);
        said.is_some()
    }));
    assert_eq!(said, Some(file(dir.join("late.png"), 0)));
    assert!(began.elapsed() >= Duration::from_secs(3) && turns > 100);
    // Every file: no ending.
    typed("new", None);
    assert_eq!(asked(win, &save_as(dir.join("x"), 2)), file(dir.join("new"), 2));

    // The new ending makes a name that is there: asked about, and "No" goes on from it.
    std::fs::write(dir.join("shot.jpg"), b"x").unwrap();
    desk.state().got.clear();
    typed("shot.png", Some(1));
    typed("shot.jpg", Some(1));
    assert_eq!(ask(win, &question), Answer::Later);
    let b = a_box(win);
    assert_eq!(BOX.with_borrow(|b| b.0.clone()), "shot.jpg already exists.\nDo you want to replace it?");
    press(b, Key::Char('n'));
    assert_eq!(wait(win), file(dir.join("shot.jpg"), 1));
    let again = desk.state().got[1].clone();
    assert_eq!((again.name.as_deref(), again.filter.unwrap().0.as_str()), (Some("shot.jpg"), "JPEG (*.jpg *.jpeg)"));

    // Yes; the box's close button; No: another name.
    typed("there", Some(0));
    assert_eq!(ask(win, &question), Answer::Later);
    let b = a_box(win);
    assert_eq!(BOX.with_borrow(|b| b.0.clone()), "there.png already exists.\nDo you want to replace it?");
    press(b, Key::Char('y'));
    assert_eq!(wait(win), file(dir.join("there.png"), 0));
    typed("there", Some(0));
    assert_eq!(ask(win, &question), Answer::Later);
    a_box(win).close();
    assert_eq!(wait(win), Answer::Cancelled);
    desk.state().got.clear();
    typed("there", Some(0));
    typed("other", Some(1));
    assert_eq!(ask(win, &question), Answer::Later);
    press(a_box(win), Key::Char('n'));
    assert_eq!(wait(win), file(dir.join("other.jpg"), 1));
    let names: Vec<_> = desk.state().got.iter().map(|g| (g.name.clone().unwrap(), g.folder.clone().unwrap())).collect();
    let folder = dir.into_os_string().into_vec();
    assert_eq!(names, [("shot.png".to_string(), folder.clone()), ("there.png".to_string(), folder)]);
}

/// Which names get another ending with another filter.
#[test]
fn the_filter_and_the_ending() {
    let of = |name: &str, first: usize, then: usize| {
        let made = ending(&save_as("/a/x".into(), first), &Path::new("/a").join(name), then);
        made.map(|p| p.strip_prefix("/a").unwrap().to_string_lossy().into_owned())
    };
    // (0 PNG, 1 JPEG with two endings, 2 every file.)
    assert_eq!(of("s.JPEG", 1, 0).as_deref(), Some("s.png"));
    assert_eq!(of("s.jpg.png", 0, 1).as_deref(), Some("s.jpg.jpg"));
    for (name, first, then) in [("s.png", 0, 0), ("s.png", 0, 2), ("s.png", 2, 0), ("s.gif", 2, 0), ("s.png", 1, 0), ("s.png", 9, 1), ("s.png", 0, 9), ("s", 0, 2), ("s.", 0, 1)] {
        assert_eq!(of(name, first, then), None, "{name} {first} {then}");
    }
    // Bytes that are no text stay.
    let odd = PathBuf::from(std::ffi::OsString::from_vec(b"/a/\xff\xfe.png".to_vec()));
    assert_eq!(ending(&save_as("/a/x".into(), 0), &odd, 1).unwrap().into_os_string().into_vec(), b"/a/\xff\xfe.jpg");
}

/// The status line says that the system's dialog is open while it is, and nothing
/// of it while a box is up: one that a tool asks for, one that follows the dialog.
#[test]
fn what_the_status_line_says() {
    use crate::viewer::asked::tests::{question, Asks};
    let Some(desk) = Desktop::start("line", ALL) else { return };
    let dir = pictures("line", &[("a.tif", 40, 30, [200, 30, 40])]);
    std::fs::write(dir.join("there.png"), b"x").unwrap();
    let v = Viewer::open(Some(dir.join("a.tif")), (640, 480));
    let win = v.win;
    v.until_shown("a.tif");
    win.seen(|s| s.real = true);
    let line = || v.app(|a| a.chrome.texts.msg.clone());
    let before = line();
    let tool = Asks::default();
    v.app(|a| a.open_tool(Box::new(tool.clone())));
    let asks = |what: Ask| {
        tool.0.borrow_mut().0 = vec![what];
        win.post(crate::viewer::os::Msg::Tool);
    };
    let says = |what: &str| v.until(what, |a| a.chrome.texts.msg == what);
    let told = || {
        v.until("the tool is told", |_| !tool.0.borrow().1.is_empty());
        std::mem::take(&mut tool.0.borrow_mut().1)
    };
    let open = "The system's file dialog is open.  Esc here closes it.";

    // A question of its own.
    asks(question());
    let b = a_box_of(win);
    assert_eq!(line(), before);
    press(b, Key::Enter);
    assert_eq!((told(), line()), (vec!["Yes".to_string()], before.clone()));

    // The dialog; its name is there; the dialog again; none can be had; the line is as before.
    desk.next(Duration::from_millis(100), Does::Pick(b"there".to_vec(), Some(0)));
    desk.next(Duration::from_millis(100), Does::Refuse("org.freedesktop.portal.Error.Failed"));
    asks(save_as(dir.join("a.png"), 0));
    says(open);
    let b = a_box_of(win);
    assert_eq!(line(), before);
    desk.state().slow = Duration::from_millis(200);
    press(b, Key::Char('n'));
    says(open);
    let b = a_box_of(win);
    assert!(BOX.with_borrow(|b| b.0.contains("Not today")));
    assert_eq!(line(), before);
    press(b, Key::Enter);
    assert_eq!((told(), line()), (vec!["Cancelled".to_string()], before));
    desk.state().slow = NOW;

    // It goes by itself: the tool has no file, the user a line and no box.
    desk.next(Duration::from_millis(400), Does::End(2));
    asks(save_as(dir.join("a.png"), 0));
    says(open);
    assert_eq!(told(), ["Cancelled"]);
    assert_eq!((line().as_str(), up().is_none()), ("The system's file dialog ended without a file.", true));
    v.end(dir);
}

/// The boxes: what each key and button answers.
#[test]
fn boxes() {
    let win = Win::open((400, 300), 96);
    let question = |buttons| Ask::Message { title: "Deep Field Viewer".into(), text: "Can't open a.png:\nIt isn't a picture.".into(), buttons, error: true };
    for (buttons, key, says) in [
        (Buttons::Ok, Key::Enter, Answer::Cancelled),
        (Buttons::Ok, Key::Escape, Answer::Cancelled),
        (Buttons::YesNo, Key::Enter, Answer::Yes),
        (Buttons::YesNo, Key::Char('y'), Answer::Yes),
        (Buttons::YesNo, Key::Char('N'), Answer::No),
        (Buttons::YesNo, Key::Escape, Answer::Cancelled),
    ] {
        assert_eq!(ask(win, &question(buttons)), Answer::Later);
        let b = a_box(win);
        assert_eq!(b.title_now(), "Deep Field Viewer");
        // Held from before it came: no answer. A key that says nothing neither.
        b.hear(Event::Key { key: Key::Enter, mods: Mods::default(), repeat: true });
        press(b, Key::Char('q'));
        assert!(!win.run(Duration::from_millis(20), || answer(win).is_some()));
        press(b, key);
        assert_eq!(wait(win), says, "{buttons:?} {key:?}");
    }
    // Tab to "No", then Enter; a click on it.
    assert_eq!(ask(win, &question(Buttons::YesNo)), Answer::Later);
    let b = a_box(win);
    press(b, Key::Tab);
    press(b, Key::Enter);
    assert_eq!(wait(win), Answer::No);
    assert_eq!(ask(win, &question(Buttons::YesNo)), Answer::Later);
    let b = a_box(win);
    assert!(win.run(LONG, || b.seen(|s| s.shown.is_some())));
    let (w, h) = b.client();
    assert!((260..=560).contains(&w) && (60..200).contains(&h), "{w} x {h}");
    // (Its buttons are in the corner to the right, "No" the last.)
    let at = (w - 20, h - 20);
    for what in [Pointer::Move, Pointer::Press, Pointer::Release] {
        b.hear(Event::Pointer { what, x: at.0, y: at.1, mods: Mods::default() });
    }
    assert_eq!(wait(win), Answer::No);

    // Given up while it is up: it goes. A second question waits for nobody.
    assert_eq!(ask(win, &question(Buttons::YesNo)), Answer::Later);
    let b = a_box(win);
    assert_eq!(ask(win, &question(Buttons::Ok)), Answer::Cancelled);
    give_up(win);
    assert_eq!(wait(win), Answer::Cancelled);
    win.run(Duration::from_millis(50), || false);
    assert!(!b.there());
}

/// A thousand names of every byte there is: through the open dialog and the save
/// dialog and back, the folder's name too.
#[test]
fn a_thousand_names() {
    let Some(desk) = Desktop::start("names", ALL) else { return };
    let win = Win::open((400, 300), 96);
    let began = Instant::now();
    let all = names();
    assert_eq!(all.len(), 1000);
    for (i, name) in all.iter().enumerate() {
        let folder = PathBuf::from(std::ffi::OsString::from_vec([b"/tmp/dfv ", &all[(i + 500) % 1000][..]].concat()));
        let whole = folder.join(std::ffi::OsString::from_vec(name.clone()));
        desk.next(NOW, Does::Pick(name.clone(), None));
        assert_eq!(asked(win, &open_in(&folder)), file(&whole, 0), "{name:?}");
        // (The last filter: no ending is added.)
        desk.next(NOW, Does::Pick(name.clone(), None));
        assert_eq!(asked(win, &save_as(whole.clone(), 2)), file(&whole, 2), "{name:?}");
        let got = std::mem::take(&mut desk.state().got);
        let bytes = folder.into_os_string().into_vec();
        assert!(got.iter().all(|g| g.folder.as_ref() == Some(&bytes)));
        assert_eq!(got[1].name.as_deref(), Some(&*String::from_utf8_lossy(name)));
        assert_eq!(last(&whole), name);
        // Our own URIs, read by somebody else.
        let uri = bus::uri(&whole);
        assert_eq!(strictly(&uri), whole.clone().into_os_string().into_vec());
        assert_eq!(bus::path(&uri), Some(whole.clone()));
        assert_eq!(bus::path(&by_glib(&strictly(&uri))), Some(whole));
    }
    eprintln!("2,000 questions in {:.1} s", began.elapsed().as_secs_f64());
}

/// Two hundred questions, ended in every way: no thread stays, and no open file.
#[test]
fn nothing_is_left_behind() {
    if !alone("viewer::os::dialogs::tests::nothing_is_left_behind") {
        return;
    }
    let Some(desk) = Desktop::start("left", ALL) else { return };
    let win = Win::open((400, 300), 96);
    patience(20_000);
    // (By its title: one given up at once may reach the portal after the next.)
    let does = [Does::Pick(b"a".to_vec(), None), Does::End(1), Does::Refuse("org.freedesktop.DBus.Error.Failed"), Does::Open, Does::Uris(vec![])];
    desk.state().titled = does.into_iter().enumerate().map(|(i, d)| (i.to_string(), d)).collect();
    let round = |n: usize| {
        for i in 0..n {
            let title = (i % 5).to_string();
            let question = if i % 2 == 0 {
                Ask::Open { title, folder: "/tmp".into(), filters: filters() }
            } else {
                Ask::Save { title, start: "/tmp/a.png".into(), filters: filters(), chosen: 0 }
            };
            assert_eq!(ask(win, &question), Answer::Later);
            if i % 5 == 3 {
                // (Sometimes before the portal has even heard of it.)
                win.run(Duration::from_millis(i as u64 % 4), || false);
                give_up(win);
            }
            if [2, 4].contains(&(i % 5)) {
                press(a_box(win), Key::Enter);
            }
            wait(win);
        }
        let end = Instant::now() + LONG;
        while held().1 > 3 && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
        held()
    };
    let before = round(10);
    let after = round(200);
    assert_eq!(before, after, "files and threads");
    eprintln!("files and threads after 10 questions and after 200 more: {before:?} {after:?}");
}

fn there(all: &[&str]) -> Addresses {
    Addresses(all.iter().map(|a| a.as_bytes().to_vec()).collect())
}

/// Where the bus is.
#[test]
fn addresses_as_they_are_written() {
    let of = |named: Option<&str>, runtime: Option<&str>| format!("{:?}", Addresses::of(named.map(Into::into), runtime.map(Into::into)));
    let are = |all: &[&str]| format!("{:?}", there(all));
    assert_eq!(of(None, None), are(&[]));
    assert_eq!(of(Some(""), Some("/run/user/1000")), are(&["/run/user/1000/bus"]));
    assert_eq!(of(Some("unix:path=/run/user/1000/bus,guid=12"), Some("/x")), are(&["/run/user/1000/bus"]));
    assert_eq!(of(Some("tcp:host=a,port=1;unix:abstract=/tmp/dbus-A%2cb%3b;unix:path=/b"), None), are(&["\0/tmp/dbus-A,b;", "/b"]));
    assert_eq!(of(Some("unix:runtime=yes"), Some("/run/u")), are(&["/run/u/bus"]));
    assert_eq!(of(Some("autolaunch:;unix:path=%4;unix:path"), None), are(&[]));
}

/// An abstract socket, as some desktops still have it.
#[test]
fn a_bus_without_a_file() {
    use std::os::linux::net::SocketAddrExt;
    let name = format!("dfv-abstract-{}", std::process::id());
    let at = std::os::unix::net::SocketAddr::from_abstract_name(&name).unwrap();
    let listens = UnixListener::bind_addr(&at).unwrap();
    let joins = std::thread::spawn(move || bus::Bus::session(&there(&[&format!("\0{name}")]), None, LONG).err());
    let (mut s, mut said) = (listens.accept().unwrap().0, [0; 14]);
    std::io::Read::read_exact(&mut s, &mut said).unwrap();
    assert_eq!(&said, b"\0AUTH EXTERNAL");
    drop(s);
    assert_eq!(joins.join().unwrap(), Some(Why::NoBus));
}

/// Damaged messages: refused or read, never a crash, never more memory than they are long.
#[test]
fn damaged_messages() {
    let mut o = Out::default();
    o.u32(0);
    o.array(8, |o| {
        o.entry("uris", "as", |o| o.array(4, |o| o.str("file:///a")));
        o.entry("odd", "(ya{s(vat)}ad)", |o| {
            o.pad(8);
            o.0.push(7);
            o.array(8, |o| {
                o.pad(8);
                o.str("k");
                o.pad(8);
                o.signature("g");
                o.signature("a{sv}");
                o.array(8, |o| o.0.extend([0; 16]));
            });
            o.array(8, |o| o.0.extend([0; 8]));
        });
        o.entry("current_filter", "(sa(us))", |o| {
            o.pad(8);
            o.str("PNG (*.png)");
            o.array(8, |_| ());
        });
    });
    let whole = bus::written(&bus::Head { kind: bus::SIGNAL, path: "/a", interface: "a.b", member: "Response", signature: "ua{sv}", ..Default::default() }, 1, &o.0, false);
    let read = |data: &[u8]| -> Option<String> {
        let n = Message::length(data)?.ok()?;
        let m = Message::read(data.get(..n)?.to_vec())?;
        portal::response(&m, &filters()).map(|r| format!("{r:?}"))
    };
    assert_eq!(read(&whole).as_deref(), Some("(0, Some(\"/a\"), Some(0))"));
    let mut seed = 7u32;
    let mut next = |n: usize| {
        seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        (seed >> 8) as usize % n
    };
    let mut right = 0;
    for i in 0..200_000 {
        let mut data = whole.clone();
        for _ in 0..1 + i % 3 {
            let at = next(data.len());
            data[at] = if i % 2 == 0 { next(256) as u8 } else { data[at].wrapping_add(next(3) as u8) };
        }
        data.truncate(if i % 5 == 0 { next(data.len() + 1) } else { data.len() });
        right += read(&data).is_some() as u32;
    }
    assert!(right > 1000, "{right}");
    // Deeper than anybody means it, and a type without an end.
    for signature in ["v".repeat(250), "(".repeat(250), "a".repeat(250), "a{s".into(), "()".into(), "a".into(), "z".into()] {
        assert_eq!(bus::reader(&[0; 4096]).skip(&signature), if signature.starts_with('v') { Some(()) } else { None }, "{signature}");
    }
    let mut deep = Out::default();
    for _ in 0..1000 {
        deep.signature("v");
    }
    assert_eq!(bus::reader(&deep.0).skip("v"), None);
}

/// An open file goes with a call, and it is that file.
#[test]
fn an_open_file_goes_along() {
    use std::os::fd::AsFd;
    use std::os::unix::net::UnixStream;
    let (a, b) = UnixStream::pair().unwrap();
    let me = std::fs::File::open("/proc/self/exe").unwrap();
    assert_eq!(bus::send_with(&a, b"hello", me.as_fd()).unwrap(), 5);
    let (mut some, mut files) = ([0u8; 16], Default::default());
    assert_eq!(read_with(&b, &mut some, &mut files).unwrap(), 5);
    assert_eq!(&some[..5], b"hello");
    let got = std::fs::File::from(files.pop_front().expect("the file"));
    assert_eq!(which(got.metadata().unwrap()), which(me.metadata().unwrap()));
}

mod wayland;
