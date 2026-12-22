//! "Show in folder" and "Open result" on Linux and macOS, by the system's own
//! programs for it. Each may take a while: not for the window's thread.
//!
//! On Linux the folder is opened without the file selected: that takes a call
//! over D-Bus (`org.freedesktop.FileManager1.ShowItems`), for which there is no
//! library here.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use dfv_engine::sys::words;

const OPEN: &str = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };

/// Open the file's folder, on macOS with the file selected. (One that has gone
/// since: the folder alone.) Else the reason.
pub fn reveal(path: &Path) -> Result<(), String> {
    run(folder(path)?)
}

fn folder(path: &Path) -> Result<Command, String> {
    let path = whole(path);
    let there = std::fs::symlink_metadata(&path);
    let mut start = Command::new(OPEN);
    if cfg!(target_os = "macos") && there.is_ok() {
        start.arg("-R").arg(path);
        return Ok(start);
    }
    match path.parent().filter(|folder| folder.is_dir()) {
        Some(folder) => start.arg(folder),
        None => return Err(there.err().map_or("it has no folder".into(), |e| words(&e))),
    };
    Ok(start)
}

/// Open the file in another window of this program.
pub fn open_in_viewer(path: &Path) -> Result<(), String> {
    run(viewer(path)?)
}

fn viewer(path: &Path) -> Result<Command, String> {
    std::fs::metadata(path).map_err(|e| words(&e))?;
    let mut start = Command::new(std::env::current_exe().map_err(|e| words(&e))?);
    start.arg(whole(path));
    Ok(start)
}

/// Open the file with the program the user has chosen for its kind.
pub fn open_with_default(path: &Path) -> Result<(), String> {
    std::fs::metadata(path).map_err(|e| words(&e))?;
    let mut start = Command::new(OPEN);
    start.arg(whole(path));
    run(start)
}

/// From the root on: no name is taken for a switch then.
fn whole(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.into())
}

/// Start it. One that gives up within a second or two says so; one that is still
/// there then is what was wanted, or waits for that.
fn run(mut start: Command) -> Result<(), String> {
    let name = start.get_program().to_string_lossy().into_owned();
    let quiet = start.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    let mut child = quiet.spawn().map_err(|e| format!("{name}: {}", words(&e)))?;
    for _ in 0..40 {
        match child.try_wait() {
            Ok(Some(end)) if end.success() => return Ok(()),
            Ok(Some(end)) => return Err(format!("{name} ended with {end}")),
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(words(&e)),
        }
    }
    // (Or it would stay in the system's list, ended, until this program does.)
    let _ = std::thread::Builder::new().name("dfv-reap".into()).spawn(move || child.wait());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(c: &Command) -> Vec<String> {
        let text = |s: &std::ffi::OsStr| s.to_string_lossy().into_owned();
        std::iter::once(text(c.get_program())).chain(c.get_args().map(text)).collect()
    }

    /// What would be started. (Nothing is: each would open a window.)
    #[test]
    fn what_is_started() {
        let dir = std::env::temp_dir().join(format!("dfv-reveal-{}, a", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (file, shown) = (dir.join("-a picture.png"), dir.to_string_lossy().into_owned());
        std::fs::write(&file, b"x").unwrap();
        let name = file.to_string_lossy().into_owned();
        let says = if cfg!(target_os = "macos") { vec!["open", "-R", &name] } else { vec!["xdg-open", &shown] };
        assert_eq!(line(&folder(&file).unwrap()), says);
        let me = std::env::current_exe().unwrap().to_string_lossy().into_owned();
        assert_eq!(line(&viewer(&file).unwrap()), [&*me, &name]);

        // The file has gone, then its folder too.
        std::fs::remove_file(&file).unwrap();
        assert_eq!(line(&folder(&file).unwrap()), [OPEN, &shown]);
        std::fs::remove_dir(&dir).unwrap();
        let gone = "No such file or directory";
        assert_eq!([reveal(&file), open_in_viewer(&file), open_with_default(&file)].map(Result::unwrap_err), [gone; 3]);
    }

    /// What comes of a program: it ends well, badly, not soon, or isn't there.
    #[test]
    fn what_comes_of_it() {
        assert_eq!(run(Command::new("true")), Ok(()));
        assert!(run(Command::new("false")).unwrap_err().starts_with("false ended with "));
        assert_eq!(run(Command::new("dfv-no-such-program")).unwrap_err(), "dfv-no-such-program: No such file or directory");
        let mut long = Command::new("sleep");
        long.arg("3");
        assert_eq!(run(long), Ok(()));
    }
}
