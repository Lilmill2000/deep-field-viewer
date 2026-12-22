//! The C and C++ libraries built by `native\build_app.ps1 -Deps`, on Linux and
//! macOS by `third_party/build_deps.py` (PHASE5_DESIGN 3.3, PHASE6_DESIGN 7.1),
//! one file each: hand-written declarations of the few functions used, and the
//! library's own switch that holds it below AVX2 (3.4). `build.rs` links them.
//!
//! P5-3a laid the ground: what is declared here now is what the tests need to
//! show each library works. The readers and writers extend the file of the
//! library they use: dav1d P5-3 (AVIF), libjxl P5-4 and P5-12, liblzma P5-7
//! (LZMA in TIFF), OpenJPEG P5-8, libwebp P5-10, libaom P5-11.
//!
//! A struct declared here must have the layout the C compiler gives it: the
//! probes in `third_party/shim` print that layout, and `tests/clib.rs`
//! compares. Add a field that a reader sets to both.

pub mod aom;
pub mod dav1d;
pub mod jxl;
pub mod lzma;
pub mod openjpeg;
pub mod webp;

/// Hold every library that has faster code to SSE2 (`level` 1), SSE4.1 (2)
/// or AVX2 (3); any other level lifts the hold (`budget::set_cpu_level_cap`).
/// For work started afterwards, and not while libjxl is at work (see
/// `jxl::hold_simd`); libaom only before the process's first encoder (see
/// `aom::hold_simd`). Two are not held: OpenJPEG is built for SSE2 and
/// chooses nothing at run time; liblzma has no AVX2 code, but computes its
/// checksums with carry-less multiplication (with SSE4.1) where the CPU has
/// it, at every level. The levels are x86's: on Arm nothing is held.
pub fn hold_simd(level: i32) {
    if cfg!(target_arch = "x86_64") {
        dav1d::hold_simd(level);
        jxl::hold_simd(level);
        webp::hold_simd(level);
        aom::hold_simd(level);
    }
}

/// Sets a variable where the C library's `getenv` finds it: on Windows the C
/// runtime has a copy of its own, made at start-up, which
/// `std::env::set_var` does not reach. An empty value is as good as none
/// (Windows removes the variable). For the switches of 3.4 alone: they are set
/// once, before the first decode, or by a test.
pub(crate) fn set_c_env(name: &std::ffi::CStr, value: &std::ffi::CStr) {
    #[cfg(windows)]
    {
        use std::ffi::{c_char, c_int};
        extern "C" {
            fn _putenv_s(name: *const c_char, value: *const c_char) -> c_int;
        }
        // SAFETY: two NUL-terminated strings, which msvcrt copies.
        unsafe { _putenv_s(name.as_ptr(), value.as_ptr()) };
    }
    #[cfg(unix)]
    if let (Ok(name), Ok(value)) = (name.to_str(), value.to_str()) {
        // SAFETY: no other thread reads the environment now (see above).
        unsafe { crate::sys::set_env(name, value) };
    }
}
