//! "Show in folder", "Open result" and another window of the viewer, on Linux and
//! macOS. Each may take a while: not for the window's thread. `Err`: why it
//! couldn't be, for the user.
//!
//! No shell is ever asked, and a file's name can't be taken for anything else: it
//! goes as one argument that begins with `file:///`, every byte that isn't a plain
//! letter or digit written as `%41`, or over D-Bus as that, or as the open file.
//!
//! **Linux.** The folder with the file picked: the file manager over D-Bus
//! (`org.freedesktop.FileManager1`), which every large desktop's has. Else the
//! folder alone: `xdg-open`, else the portal (which picks the file if it can). A
//! file with its own program: `xdg-open` first, which knows what the user has
//! chosen; the portal asks the user each time at first. **macOS.** `NSWorkspace`
//! does both.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use dfv_engine::sys::words;

/// Open the file's folder with the file picked. (One that has gone since: the
/// folder alone.)
pub fn reveal(path: &Path) -> Result<(), String> {
    let path = whole(path);
    let there = std::fs::symlink_metadata(&path);
    let folder = path.parent().filter(|f| f.is_dir());
    match (there, folder) {
        (Ok(_), Some(folder)) => system::reveal(&path, folder),
        (Err(_), Some(folder)) => system::open_folder(folder),
        (Ok(_), None) => Err("it has no folder".into()),
        (Err(e), None) => Err(words(&e)),
    }
}

/// Open the file with the program the user has chosen for its kind.
pub fn open_with_default(path: &Path) -> Result<(), String> {
    std::fs::metadata(path).map_err(|e| words(&e))?;
    system::open(&whole(path))
}

/// Open the file in another window of this program.
pub fn open_in_viewer(path: &Path) -> Result<(), String> {
    run(viewer(path)?)
}

fn viewer(path: &Path) -> Result<Command, String> {
    std::fs::metadata(path).map_err(|e| words(&e))?;
    let me = std::env::current_exe().map_err(|e| words(&e))?;
    let from = |name| std::env::var_os(name).map(PathBuf::from);
    let mut start = Command::new(to_start(me, from("APPDIR"), from("APPIMAGE")));
    start.arg(whole(path));
    Ok(start)
}

/// The program to start for one more window: this one, or the AppImage it came out
/// of (P6-R3). That one's files are there only as long as the process it began with,
/// and a window started from them would fall when the first is closed.
fn to_start(me: PathBuf, dir: Option<PathBuf>, image: Option<PathBuf>) -> PathBuf {
    match (dir, image) {
        // (Another program's AppImage may have started us: then we don't lie in it.)
        (Some(dir), Some(image)) if !dir.as_os_str().is_empty() && me.starts_with(&dir) => image,
        _ => me,
    }
}

/// From the root on: no name is taken for a switch then.
fn whole(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.into())
}

/// The programs started that hadn't ended when `run` came back. (One that has
/// ended stays in the system's list until it is asked for.)
static STARTED: Mutex<Vec<Child>> = Mutex::new(Vec::new());

/// Start it. One that gives up within two seconds says so; one that is still there
/// then is what was wanted, or waits for that.
fn run(mut start: Command) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    let mut all = STARTED.lock().unwrap_or_else(|p| p.into_inner());
    all.retain_mut(|c| matches!(c.try_wait(), Ok(None)));
    drop(all);
    let name = start.get_program().to_string_lossy().into_owned();
    start.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    // (Ctrl+C in the terminal the viewer was started from is not for it, and no
    // disk stays in use because of it.)
    let mut child = start.process_group(0).current_dir("/").spawn().map_err(|e| format!("{name}: {}", words(&e)))?;
    let end = Instant::now() + Duration::from_secs(2);
    loop {
        match child.try_wait() {
            Ok(Some(end)) if end.success() => return Ok(()),
            Ok(Some(end)) => return Err(format!("{name} ended with {end}")),
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(20)),
            Ok(None) => break,
            Err(e) => return Err(words(&e)),
        }
    }
    STARTED.lock().unwrap_or_else(|p| p.into_inner()).push(child);
    Ok(())
}

#[cfg(target_os = "linux")]
mod system {
    use std::fs::File;
    use std::os::fd::AsFd;
    use std::os::unix::fs::OpenOptionsExt;

    use super::super::dialogs::bus::{addresses, uri, Bus, Head, Out, Why};
    use super::*;

    const BUS_LIMIT: Duration = Duration::from_secs(5);
    /// Until the file manager says that it has done it: it may have to be started.
    pub const LIMIT: Duration = Duration::from_secs(15);

    #[cfg(test)]
    thread_local! {
        /// The tests' own `xdg-open` and how long they wait. (The real one would open a window.)
        pub static TEST: std::cell::RefCell<(PathBuf, Duration)> = std::cell::RefCell::new(("/nowhere/xdg-open".into(), LIMIT));
    }

    fn limit() -> Duration {
        #[cfg(test)]
        return TEST.with_borrow(|t| t.1);
        #[cfg(not(test))]
        LIMIT
    }

    /// What is started for `path`.
    pub fn xdg_open(path: &Path) -> Command {
        #[cfg(test)]
        let mut start = Command::new(TEST.with_borrow(|t| t.0.clone()));
        #[cfg(not(test))]
        let mut start = Command::new("xdg-open");
        start.arg(uri(path));
        start
    }

    pub fn reveal(path: &Path, folder: &Path) -> Result<(), String> {
        if show(path).is_ok() {
            return Ok(());
        }
        let Err(why) = run(xdg_open(folder)) else { return Ok(()) };
        // `OpenDirectory` wants what is in the folder, not the folder: of that it would
        // open the one above. (What a link leads to is in another one, and portals
        // before the interface's version 3 don't have it.)
        let link = std::fs::symlink_metadata(path).is_ok_and(|m| m.is_symlink());
        let shown = if link { Err(Why::Nobody) } else { by_portal("OpenDirectory", path) };
        match shown {
            Err(Why::Nobody) => by_portal("OpenFile", folder),
            other => other,
        }
        .map_err(|_| why)
    }

    /// `ShowItems`: a list of files, and what a program is to be started with (nothing).
    fn show(path: &Path) -> Result<(), Why> {
        let mut bus = Bus::session(&addresses(), None, BUS_LIMIT)?;
        let mut body = Out::default();
        body.array(4, |o| o.str(&uri(path)));
        body.str("");
        let head = Head {
            to: "org.freedesktop.FileManager1",
            path: "/org/freedesktop/FileManager1",
            interface: "org.freedesktop.FileManager1",
            member: "ShowItems",
            signature: "ass",
            ..Default::default()
        };
        bus.call(&head, &body.0, None, limit()).map(drop)
    }

    pub fn open_folder(folder: &Path) -> Result<(), String> {
        open(folder)
    }

    /// (`OpenFile` takes a folder, too: its program is the file manager.)
    pub fn open(path: &Path) -> Result<(), String> {
        run(xdg_open(path)).or_else(|why| by_portal("OpenFile", path).map_err(|_| why))
    }

    /// `OpenURI`: the file itself goes over the bus, opened, so that a portal
    /// outside a sandbox needs no name. (The portal answers when it has begun; what
    /// the user then makes of its question is not the viewer's.)
    fn by_portal(member: &str, path: &Path) -> Result<(), Why> {
        let mut bus = Bus::session(&addresses(), None, BUS_LIMIT)?;
        // (A FIFO would wait for somebody to write.)
        let mut how = File::options();
        let file = how.read(true).custom_flags(libc::O_NONBLOCK).open(path).map_err(|_| Why::Nobody)?;
        let mut body = Out::default();
        body.str("");
        body.u32(0);
        body.array(8, |_| ());
        let head = Head {
            to: "org.freedesktop.portal.Desktop",
            path: "/org/freedesktop/portal/desktop",
            interface: "org.freedesktop.portal.OpenURI",
            member,
            signature: "sha{sv}",
            ..Default::default()
        };
        bus.call(&head, &body.0, Some(file.as_fd()), limit()).map(drop)
    }
}

#[cfg(target_os = "macos")]
mod system {
    use objc2::rc::autoreleasepool;
    use objc2_app_kit::NSWorkspace;
    use objc2_foundation::{NSArray, NSURL};

    use super::*;

    fn url(path: &Path) -> Result<objc2::rc::Retained<NSURL>, String> {
        let made = if path.is_dir() { NSURL::from_directory_path(path) } else { NSURL::from_file_path(path) };
        made.ok_or_else(|| "its name can't be used".into())
    }

    /// (The Finder says nothing of how it went.)
    pub fn reveal(path: &Path, _: &Path) -> Result<(), String> {
        let all = NSArray::from_retained_slice(&[url(path)?]);
        autoreleasepool(|_| NSWorkspace::sharedWorkspace().activateFileViewerSelectingURLs(&all));
        Ok(())
    }

    pub fn open_folder(folder: &Path) -> Result<(), String> {
        open(folder)
    }

    pub fn open(path: &Path) -> Result<(), String> {
        let url = url(path)?;
        if autoreleasepool(|_| NSWorkspace::sharedWorkspace().openURL(&url)) {
            return Ok(());
        }
        Err("no program is set for its kind".into())
    }
}

#[cfg(test)]
mod tests;
