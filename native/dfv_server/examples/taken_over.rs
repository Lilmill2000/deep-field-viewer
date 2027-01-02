//! A review's tool, and no part of the server: dfv-server as it is, but a picture that begins
//! with "HOSTILE" takes its worker over (tests/common/hostile.rs). native/ci/taken_over.py
//! starts it.

#[cfg(target_os = "linux")]
#[path = "../tests/common/hostile.rs"]
mod hostile;

#[cfg(target_os = "linux")]
#[global_allocator]
static ALLOC: dfv_server::worker::Alloc = dfv_server::worker::Alloc;

#[cfg(target_os = "linux")]
#[used]
#[link_section = ".init_array"]
static BEFORE_RUST: extern "C" fn() = dfv_engine::sys::before_rust;

#[cfg(target_os = "linux")]
fn main() {
    assert!(dfv_engine::sys::guard());
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let done = match args.first().and_then(|what| what.to_str()) {
        Some("worker") => dfv_server::worker::run(args[1].as_ref(), hostile::inside),
        Some("check") => dfv_server::server::check(&args[1..]),
        _ => dfv_server::server::run(&args),
    };
    if let Err(why) = done {
        eprintln!("{why}");
        std::process::exit(1);
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {}
