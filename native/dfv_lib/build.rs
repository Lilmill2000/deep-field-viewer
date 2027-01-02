//! The library's own name, which programs linked with it look for, and on Linux that it
//! stays once it is loaded (elsewhere `host::stay` sees to that).

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    match std::env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("linux") => {
            println!("cargo:rustc-cdylib-link-arg=-Wl,-soname,libdeepfield.so.1");
            println!("cargo:rustc-cdylib-link-arg=-Wl,-z,nodelete");
        }
        Ok("macos") => {
            println!("cargo:rustc-cdylib-link-arg=-Wl,-install_name,@rpath/libdeepfield.1.dylib");
            println!("cargo:rustc-cdylib-link-arg=-Wl,-compatibility_version,1.0.0,-current_version,1.0.0");
        }
        _ => {}
    }
}
