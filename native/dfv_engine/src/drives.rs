//! Which files lie on a drive that can go away while they are read (P6-S6): a stick,
//! a card, a USB disk, a folder on the network. From there a file is read into memory
//! rather than mapped, where there is room (`Mapped::open_all`).
//!
//! The answer is a matter of speed and of what still works once the drive is gone,
//! never of safety: a mapped file whose drive goes away ends in words anywhere
//! (`sys::views`; Linux and macOS: `sys::map`).

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

/// Whether the drive of `path` can go away while it is in use: anything but one built
/// in. Each drive is asked once, and only what Windows knows of it by heart: nothing is
/// read from the drive, so one that sleeps isn't woken, and a share isn't asked at all.
pub fn may_go_away(path: &Path) -> bool {
    if pretends() && path.components().any(|c| c.as_os_str() == "stick") {
        return true;
    }
    #[cfg(windows)]
    return win::may_go_away(path);
    // (What is lost of a mapped file reads as zeros there, and reading costs no less.)
    #[cfg(not(windows))]
    false
}

static PRETEND: AtomicBool = AtomicBool::new(false);

/// For tests, here and in the program's: from now on a folder named `stick` is on a
/// drive that can go away, and of the files in one named `lost1000` nothing can be read
/// from byte 1,000 on. (Another process does so when it finds `DFV_SIM_DRIVES` set.)
pub fn pretend() {
    PRETEND.store(true, Ordering::Relaxed);
}

fn pretends() -> bool {
    static TOLD: OnceLock<bool> = OnceLock::new();
    PRETEND.load(Ordering::Relaxed) || *TOLD.get_or_init(|| std::env::var_os("DFV_SIM_DRIVES").is_some())
}

/// From which byte on `path` can't be read (`pretend`).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn lost_from(path: &Path) -> Option<u64> {
    if !pretends() {
        return None;
    }
    path.components().find_map(|c| c.as_os_str().to_str()?.strip_prefix("lost")?.parse().ok())
}

/// The error of a read of `len` bytes from `at` of `file`, if it reaches where nothing
/// can be read (`pretend`).
#[cfg(windows)]
pub(crate) fn lost_read(file: &std::fs::File, at: u64, len: usize) -> std::io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{GetFinalPathNameByHandleW, GETFINALPATHNAMEBYHANDLE_FLAGS};
    if !pretends() {
        return Ok(());
    }
    let mut name = [0u16; 1024];
    // SAFETY: an open file and room for its name.
    let n = unsafe { GetFinalPathNameByHandleW(HANDLE(file.as_raw_handle()), &mut name, GETFINALPATHNAMEBYHANDLE_FLAGS(0)) } as usize;
    let name = String::from_utf16_lossy(&name[..n.min(1024)]);
    match lost_from(Path::new(&name)) {
        Some(from) if at.saturating_add(len as u64) > from => Err(std::io::Error::from_raw_os_error(1167)),
        _ => Ok(()),
    }
}

#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    use std::fs::File;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use std::path::{Component, Path, Prefix};
    use std::sync::OnceLock;

    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::QueryDosDeviceW;
    use windows::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;

    pub fn may_go_away(path: &Path) -> bool {
        // (By the names alone, as `long_path`: no disk is asked.)
        let whole = if path.is_absolute() { None } else { std::path::absolute(path).ok() };
        let Some(Component::Prefix(p)) = whole.as_deref().unwrap_or(path).components().next() else { return true };
        match p.kind() {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) if letter.is_ascii_alphabetic() => of_letter(letter.to_ascii_uppercase()),
            _ => true,
        }
    }

    /// Each drive's answer, once it has been asked.
    static ANSWERS: [OnceLock<bool>; 26] = [const { OnceLock::new() }; 26];

    fn of_letter(letter: u8) -> bool {
        *ANSWERS[(letter - b'A') as usize].get_or_init(|| letter != of_windows() && !built_in(letter))
    }

    /// The drive Windows runs from: when it goes, all goes. (On small laptops it is an
    /// eMMC, which its bus alone doesn't tell from a card.)
    fn of_windows() -> u8 {
        let mut folder = [0u16; 260];
        // SAFETY: room for a path.
        unsafe { GetSystemWindowsDirectoryW(Some(&mut folder)) };
        (folder[0] as u8).to_ascii_uppercase()
    }

    fn built_in(letter: u8) -> bool {
        // What the letter stands for: Windows' own table of names, no drive is asked.
        let mut to = [0u16; 512];
        let name = [letter as u16, b':' as u16, 0];
        // SAFETY: a name that ends in a zero, and room for the answer.
        let n = unsafe { QueryDosDeviceW(PCWSTR(name.as_ptr()), Some(&mut to)) } as usize;
        let to = &to[..n.min(to.len())];
        let to = String::from_utf16_lossy(to.split(|&c| c == 0).next().unwrap_or(&[]));
        // (A folder that `subst` gave a letter.)
        if let Some(folder) = to.strip_prefix(r"\??\") {
            let other = folder.as_bytes().first().copied().unwrap_or(0).to_ascii_uppercase();
            return folder.as_bytes().get(1) == Some(&b':') && other.is_ascii_uppercase() && other != letter && (other == of_windows() || built_in(other));
        }
        // A disk's or a card's, or that of a drive in memory; not a share's or a CD's.
        // (A name of another kind is another program's drive, perhaps a far one.)
        to.starts_with(r"\Device\HarddiskVolume") && !on_a_plug(letter).unwrap_or(false)
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn DeviceIoControl(
            device: *mut c_void, code: u32, given: *const c_void, given_len: u32, got: *mut c_void, got_len: u32, len: *mut u32, later: *mut c_void,
        ) -> i32;
    }

    /// Whether the disk under the letter hangs on a bus that things are pulled out of,
    /// as Windows noted it when the disk came. None: it doesn't say. (Needs no rights:
    /// the volume is opened to be asked, not to be read, which doesn't wake its disk.)
    fn on_a_plug(letter: u8) -> Option<bool> {
        const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x2D_1400;
        /// STORAGE_BUS_TYPE: FireWire, USB, iSCSI (a disk on the network), SD, MMC.
        const PLUGS: [u32; 5] = [4, 7, 9, 12, 13];
        let volume: File = std::fs::OpenOptions::new().access_mode(0).share_mode(3).open(format!(r"\\.\{}:", letter as char)).ok()?;
        // STORAGE_PROPERTY_QUERY: the device's own description, as it is kept.
        let ask = [0u32; 3];
        let mut told = [0u32; 256];
        let mut n = 0;
        // SAFETY: an open handle, and two buffers of the sizes given.
        let ok = unsafe {
            let (to, size) = (told.as_mut_ptr().cast(), size_of_val(&told) as u32);
            DeviceIoControl(volume.as_raw_handle(), IOCTL_STORAGE_QUERY_PROPERTY, ask.as_ptr().cast(), 12, to, size, &mut n, std::ptr::null_mut())
        };
        // STORAGE_DEVICE_DESCRIPTOR: RemovableMedia is its byte 10, BusType its eighth number.
        (ok != 0 && n >= 32).then(|| told[2] >> 16 & 0xFF != 0 || PLUGS.contains(&told[7]))
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::time::{Duration, Instant};

        /// (The drive these tests are built on is one built in.)
        #[test]
        fn which_drives_may_go_away() {
            let here = std::env::current_exe().unwrap();
            assert!(!may_go_away(&here) && !may_go_away(Path::new(r"\\?\C:\a.gif")) && !may_go_away(Path::new("a.gif")));
            for far in [r"\\server\share\a.gif", r"\\?\UNC\server\share\a.gif", r"\\.\COM1"] {
                assert!(may_go_away(Path::new(far)), "{far}");
            }
            // As if Windows ran from another drive.
            let letter = of_windows();
            assert!(built_in(letter) && on_a_plug(letter) == Some(false), "asked by its bus");
            // (A letter that stands for nothing.)
            let free = (b'A'..=b'Z').rev().find(|&l| on_a_plug(l).is_none()).unwrap();
            assert!(!built_in(free) && on_a_plug(free).is_none());
        }

        /// A server that isn't there (an address nobody has, RFC 5737) isn't asked.
        #[test]
        fn a_dead_share_takes_no_time() {
            let far = Path::new(r"\\192.0.2.1\share\a.gif");
            crate::tries::within("a share", Duration::from_millis(1), 1, || {
                let t = Instant::now();
                assert!(may_go_away(far));
                Some(t.elapsed())
            });
            let t = Instant::now();
            let of: Vec<_> = (b'A'..=b'Z').filter(|&l| !built_in(l)).map(|l| l as char).collect();
            println!("all letters asked in {:?}; {} can go away or stand for nothing", t.elapsed(), of.len());
        }
    }
}
