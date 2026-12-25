//! AppKit's panels, made with all they are to show and not shown: a test can't press
//! their buttons, and a runner has no user. (What a person has to try is in
//! PHASE6_DESIGN 4.1, "As built, P6-L4".)
//!
//! They can be made on the program's first thread only, which the tests' own `main`
//! keeps for itself: so this is done before it, in a process of its own.

use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};

use super::*;

const THERE: &str = "DFV_TEST_PANELS";
/// The child's answer where the system gives no panel.
const NONE_GIVEN: i32 = 3;

/// Called by the system before `main`, on the first thread, in every process of the
/// tests: it does nothing but in the one that asks for it.
#[used]
#[link_section = "__DATA,__mod_init_func"]
static BEFORE_MAIN: extern "C" fn() = {
    extern "C" fn before_main() {
        if std::env::var_os(THERE).is_some() {
            let made = std::panic::catch_unwind(panels);
            std::process::exit(match made {
                Ok(true) => 0,
                Ok(false) => NONE_GIVEN,
                Err(_) => 1,
            });
        }
    }
    before_main
};

#[test]
fn the_panels_can_be_made() {
    // (A file panel is a program of the system's own. Where that doesn't answer, as on an
    // Intel runner, AppKit waits for a minute and gives none, or stands still in making an
    // alert: a second try, and then there is nothing here to look at.)
    if !made_within(Duration::from_secs(90)) && !made_within(Duration::from_secs(90)) {
        println!("AppKit makes no panels on this Mac: skipped");
    }
}

/// Whether they were made; not: the system gives none, or AppKit doesn't come to an end.
/// (Standing still anywhere else is a fault of ours.)
fn made_within(most: Duration) -> bool {
    let me = std::env::current_exe().unwrap();
    let mut start = std::process::Command::new(me);
    start.env(THERE, "1").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let (began, mut child) = (Instant::now(), start.spawn().unwrap());
    while child.try_wait().unwrap().is_none() && began.elapsed() < most {
        std::thread::sleep(Duration::from_millis(50));
    }
    let late = child.try_wait().unwrap().is_none();
    let mut in_appkit = false;
    if late {
        if let Ok(stood) = std::process::Command::new("sample").args([&child.id().to_string(), "1", "-mayDie"]).output() {
            let stood = String::from_utf8_lossy(&stood.stdout).into_owned();
            // (The first thread is told first, and that is where the panels are made.)
            let first = stood.split_once("Call graph:").map_or("", |s| s.1);
            in_appkit = first.split(" Thread_").nth(1).is_some_and(|t| t.contains("(in AppKit)"));
            println!("{}", stood.lines().take(70).collect::<Vec<_>>().join("\n"));
        }
        child.kill().unwrap();
    }
    let out = child.wait_with_output().unwrap();
    let said = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
    println!("after {:?}: {said}", began.elapsed());
    assert!(!late || in_appkit, "not at an end after {most:?}: {said}");
    if late {
        return false;
    }
    if out.status.code() == Some(NONE_GIVEN) {
        return false;
    }
    assert!(out.status.success() && said.contains("panels made"), "{:?}: {said}", out.status);
    true
}

/// False: the system gives no panel.
fn panels() -> bool {
    let main = MainThreadMarker::new().expect("the first thread");
    // (Said as it goes: a slow Mac may not come to the end.)
    let began = Instant::now();
    let _app = objc2_app_kit::NSApplication::sharedApplication(main);
    println!("AppKit after {:?}", began.elapsed());
    let f = |label: &str, patterns: &[&str]| Filter { label: label.into(), patterns: patterns.iter().map(|p| p.to_string()).collect() };
    let filters = vec![f("PNG (*.png)", &["*.png"]), f("JPEG (*.jpg *.jpeg)", &["*.jpg", "*.jpeg"]), f("All files (*.*)", &["*.*"])];
    #[allow(deprecated)]
    let types = |p: &NSSavePanel| p.allowedFileTypes().map(|t| (0..t.count()).map(|i| t.objectAtIndex(i).to_string()).collect::<Vec<_>>());
    let tmp = std::env::temp_dir();

    let open = Ask::Open { title: "Open image".into(), folder: tmp.clone(), filters: filters.clone() };
    let Some((panel, picks)) = panel(&open, main) else { return false };
    println!("a panel to open after {:?}", began.elapsed());
    assert_eq!((picks.picked(), types(&panel)), (0, Some(vec!["png".to_string()])));
    assert!(panel.downcast_ref::<NSOpenPanel>().is_some_and(|p| p.canChooseFiles() && !p.canChooseDirectories()));
    let (folders, _) = super::panel(&Ask::Folder { title: "Folder".into(), folder: tmp.clone() }, main).expect("a panel for a folder");
    assert!(folders.downcast_ref::<NSOpenPanel>().is_some_and(|p| !p.canChooseFiles() && p.canChooseDirectories()) && types(&folders).is_none());
    // Another kind is picked: the panel follows; every file has no ending.
    let list = picks.ivars().list.clone();
    assert_eq!(list.numberOfItems(), 3);
    for (n, says) in [(1, Some(vec!["jpg".to_string(), "jpeg".into()])), (2, None), (0, Some(vec!["png".into()]))] {
        list.selectItemAtIndex(n);
        // SAFETY: the action it was given, by its own hand.
        assert!(unsafe { list.sendAction_to(list.action(), list.target().as_deref()) });
        assert_eq!((picks.picked(), types(&panel)), (n as usize, says));
    }

    let save = Ask::Save { title: "Save as".into(), start: tmp.join("a picture.jpg"), filters, chosen: 1 };
    let Some((save_panel, picks)) = super::panel(&save, main) else { return false };
    assert_eq!((picks.picked(), types(&save_panel)), (1, Some(vec!["jpg".to_string(), "jpeg".into()])));
    assert_eq!(save_panel.nameFieldStringValue().to_string(), "a picture.jpg");

    let two = alert("Save", "Really?\nIt is gone then.", Buttons::YesNo, main);
    let words = |b: &NSAlert| (0..b.buttons().count()).map(|i| b.buttons().objectAtIndex(i).title().to_string()).collect::<Vec<_>>();
    assert_eq!((words(&two), two.messageText().to_string(), two.informativeText().to_string()), (vec!["Yes".to_string(), "No".into()], "Really?".into(), "It is gone then.".into()));
    assert_eq!(words(&alert("a", "b", Buttons::Ok, main)), ["OK"]);

    // Without a window nothing is shown, and it is said.
    assert!(window(Owner::None).is_none() && window(Owner::AppKit(std::ptr::null_mut())).is_none());
    let _: PathBuf = tmp;
    println!("panels made");
    true
}
