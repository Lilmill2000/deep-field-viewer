//! What Windows shows of the two programs (P6-R2, PHASE6_DESIGN 7.4), part of
//! `build.rs`: name and version, from `Cargo.toml`, in both, and the icon in the
//! program. (An icon doesn't fit into the console helper's size.) GNU `windres`
//! makes the object from it; WinLibs has it beside its gcc, and llvm-mingw its own
//! for Windows on Arm.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs};

/// The program's icon, by its number (`viewer/taskbar.rs`).
const ICON: u16 = 1;

#[allow(dead_code)] // (the Explorer's DLL has only `object`: dfv_thumbs/build.rs)
pub fn link() {
    for (bin, file, about, icon) in [
        ("dfv_app", "Deep Field Viewer.exe", "Deep Field Viewer", format!("{ICON} ICON \"icon.ico\"\n")),
        ("dfv_console", "Deep Field Viewer.com", "Deep Field Viewer, for the command line", String::new()),
    ] {
        if let Some(object) = object(bin, file, about, &icon) {
            println!("cargo:rustc-link-arg-bin={bin}={}", object.display());
        }
    }
}

/// The object to link into `bin`, which is shipped as `file`. None: not for this system, or only looked at.
pub fn object(bin: &str, file: &str, about: &str, icon: &str) -> Option<PathBuf> {
    println!("cargo:rerun-if-changed=../dfv_app/resource.rs");
    println!("cargo:rerun-if-changed=../../icon.ico");
    let windres = match env::var("TARGET").as_deref() {
        Ok("x86_64-pc-windows-gnu") => "windres",
        Ok("aarch64-pc-windows-gnullvm") => "aarch64-w64-mingw32-windres",
        _ => return None,
    };
    if env::var_os("DFV_CHECK_ONLY").is_some() {
        return None;
    }
    let version = env::var("CARGO_PKG_VERSION").unwrap();
    let mut numbers: Vec<&str> = version.split(|c: char| !c.is_ascii_digit()).take(3).collect();
    numbers.push("0");
    let numbers = numbers.join(",");
    let out = env::var("OUT_DIR").unwrap();
    let out = Path::new(&out);
    fs::copy("../../icon.ico", out.join("icon.ico")).expect("icon.ico at the top of the repository");
    let kind = if file.ends_with(".dll") { 2 } else { 1 };
    let script = format!(
        r#"{icon}1 VERSIONINFO
FILEVERSION {numbers}
PRODUCTVERSION {numbers}
FILEFLAGSMASK 0x3f
FILEOS 0x40004
FILETYPE {kind}
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "CompanyName", "Lilmill2000"
      VALUE "FileDescription", "{about}"
      VALUE "FileVersion", "{version}"
      VALUE "InternalName", "{bin}"
      VALUE "LegalCopyright", "MIT License"
      VALUE "OriginalFilename", "{file}"
      VALUE "ProductName", "Deep Field Viewer"
      VALUE "ProductVersion", "{version}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#
    );
    fs::write(out.join(format!("{bin}.rc")), script).unwrap();
    // (By short names, in the folder itself: windres' preprocessor breaks a path at a space.)
    let made = Command::new(windres).current_dir(out).args([&format!("{bin}.rc"), "-O", "coff", "-o", &format!("{bin}.res.o")]).output();
    match made {
        Ok(o) if o.status.success() => Some(out.join(format!("{bin}.res.o"))),
        Ok(o) => panic!("{windres}: {}", String::from_utf8_lossy(&o.stderr)),
        Err(e) => panic!("{windres} (WinLibs' mingw64\\bin or llvm-mingw\\bin; native\\build_app.ps1 -Env puts it on PATH): {e}"),
    }
}
