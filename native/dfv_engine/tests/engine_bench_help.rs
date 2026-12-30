//! T1: engine_bench exists and prints its usage.

use std::process::Command;

fn bench() -> Command {
    Command::new(env!("CARGO_BIN_EXE_engine_bench"))
}

#[test]
fn help_prints_the_usage_and_succeeds() {
    for flag in ["--help", "-h"] {
        let out = bench().arg(flag).output().expect("engine_bench runs");
        assert!(out.status.success(), "{flag}: {:?}", out.status);
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(text.contains("Usage:"), "{text}");
        for option in ["--runs N", "--warmup N", "--threads N", "--ram BYTES", "--dump OUT.raw",
                       "--no-check", "--label NAME", "--folder DIR", "--webp-stages", "--raw-stages", "--frames"] {
            assert!(text.contains(option), "{option} missing from:\n{text}");
        }
    }
}

#[test]
fn no_arguments_prints_the_usage_and_fails() {
    let out = bench().output().expect("engine_bench runs");
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8(out.stdout).unwrap().contains("Usage:"));
}
