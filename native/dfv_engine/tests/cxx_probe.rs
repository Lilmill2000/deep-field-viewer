//! P5-3a: the C++ probe of PHASE5_DESIGN 3.3, a small C++ library
//! (`third_party/shim/probe_cxx.cc`, built by `build_app.ps1 -Deps` like the
//! others) linked into this Rust program. A C++ exception has to unwind and
//! be caught in C++ on every kind of thread, whichever GCC linked the
//! program. The probe catches its own. libjxl does not: without memory it
//! throws through its C functions, and the guard is ours
//! (`third_party/shim/jxl_shim.cc`; `tests/clib.rs` runs it out of memory).

use std::ffi::c_int;

// The engine brings libstdc++ and winpthreads (its build.rs).
use dfv_engine as _;

#[link(name = "dfv_probe_cxx", kind = "static", modifiers = "-bundle")]
extern "C" {
    fn dfv_probe_cxx_catch(rounds: c_int) -> c_int;
    fn dfv_probe_cxx_threads(threads: c_int, rounds: c_int) -> c_int;
    fn dfv_probe_cxx_guarded(fail: c_int) -> c_int;
    fn dfv_probe_cxx_vectors(shift: c_int) -> c_int;
}

#[test]
fn cxx_exceptions_are_caught_on_every_kind_of_thread() {
    // One test, one after the other: the probe counts the objects it leaves
    // alive over the whole process.
    // SAFETY: the probe's functions take plain numbers and catch what they throw.
    unsafe {
        assert_eq!(dfv_probe_cxx_catch(1000), 1000, "on the calling thread");
        std::thread::scope(|s| {
            let on_rust: Vec<_> = (0..8).map(|_| s.spawn(|| dfv_probe_cxx_guarded(1) + dfv_probe_cxx_guarded(0))).collect();
            assert!(on_rust.into_iter().all(|t| t.join().unwrap() == -1), "on eight of Rust's threads");
        });
        // 8 C++ threads: 200 caught on each, and one from each caught here.
        assert_eq!(dfv_probe_cxx_threads(8, 200), 8 * 200 + 8, "on C++'s own threads");
        // The same from the decode pool's threads.
        let got = dfv_core::api::pool().install(|| dfv_probe_cxx_threads(4, 50));
        assert_eq!(got, 4 * 50 + 4, "from a pool thread");
        // And Rust's own unwinding, in the same program, still works.
        let r = std::panic::catch_unwind(|| {
            assert_eq!(dfv_probe_cxx_guarded(1), -1);
            std::panic::panic_any(5i32)
        });
        assert_eq!(*r.unwrap_err().downcast::<i32>().unwrap(), 5);
        assert_eq!(dfv_probe_cxx_catch(10), 10, "and after a Rust panic");
    }
}

/// GCC puts 32-byte vectors on a stack that Windows aligns to 16 bytes
/// (GCC bug 54412); without `build_deps.py`'s assembler option this crashes.
#[test]
fn wide_vectors_by_value_survive_every_stack_position() {
    // SAFETY: as above; the probe itself asks whether the CPU has AVX2.
    let got: Vec<c_int> = (0..8).map(|shift| unsafe { dfv_probe_cxx_vectors(shift) }).collect();
    if got[0] == -1 {
        println!("SKIPPED: this CPU has no AVX2");
    }
    assert!(got.iter().all(|&g| g == got[0]), "{got:?}");
}
