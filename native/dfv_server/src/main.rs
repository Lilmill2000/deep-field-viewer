//! `dfv-server`: Deep Field Viewer's engine for other programs, over HTTP
//! (docs/ENGINE_DESIGN.md). Started as `dfv-server worker FOLDER` it is one of its own
//! workers. Linux only.

/// Memory that isn't there: large requests are refused, small ones never (PHASE6_DESIGN 3).
#[cfg(target_os = "linux")]
#[global_allocator]
static ALLOC: dfv_server::worker::Alloc = dfv_server::worker::Alloc;

#[cfg(target_os = "linux")]
#[used]
#[link_section = ".init_array"]
static BEFORE_RUST: extern "C" fn() = dfv_engine::sys::before_rust;

#[cfg(target_os = "linux")]
fn main() {
    use dfv_server::server;

    if !dfv_engine::sys::guard() {
        fail(dfv_engine::messages::NO_MEMORY_START);
    }
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    match args.first().and_then(|what| what.to_str()) {
        Some("worker") if args.len() == 2 => dfv_server::worker::main(args[1].as_ref()),
        Some("--help" | "-h") => print!("{}", dfv_server::config::HELP),
        Some("--version" | "-V") => println!("dfv-server {}", dfv_server::routes::VERSION),
        Some("check") => server::check(&args[1..]).unwrap_or_else(|why| fail(&why)),
        _ => server::run(&args).unwrap_or_else(|why| fail(&why)),
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {
    fail("dfv-server is for Linux only.")
}

fn fail(why: &str) -> ! {
    eprintln!("{why}");
    std::process::exit(1)
}
