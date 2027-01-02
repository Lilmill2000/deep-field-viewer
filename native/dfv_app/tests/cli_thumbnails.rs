//! `dfv_app thumbnails`, run as the program, in a registry of the test's own: a file that the
//! program is told to take for the user's and everybody's keys (`--test-hive`, cmd_thumbnails.rs).
//! The real registry is never written to: with no such file the program does nothing. What is
//! written and how it is given back: dfv_thumbs/tests/registry.rs.
#![cfg(windows)]

use std::ffi::{c_void, OsStr};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;

#[link(name = "advapi32")]
unsafe extern "system" {
    fn RegLoadAppKeyW(file: *const u16, key: *mut usize, access: u32, options: u32, _: u32) -> u32;
    fn RegCreateKeyExW(key: usize, path: *const u16, _: u32, _: *const u16, _: u32, access: u32, _: *const c_void, made: *mut usize, _: *mut u32) -> u32;
    fn RegSetValueExW(key: usize, name: *const u16, _: u32, kind: u32, data: *const u8, n: u32) -> u32;
    fn RegGetValueW(key: usize, path: *const u16, name: *const u16, flags: u32, _: *mut u32, data: *mut u8, n: *mut u32) -> u32;
    fn RegCloseKey(key: usize) -> u32;
}

const OURS: &str = "{409607BC-907D-4FB2-89CB-37ADFFFEF8F7}";
const WINDOWS: &str = "{C7657C4A-9F68-40fa-A4DF-96BC08EB3551}";
const DLL: &str = concat!("dfv_thumbs-", env!("CARGO_PKG_VERSION"), ".dll");

fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain(Some(0)).collect()
}

/// The registry file, open: one process at a time has it.
struct Hive(usize);

impl Hive {
    fn open(file: &Path) -> Hive {
        let mut key = 0;
        assert_eq!(unsafe { RegLoadAppKeyW(wide(file).as_ptr(), &mut key, 0xF_003F, 0, 0) }, 0);
        Hive(key)
    }

    fn set(&self, path: &str, value: &str) {
        let (mut key, value) = (0, wide(value));
        unsafe {
            assert_eq!(RegCreateKeyExW(self.0, wide(path).as_ptr(), 0, std::ptr::null(), 0, 0xF_003F, std::ptr::null(), &mut key, std::ptr::null_mut()), 0);
            assert_eq!(RegSetValueExW(key, std::ptr::null(), 0, 1, value.as_ptr().cast(), value.len() as u32 * 2), 0);
            RegCloseKey(key);
        }
    }

    fn get(&self, path: &str, name: &str) -> Option<String> {
        let (mut text, mut n) = ([0u16; 400], 800);
        let found = unsafe { RegGetValueW(self.0, wide(path).as_ptr(), wide(name).as_ptr(), 2, std::ptr::null_mut(), text.as_mut_ptr().cast(), &mut n) };
        (found == 0).then(|| String::from_utf16_lossy(&text[..n as usize / 2]).trim_end_matches('\0').to_string())
    }
}

impl Drop for Hive {
    fn drop(&mut self) {
        unsafe { RegCloseKey(self.0) };
    }
}

fn maker(ext: &str) -> String {
    format!(r"Software\Classes\{ext}\ShellEx\{{e357fccd-a995-4576-b01f-234630154e96}}")
}

/// A folder with the program in it, and a registry where Windows makes the pictures of .png.
struct Pc(PathBuf);

impl Pc {
    fn new(name: &str) -> Pc {
        let dir = std::env::temp_dir().join(format!("dfv-thumbnails-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::copy(env!("CARGO_BIN_EXE_dfv_app"), dir.join("dfv_app.exe")).unwrap();
        let pc = Pc(dir);
        let hive = pc.hive();
        hive.set(&format!(r"user\{}", maker(".png")), WINDOWS);
        hive.set(r"machine\Software\Classes", "");
        pc
    }

    fn hive(&self) -> Hive {
        Hive::open(&self.0.join("registry"))
    }

    fn run(&self, args: &[&str]) -> (i32, String, String) {
        let out = Command::new(self.0.join("dfv_app.exe")).arg("thumbnails").args(args).arg("--test-hive").arg(self.0.join("registry")).output().unwrap();
        let text = |b: Vec<u8>| String::from_utf8(b).unwrap();
        (out.status.code().unwrap(), text(out.stdout), text(out.stderr))
    }

    fn mode(&self, whose: &str) -> Option<String> {
        self.hive().get(&format!(r"{whose}\Software\DeepFieldViewer.Thumbnails"), "Mode")
    }
}

impl Drop for Pc {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn missing_all_and_off() {
    let pc = Pc::new("user");
    // Without the DLL nothing is written: so it is with the zip.
    let (code, out, err) = pc.run(&["all"]);
    assert!((code, out.as_str()) == (1, "") && err.contains("isn't here"), "{err}");
    assert_eq!((pc.run(&["off"]).0, pc.mode("user")), (0, None));

    std::fs::write(pc.0.join(DLL), "").unwrap();
    std::fs::write(pc.0.join("dfv_thumbs-1.9.0.dll"), "").unwrap();
    let (code, out, err) = pc.run(&["missing"]);
    assert_eq!((code, err.as_str()), (0, ""));
    assert!(out.contains(" .psd") && out.contains(" .exr") && !out.contains(" .png"), "{out}");
    assert!(pc.0.join(DLL).is_file() && !pc.0.join("dfv_thumbs-1.9.0.dll").exists());
    let of = |ext: &str| pc.hive().get(&format!(r"user\{}", maker(ext)), "");
    assert_eq!((of(".psd").as_deref(), of(".png").as_deref(), pc.mode("user").as_deref()), (Some(OURS), Some(WINDOWS), Some("missing")));
    let class = format!(r"user\Software\Classes\CLSID\{OURS}\InprocServer32");
    assert_eq!(pc.hive().get(&class, "").map(PathBuf::from), Some(pc.0.join(DLL)));

    let (code, out, _) = pc.run(&["all"]);
    assert!(code == 0 && out.contains(" .png") && out.contains(" .psd"), "{out}");
    assert_eq!((of(".png").as_deref(), pc.mode("user").as_deref()), (Some(OURS), Some("all")));

    // (The DLL isn't needed to give all back.)
    std::fs::remove_file(pc.0.join(DLL)).unwrap();
    assert_eq!(pc.run(&["off"]).0, 0);
    assert_eq!((of(".psd"), of(".png").as_deref(), pc.hive().get(&class, ""), pc.mode("user").as_deref()), (None, Some(WINDOWS), None, Some("off")));
}

/// Installed for everybody: then no single user switches.
#[test]
fn for_everybody() {
    let pc = Pc::new("everybody");
    std::fs::write(pc.0.join(DLL), "").unwrap();
    let bmp = || pc.hive().get(&format!(r"machine\{}", maker(".bmp")), "");
    pc.hive().set(&format!(r"machine\{}", maker(".bmp")), WINDOWS);
    let (code, out, _) = pc.run(&["missing", "--all-users"]);
    assert!(code == 0 && out.contains(" .psd") && !out.contains(" .bmp"), "{out}");
    assert_eq!((pc.mode("machine").as_deref(), pc.mode("user")), (Some("missing"), None));
    let (code, _, err) = pc.run(&["all"]);
    assert!(code == 1 && err.contains("for everybody") && err.contains("all --all-users"), "{err}");
    // What an administrator can do instead: all types, for everybody.
    let (code, out, _) = pc.run(&["all", "--all-users"]);
    assert!(code == 0 && out.contains(" .bmp") && out.contains(" .psd"), "{out}");
    assert_eq!((bmp().as_deref(), pc.mode("machine").as_deref(), pc.mode("user")), (Some(OURS), Some("all"), None));
    assert_eq!(pc.run(&["off", "--all-users"]).0, 0);
    assert_eq!((pc.hive().get(&format!(r"machine\{}", maker(".psd")), ""), bmp().as_deref()), (None, Some(WINDOWS)));
}

/// A registry of the test's own that isn't one: nothing is done at all.
#[test]
fn never_in_the_real_one() {
    let pc = Pc::new("none");
    std::fs::write(pc.0.join(DLL), "").unwrap();
    std::fs::write(pc.0.join("registry"), "no registry").unwrap();
    let (code, out, err) = pc.run(&["missing"]);
    assert!((code, out.as_str()) == (1, "") && err.contains("not a file of the test's own"), "{err}");
}

/// The DLL of every earlier version goes, also for who has the thumbnails switched off.
#[test]
fn older_dlls_go_also_when_off() {
    let pc = Pc::new("older");
    std::fs::write(pc.0.join(DLL), "").unwrap();
    for (before, old) in [("off", "dfv_thumbs-1.7.0.dll"), ("missing", "dfv_thumbs-1.8.0.dll"), ("off", "dfv_thumbs-1.9.0.dll")] {
        assert_eq!(pc.run(&[before]).0, 0);
        // (The setup of the next version, with the tick off.)
        std::fs::write(pc.0.join(old), "").unwrap();
        assert_eq!(pc.run(&["off"]).0, 0);
        assert!(!pc.0.join(old).exists() && pc.0.join(DLL).exists(), "{old} is still there after {before}, off");
    }
}

/// The PC went off in the first switch of all, before its last write ("Mode"); and the records were deleted,
/// but not the entries.
#[test]
fn off_gives_back_what_is_half_done() {
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegDeleteKeyValueW(key: usize, path: *const u16, name: *const u16) -> u32;
        fn RegDeleteTreeW(key: usize, path: *const u16) -> u32;
    }
    let pc = Pc::new("interrupted");
    std::fs::write(pc.0.join(DLL), "").unwrap();
    let ours = wide(r"user\Software\DeepFieldViewer.Thumbnails");
    let damages: [fn(usize, *const u16) -> u32; 2] =
        [|hive, ours| unsafe { RegDeleteKeyValueW(hive, ours, wide("Mode").as_ptr()) }, |hive, ours| unsafe { RegDeleteTreeW(hive, ours) }];
    for damage in damages {
        assert_eq!(pc.run(&["missing"]).0, 0);
        assert_eq!(damage(pc.hive().0, ours.as_ptr()), 0);
        let (code, out, _) = pc.run(&["off"]);
        let class = pc.hive().get(&format!(r"user\Software\Classes\CLSID\{OURS}\InprocServer32"), "");
        assert_eq!((code, pc.hive().get(&format!(r"user\{}", maker(".psd")), ""), class), (0, None, None), "{out}");
    }
}

/// The DLL is gone while something is on (a virus scanner took it): that is said, and not that this is the zip.
#[test]
fn the_dll_is_gone() {
    let pc = Pc::new("gone");
    std::fs::write(pc.0.join(DLL), "").unwrap();
    assert_eq!(pc.run(&["all"]).0, 0);
    std::fs::remove_file(pc.0.join(DLL)).unwrap();
    let (code, out, err) = pc.run(&["missing"]);
    assert!((code, out.as_str()) == (1, "") && err.contains("run the setup again") && !err.contains("zip"), "{err}");
    assert_eq!((pc.run(&["off"]).0, pc.hive().get(&format!(r"user\{}", maker(".png")), "").as_deref()), (0, Some(WINDOWS)));
    assert!(pc.run(&["missing"]).2.contains("isn't here"));
}
