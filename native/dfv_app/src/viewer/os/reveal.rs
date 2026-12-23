//! "Show in folder" and "Open result" on Windows. Each may take a while (a
//! drive that sleeps, a slow program): not for the window's thread.

use std::ffi::{c_void, OsString};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use dfv_engine::paths::short_path;
use windows::core::PCWSTR;

use crate::viewer::lazy::{OLE32, SHELL32};

/// Open the file's folder with the file selected. (One that has gone since:
/// the folder alone.) Else the system's words.
pub fn reveal(path: &Path) -> Result<(), String> {
    explorer(path).and_then(|mut c| c.spawn()).map(drop).map_err(|e| words(&e))
}

fn explorer(path: &Path) -> io::Result<Command> {
    let path = short_path(path);
    let root = std::env::var_os("SystemRoot").map_or_else(|| r"C:\Windows".into(), PathBuf::from);
    let mut start = Command::new(root.join("explorer.exe"));
    // (In quotes of its own: a comma in a name ends the argument else. No name
    // has quotes in it.)
    let mut say = OsString::new();
    let mut quoted = |before: &str, path: &Path| {
        say.push(before);
        say.push("\"");
        say.push(path);
        say.push("\"");
    };
    match std::fs::symlink_metadata(&path) {
        Ok(_) => quoted("/select,", &path),
        Err(gone) => match path.parent().filter(|folder| folder.is_dir()) {
            Some(folder) => quoted("", folder),
            None => return Err(gone),
        },
    }
    start.raw_arg(say);
    Ok(start)
}

/// Open the file in another window of this program.
pub fn open_in_viewer(path: &Path) -> Result<(), String> {
    viewer(path).and_then(|mut c| c.spawn()).map(drop).map_err(|e| words(&e))
}

fn viewer(path: &Path) -> io::Result<Command> {
    std::fs::metadata(path)?;
    let mut start = Command::new(std::env::current_exe()?);
    start.arg(path);
    Ok(start)
}

/// `SHELLEXECUTEINFOW`. (The `windows` crate has it behind a feature nothing
/// else needs.)
#[repr(C)]
struct Info {
    size: u32,
    mask: u32,
    window: *mut c_void,
    verb: PCWSTR,
    file: PCWSTR,
    parameters: PCWSTR,
    folder: PCWSTR,
    show: i32,
    instance: *mut c_void,
    id_list: *mut c_void,
    class: PCWSTR,
    key: *mut c_void,
    hot_key: u32,
    icon: *mut c_void,
    process: *mut c_void,
}

/// Open the file with the program the user has chosen for its kind.
pub fn open_with_default(path: &Path) -> Result<(), String> {
    type Initialize = unsafe extern "system" fn(*const c_void, u32) -> i32;
    type Uninitialize = unsafe extern "system" fn();
    type Execute = unsafe extern "system" fn(*mut Info) -> i32;
    /// It is over when the call is; no box of its own; a window as usual.
    const NO_ASYNC: u32 = 0x100;
    const NO_UI: u32 = 0x400;
    const SHOW_NORMAL: i32 = 1;
    let missing = || "a part of it is missing".to_string();
    let execute = SHELL32.proc(b"ShellExecuteExW\0").ok_or_else(missing)?;
    let com = (OLE32.proc(b"CoInitializeEx\0").ok_or_else(missing)?, OLE32.proc(b"CoUninitialize\0").ok_or_else(missing)?);
    let file: Vec<u16> = short_path(path).as_os_str().encode_wide().chain(Some(0)).collect();
    let null = PCWSTR::null();
    let mut info = Info {
        size: std::mem::size_of::<Info>() as u32,
        mask: NO_ASYNC | NO_UI,
        window: std::ptr::null_mut(),
        verb: null,
        file: PCWSTR(file.as_ptr()),
        parameters: null,
        folder: null,
        show: SHOW_NORMAL,
        instance: std::ptr::null_mut(),
        id_list: std::ptr::null_mut(),
        class: null,
        key: std::ptr::null_mut(),
        hot_key: 0,
        icon: std::ptr::null_mut(),
        process: std::ptr::null_mut(),
    };
    // SAFETY: the documented signatures of the three functions; `info` and the
    // NUL-terminated path live until the call is over. COM is started on this
    // thread (2: in an apartment, as the shell wants it) and, if it was, ended.
    unsafe {
        let (start, end): (Initialize, Uninitialize) = (std::mem::transmute(com.0), std::mem::transmute(com.1));
        let execute: Execute = std::mem::transmute(execute);
        let started = start(std::ptr::null(), 2) >= 0;
        let done = if execute(&mut info) != 0 { Ok(()) } else { Err(io::Error::last_os_error()) };
        if started {
            end();
        }
        done.map_err(|e| words(&e))
    }
}

/// The system's words for a failure, as Python has them: without number and stop.
fn words(e: &io::Error) -> String {
    let all = e.to_string();
    let said = all.rsplit_once(" (os error ").map_or(&*all, |(said, _)| said);
    said.trim_end().trim_end_matches('.').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(c: &Command) -> (String, Vec<String>) {
        let text = |s: &std::ffi::OsStr| s.to_string_lossy().into_owned();
        (text(c.get_program()), c.get_args().map(text).collect())
    }

    /// What would be started. (Nothing is: each would open a window.)
    #[test]
    fn what_is_started() {
        let dir = std::env::temp_dir().join(format!("dfv-reveal-{}, a", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a picture, 50% \u{2033}.png");
        std::fs::write(&file, b"x").unwrap();
        let (program, says) = line(&explorer(&file).unwrap());
        assert!(program.to_lowercase().ends_with(r"\windows\explorer.exe") && Path::new(&program).is_file(), "{program}");
        assert_eq!(says, [format!("/select,\"{}\"", file.display())]);
        let long = PathBuf::from(format!(r"\\?\{}", file.display()));
        assert_eq!(line(&explorer(&long).unwrap()).1, says, "explorer knows no long names");
        let (program, says) = line(&viewer(&file).unwrap());
        assert_eq!((program.into(), says), (std::env::current_exe().unwrap(), vec![file.to_string_lossy().into_owned()]));

        // The file has gone, then its folder too.
        std::fs::remove_file(&file).unwrap();
        assert_eq!(line(&explorer(&file).unwrap()).1, [format!("\"{}\"", dir.display())]);
        std::fs::remove_dir(&dir).unwrap();
        // (In the PC's language.)
        let why = |code| words(&io::Error::from_raw_os_error(code));
        assert_eq!(reveal(&file), Err(why(3)));
        assert_eq!(open_in_viewer(&file), Err(why(3)));
        assert!(!why(3).is_empty() && !why(3).ends_with('.') && !why(3).contains("os error"), "{}", why(3));
    }

    /// Windows itself is asked only for what can't be opened.
    #[test]
    fn a_file_that_is_not_there() {
        assert_eq!(std::mem::size_of::<Info>(), 112);
        let gone = std::env::temp_dir().join(format!("dfv-no-such-{}.pdf", std::process::id()));
        let why = open_with_default(&gone).unwrap_err();
        assert_eq!(why, words(&io::Error::from_raw_os_error(2)));
    }
}
