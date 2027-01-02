//! `dfv_app.exe`: Deep Field Viewer, native. Started with nothing, or with one
//! lone file name, it is the viewer window (PHASE3_DESIGN.md §2.1); anything
//! else is the command line of PHASE2_DESIGN.md: `convert`, `decode --raw`,
//! `info`, `formats`, `thumbnails`.
//!
//! A Windows-subsystem program, so that the viewer opens without a console
//! window; `console::attach` gives the command line its output (§2.5). The
//! viewer attaches no console and sets up nothing of the command line.
//!
//! Exit codes (§2.6): 0 done, 1 the picture could not be opened, read or
//! saved, 2 usage error, 3 not yet, 4 cancelled, 5 there is no screen to show
//! a window on (Linux and macOS).

#![windows_subsystem = "windows"]

mod args;
mod batch;
mod book;
mod cmd_convert;
mod cmd_decode;
mod cmd_formats;
mod cmd_info;
mod cmd_thumbnails;
mod console;
mod files;
mod find;
mod names;
mod shared;
#[cfg(test)]
#[path = "../../dfv_engine/tests/common/tries.rs"]
mod tries;
// (Elsewhere what the tools ask of the system is filled in one by one.)
#[cfg_attr(not(windows), allow(dead_code, unused_imports))]
mod viewer;
mod words;

use std::io::Write;

use args::Command;
use dfv_engine::Budget;
use dfv_jobs::exit::{EXIT_CANCELLED, EXIT_DONE, EXIT_FAILED, EXIT_USAGE};
use dfv_jobs::{gate, json, trace};

/// Memory that isn't there: large requests are refused, small ones never (PHASE6_DESIGN 3).
/// (The unit tests on Linux and macOS have the one of dfv_engine/tests/common/job_linux.rs, which asks this one.)
#[cfg(any(windows, not(test)))]
#[global_allocator]
static ALLOC: dfv_engine::sys::alloc::Alloc = dfv_engine::sys::alloc::Alloc;

#[cfg(target_os = "linux")]
#[used]
#[link_section = ".init_array"]
static BEFORE_RUST: extern "C" fn() = dfv_engine::sys::before_rust;

/// (What runs before `main` runs in the order of these names, the last one first: `sys::windows::before_rust`.)
#[cfg(all(windows, target_arch = "x86_64", target_env = "gnu", not(test)))]
#[used]
#[link_section = ".ctors.65535"]
static BEFORE_RUST: extern "C" fn() = dfv_engine::sys::before_rust;

#[cfg(unix)]
pub const EXIT_NO_WINDOW: i32 = 5;

/// A line on stdout. A closed or missing stream is not an error.
fn say(text: &str) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{text}");
}

/// A line on stderr.
fn tell(text: &str) {
    let _ = std::io::stderr().write_all(format!("{text}\n").as_bytes());
}

/// The command's work; with `--trace`, its JSON line goes last on stdout,
/// whatever the exit code.
fn traced(cmd: &str, on: bool, trace: &mut trace::Trace, work: impl FnOnce(&mut trace::Trace) -> i32) -> i32 {
    let code = work(trace);
    if on {
        // Notes and errors on stderr come out before the trace line.
        let _ = std::io::stderr().flush();
        say(&trace.line(cmd, code));
    }
    code
}

fn run(trace: &mut trace::Trace, args: Vec<std::ffi::OsString>) -> i32 {
    match args::parse(args) {
        // Handled by `main` before the command line is set up.
        Ok(Command::View(_)) => EXIT_USAGE,
        Ok(Command::Help) => {
            let mut out = std::io::stdout().lock();
            let _ = out.write_all(words::help().as_bytes());
            EXIT_DONE
        }
        Ok(Command::Version) => {
            say(&words::version());
            EXIT_DONE
        }
        Err(usage) => {
            tell(&usage.text());
            EXIT_USAGE
        }
        Ok(Command::Convert(c)) => traced("convert", c.trace, trace, |t| cmd_convert::run(&c, Budget::now(), t)),
        Ok(Command::Batch(b)) => traced("convert", b.each.trace, trace, |t| batch::run(&b, t)),
        Ok(Command::Decode(d)) => traced("decode", d.trace, trace, |t| cmd_decode::run(&d, t)),
        Ok(Command::Info(i)) => traced("info", i.trace, trace, |t| cmd_info::run(&i, t)),
        Ok(Command::Formats { json }) => cmd_formats::run(json),
        Ok(Command::Thumbnails(t)) => cmd_thumbnails::run(t.word, t.all_users, t.test_hive.as_deref()),
    }
}

/// The viewer window, with the file named if one was.
fn view(path: Option<std::ffi::OsString>) -> i32 {
    viewer::run(path.map(std::path::PathBuf::from))
}

fn main() {
    if !dfv_engine::sys::guard() {
        tell(dfv_engine::messages::NO_MEMORY_START);
        std::process::exit(EXIT_FAILED);
    }
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    if let Some(Command::View(path)) = args::viewer(&args) {
        leave(view(path));
    }
    let mut trace = trace::Trace::begin();
    console::attach();
    console::catch_ctrl_c();
    console::follow_helper();
    #[cfg(windows)]
    let switches = matches!(args::parse(args.clone()), Ok(Command::Thumbnails(_)));
    let code = run(&mut trace, args);
    #[cfg(windows)]
    if switches {
        cmd_thumbnails::leave(code);
    }
    leave(code)
}

/// The program ends with `code`. Where a thread is still at work it stops where it is: on Linux
/// and macOS `exit` first takes down what the C++ libraries have set up, also under a thread
/// that is just loading one, and that ends in a crash (libheif, asked for by the thread that
/// reads ahead: one of 200 random lives of the window in run 51958491430). Everything
/// that is to be kept has been written by now.
fn leave(code: i32) -> ! {
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    #[cfg(unix)]
    {
        viewer::test_socket_gone();
        // SAFETY: ends the process, and does nothing else.
        unsafe { libc::_exit(code) }
    }
    #[cfg(not(unix))]
    std::process::exit(code)
}
