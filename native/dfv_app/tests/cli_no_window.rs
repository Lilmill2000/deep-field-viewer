//! Until item L1 brings the window to Linux and macOS, a start without a
//! command says so in one line and ends with a code of its own; the commands
//! work as ever. L1 takes this file away.
#![cfg(unix)]

use std::process::Command;

#[test]
fn a_start_without_a_command_says_there_is_no_window() {
    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_dfv_app")).args(args).output().expect("dfv_app runs");
        (out.status.code(), String::from_utf8(out.stdout).unwrap(), String::from_utf8(out.stderr).unwrap())
    };
    let line = "The window isn't built for this system yet; the commands work (see --help).\n";
    for args in [&[][..], &["picture.jpg"]] {
        assert_eq!(run(args), (Some(5), String::new(), line.into()), "{args:?}");
    }
    let (code, out, _) = run(&["--help"]);
    assert_eq!(code, Some(0));
    assert!(out.contains("convert") && out.contains("info"), "{out}");
}
