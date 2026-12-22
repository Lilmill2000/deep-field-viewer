//! Links the C and C++ libraries that `native\build_app.ps1 -Deps` built
//! (PHASE5_DESIGN 3.3) into whatever uses the engine: all static, so the exe
//! needs no DLL beyond Windows' own and `msvcrt.dll`.
//!
//! Which libraries, and in which versions, is read from
//! `third_party/sources.toml`; each must stand built in
//! `third_party/out/<name>-<version>/` from the very archives named there
//! (its `built.txt` says from which). Nothing is built or downloaded here.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::{env, fs};

/// Each source and the libraries it gives, users before what they use: GNU
/// ld takes from a library only what was asked for before it was named. The
/// names start with dfv_ so that WinLibs' own libwebp, liblzma and brotli
/// can never be taken by mistake.
const LIBRARIES: &[(&str, &[&str])] = &[
    ("dav1d", &["dfv_dav1d"]),
    (
        "libjxl",
        &["dfv_jxl_shim", "dfv_jxl", "dfv_jxl_cms", "dfv_hwy_shim", "dfv_hwy", "dfv_brotlienc", "dfv_brotlidec", "dfv_brotlicommon"],
    ),
    ("libwebp", &["dfv_webp", "dfv_sharpyuv"]),
    ("libaom", &["dfv_aom"]),
    ("openjpeg", &["dfv_openjp2"]),
    ("xz", &["dfv_lzma"]),
];

/// The C++ runtime of libjxl and highway, and the threads of libstdc++ and
/// libaom, from the GCC that built them.
const RUNTIME: &[&str] = &["stdc++", "winpthread"];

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
    panic!("\n\n{what}\nRun native\\build_app.ps1 -Deps to build the C and C++ libraries.\n");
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
    println!("cargo:rerun-if-changed=build.rs");
    let third_party = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("..").join("third_party");
    let list = third_party.join("sources.toml");
    println!("cargo:rerun-if-changed={}", list.display());
    let target = env::var("TARGET").unwrap_or_default();
    if target != "x86_64-pc-windows-gnu" {
        // Another system, or Microsoft's toolchain: the libraries are GCC's
        // for 64-bit Windows. The engine can be checked there (native.yml
        // does), but not linked.
        println!(
            "cargo:warning=no C and C++ libraries are linked for {target}: native/build_app.ps1 -Deps builds them for \
             x86_64-pc-windows-gnu only"
        );
        return;
    }
    let sources = sources(&fs::read_to_string(&list).expect("third_party/sources.toml"));
    let out = third_party.join("out");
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
    // For the tests alone (tests/cxx_probe.rs); nothing is linked from it here.
    check(&out.join("probe"), &["dfv_probe_cxx"], &sources);
    println!("cargo:rustc-link-search=native={}", out.join("probe").join("lib").display());
    for lib in RUNTIME {
        println!("cargo:rustc-link-lib=static:-bundle={lib}");
    }
}
