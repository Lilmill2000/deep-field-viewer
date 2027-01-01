//! Links the C and C++ libraries that `native\build_app.ps1 -Deps` built
//! (PHASE5_DESIGN 3.3), on Linux and macOS `third_party/build_deps.py`
//! (PHASE6_DESIGN 7.1), into whatever uses the engine: all static, so the exe
//! needs no library beyond the system's own (on Windows its DLLs and
//! `msvcrt.dll`, on Windows on Arm `ucrtbase.dll`, as api-ms-win-crt-*).
//!
//! Which libraries, and in which versions, is read from
//! `third_party/sources.toml`; each must stand built in
//! `third_party/out/<name>-<version>/` (for all but x86-64 Windows in
//! `third_party/out/<target>/<name>-<version>/`) from the very archives named
//! there (its `built.txt` says from which). Nothing is built or downloaded here.
//!
//! `DFV_CHECK_ONLY=1`: nothing is linked and no library is needed, so that
//! `cargo check` can look at the code for any target (`build_app.ps1 -Check`).

use std::collections::HashMap;
use std::path::Path;
use std::{env, fs};

/// Each source and the libraries it gives, users before what they use: GNU
/// ld takes from a library only what was asked for before it was named. The
/// names start with dfv_ so that WinLibs' own libwebp, liblzma and brotli
/// can never be taken by mistake.
const LIBRARIES: &[(&str, &[&str])] = &[
    ("dav1d", &["dfv_dav1d_shim", "dfv_dav1d"]),
    (
        "libjxl",
        &["dfv_jxl_shim", "dfv_jxl", "dfv_jxl_cms", "dfv_hwy_shim", "dfv_hwy", "dfv_brotlienc", "dfv_brotlidec", "dfv_brotlicommon"],
    ),
    ("libwebp", &["dfv_webp_shim", "dfv_webp_lossless", "dfv_webp", "dfv_sharpyuv", "dfv_webp_mem"]),
    ("libaom", &["dfv_aom_shim", "dfv_aom", "dfv_aom_mem"]),
    ("openjpeg", &["dfv_opj_shim", "dfv_openjp2"]),
    ("xz", &["dfv_lzma"]),
];

/// The targets the libraries are built for, and what those need besides: the
/// C++ runtime of libjxl and highway. From the GCC that built them on Windows
/// (with winpthreads, for libstdc++ and libaom) and on Linux, where the PC
/// may have an older one or none; macOS has its own, and only that one.
/// llvm-mingw's libc++, for Windows on Arm, holds libc++abi too; its libunwind
/// is the one rustc links there anyway, static as well.
const TARGETS: &[(&str, &[&str])] = &[
    (WINDOWS, &["static:-bundle=stdc++", "static:-bundle=winpthread"]),
    ("aarch64-pc-windows-gnullvm", &["static:-bundle=c++", "static:-bundle=winpthread"]),
    ("x86_64-unknown-linux-gnu", &["static:-bundle=stdc++"]),
    ("aarch64-unknown-linux-gnu", &["static:-bundle=stdc++"]),
    ("x86_64-apple-darwin", &["dylib=c++"]),
    ("aarch64-apple-darwin", &["dylib=c++"]),
];
const WINDOWS: &str = "x86_64-pc-windows-gnu";

struct Source {
    version: String,
    sha256: String,
}

/// `name`, `version` and `sha256` of every `[[source]]`: its values are plain
/// one-line strings, so no TOML crate is needed.
fn sources(text: &str) -> HashMap<String, Source> {
    let mut all = HashMap::new();
    for table in text.split("[[source]]").skip(1) {
        let value = |key: &str| {
            table.lines().find_map(|line| {
                let (k, v) = line.split_once('=')?;
                (k.trim() == key).then(|| v.trim().trim_matches('"').to_string())
            })
        };
        if let (Some(name), Some(version), Some(sha256)) = (value("name"), value("version"), value("sha256")) {
            all.insert(name, Source { version, sha256 });
        }
    }
    all
}

fn fail(what: &str) -> ! {
    let how = if cfg!(windows) { "native\\build_app.ps1 -Deps" } else { "python3 native/third_party/build_deps.py" };
    panic!("\n\n{what}\nRun {how} to build the C and C++ libraries.\n");
}

/// Stops unless `dir` holds the libraries, built from the archives `sources.toml` names now.
fn check(dir: &Path, libs: &[&str], sources: &HashMap<String, Source>) {
    let built = dir.join("built.txt");
    println!("cargo:rerun-if-changed={}", built.display());
    let Ok(text) = fs::read_to_string(&built) else {
        fail(&format!("{} is missing.", dir.display()));
    };
    for line in text.lines().filter_map(|l| l.strip_prefix("source ")) {
        let (name, sha256) = line.split_once(' ').unwrap_or((line, ""));
        if sources.get(name).is_none_or(|s| s.sha256 != sha256) {
            fail(&format!("{} was built from another {name} than third_party\\sources.toml names.", dir.display()));
        }
    }
    for lib in libs {
        let file = dir.join("lib").join(format!("lib{lib}.a"));
        if !file.is_file() {
            fail(&format!("{} is missing.", file.display()));
        }
    }
}

fn main() {
    println!("cargo:rerun-if-env-changed=DFV_CHECK_ONLY");
    let third_party = Path::new(&env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("..").join("third_party");
    let list = third_party.join("sources.toml");
    println!("cargo:rerun-if-changed={}", list.display());
    if env::var_os("DFV_CHECK_ONLY").is_some_and(|v| v == "1") {
        println!("cargo:warning=DFV_CHECK_ONLY=1: the C and C++ libraries are left out, so nothing can be linked");
        return;
    }
    let target = env::var("TARGET").unwrap_or_default();
    let Some((_, runtime)) = TARGETS.iter().find(|(name, _)| *name == target) else {
        // Microsoft's toolchain among them, whose linker can't take GCC's C++.
        let all: Vec<_> = TARGETS.iter().map(|(name, _)| *name).collect();
        panic!("\n\nThe C and C++ libraries are not built for {target}, only for {}.\nDFV_CHECK_ONLY=1 lets `cargo check` run without them.\n", all.join(", "));
    };
    let sources = sources(&fs::read_to_string(&list).expect("third_party/sources.toml"));
    let out = if target == WINDOWS { third_party.join("out") } else { third_party.join("out").join(&target) };
    let folder = |name: &str| {
        let version = &sources.get(name).unwrap_or_else(|| panic!("{name} is not in sources.toml")).version;
        out.join(format!("{name}-{version}"))
    };
    for (name, libs) in LIBRARIES {
        let dir = folder(name);
        check(&dir, libs, &sources);
        println!("cargo:rustc-link-search=native={}", dir.join("lib").display());
        for lib in *libs {
            // Not bundled into the rlib: each exe takes what it needs from
            // the library itself.
            println!("cargo:rustc-link-lib=static:-bundle={lib}");
        }
    }
    if target.contains("-pc-windows-gnu") {
        // (As dfv_app/build.rs, for the tests and tools that run out of memory.)
        println!("cargo:rustc-link-arg-tests=-Xlinker");
        println!("cargo:rustc-link-arg-tests=--stack=0x200000,0x20000");
        println!("cargo:rustc-link-arg-bins=-Xlinker");
        println!("cargo:rustc-link-arg-bins=--stack=0x200000,0x20000");
    }
    // For the tests alone (tests/cxx_probe.rs); nothing is linked from it here.
    check(&out.join("probe"), &["dfv_probe_cxx"], &sources);
    println!("cargo:rustc-link-search=native={}", out.join("probe").join("lib").display());
    for lib in *runtime {
        println!("cargo:rustc-link-lib={lib}");
    }
}
