//! Linux without a screen (over ssh, in a container): the viewer says so in one
//! line and ends with a code of its own, whatever is wrong with the screen's
//! server, and at once; the commands work as ever.
#![cfg(target_os = "linux")]

use std::process::Command;
use std::time::{Duration, Instant};

/// (exit code, stdout, stderr) with these of the screen's variables set and no others.
fn run(args: &[&str], screen: &[(&str, &str)]) -> (Option<i32>, String, String) {
    let mut c = Command::new(env!("CARGO_BIN_EXE_dfv_app"));
    ["DISPLAY", "WAYLAND_DISPLAY", "WAYLAND_SOCKET"].iter().for_each(|v| {
        c.env_remove(v);
    });
    let begun = Instant::now();
    let out = c.args(args).envs(screen.iter().copied()).output().expect("dfv_app runs");
    assert!(begun.elapsed() < Duration::from_secs(10), "{args:?} {screen:?}");
    (out.status.code(), String::from_utf8(out.stdout).unwrap(), String::from_utf8(out.stderr).unwrap())
}

#[test]
fn a_start_without_a_screen_says_so() {
    let nobody = [("DISPLAY", ":7654"), ("WAYLAND_DISPLAY", "nobody-is-here")];
    for screen in [&[][..], &nobody[..1], &nobody[1..], &nobody, &[("DISPLAY", ""), ("WAYLAND_DISPLAY", "")]] {
        for args in [&[][..], &["picture.jpg"]] {
            let (code, out, err) = run(args, screen);
            assert_eq!((code, out.as_str(), err.lines().count()), (Some(5), "", 1), "{args:?} {screen:?}: {err}");
            assert!(err.contains("there is no screen here") && err.contains("--help") && !err.contains(".rs"), "{err}");
        }
    }
    let (code, out, _) = run(&["--help"], &[]);
    assert_eq!(code, Some(0));
    assert!(out.contains("convert") && out.contains("info"), "{out}");
}
