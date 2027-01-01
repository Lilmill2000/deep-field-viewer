//! The stacks of the program's threads on Windows (P6-W5, PHASE6_DESIGN 3).
//!
//! A thread's stack has its addresses from the start, but Windows takes its memory
//! page by page as it grows, and ends the program when there is none left. The
//! program's file says how much is taken at the start: 128 KB here, which most
//! threads never go beyond, instead of 4. A thread that can't have it isn't
//! started, and the others do its work. It is promised, not used: no more of it is
//! in the working set. (Rust's threads take this number too; the 2 MB of addresses
//! are what the linker gives anyway.)

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    resource::link();
    if std::env::var("TARGET").is_ok_and(|target| target.contains("-pc-windows-gnu")) {
        println!("cargo:rustc-link-arg-bin=dfv_app=-Xlinker");
        println!("cargo:rustc-link-arg-bin=dfv_app=--stack=0x200000,0x20000");
    }
}

#[path = "resource.rs"]
mod resource;
