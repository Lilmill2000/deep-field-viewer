//! `dfv_app thumbnails missing|all|off`: whose small pictures the Explorer shows, ours or
//! those of whoever made them before. All that writes this to the registry is here and in
//! `dfv_thumbs/src/keys.rs`: the setup and the viewer's setting both come this way.

#[cfg(windows)]
#[allow(dead_code)] // (the DLL's part of it)
#[path = "../../dfv_thumbs/src/keys.rs"]
mod keys;

/// Why it can't be switched here.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum No {
    /// Only Windows has an Explorer.
    #[cfg(not(windows))]
    System,
    /// The DLL isn't beside the program: so it is with the zip.
    Dll,
    /// It isn't there any more, and this is switched on: those types have no thumbnails.
    Gone(&'static str),
    /// It was installed for everybody, which only its administrator changes.
    Everybody,
    /// Another one is switching, and doesn't come to an end.
    Busy,
    /// Windows' error.
    #[cfg(windows)]
    Registry(u32),
}

/// What the setting shows: "missing", "all" or "off", or why there is none. (`No::Gone` can
/// be switched off.)
pub fn state() -> Result<&'static str, No> {
    here::state()
}

/// What came of it: the types that DFV makes now, those that stay another's though asked for,
/// and those that stay DFV's though they aren't to be.
#[derive(Default)]
pub struct Switched {
    pub taken: Vec<String>,
    pub left: Vec<String>,
    pub stuck: Vec<String>,
}

/// Switch to `word`.
pub fn switch(word: &str, all_users: bool) -> Result<Switched, No> {
    here::switch(word, all_users)
}

pub fn run(word: &str, all_users: bool, test_hive: Option<&std::ffi::OsStr>) -> i32 {
    if test_hive.is_some_and(|file| !here::only_in(file, all_users)) {
        crate::tell("not a file of the test's own");
        return crate::EXIT_FAILED;
    }
    #[cfg(windows)]
    let _limit = here::Limit::of(here::LONGEST);
    let switched = switch(word, all_users);
    match switched {
        Ok(Switched { taken, left, stuck }) => {
            crate::say(&crate::words::thumbnails_now(&taken, &stuck));
            if !left.is_empty() {
                crate::tell(&crate::words::note(&crate::words::thumbnails_left(&left)));
            }
            if stuck.is_empty() {
                return crate::EXIT_DONE;
            }
            crate::tell(&crate::words::thumbnails_stuck(&stuck));
            crate::EXIT_FAILED
        }
        Err(no) => {
            crate::tell(&crate::words::no_thumbnails(&no));
            crate::EXIT_FAILED
        }
    }
}

/// The command ends with `code`, and asks nobody: an ordinary exit first tells every DLL, and
/// one that others made may hang there, where no limit is left (the exit has ended its thread).
#[cfg(windows)]
pub fn leave(code: i32) -> ! {
    use std::io::Write;
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    here::end(code)
}

#[cfg(not(windows))]
mod here {
    use super::{No, Switched};

    pub fn state() -> Result<&'static str, No> {
        Err(No::System)
    }

    pub fn switch(_: &str, _: bool) -> Result<Switched, No> {
        Err(No::System)
    }

    pub fn only_in(_: &std::ffi::OsStr, _: bool) -> bool {
        false
    }
}

#[cfg(windows)]
mod here {
    use std::ffi::{c_void, OsStr};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
    use std::time::{Duration, Instant};

    use dfv_engine::kinds::KINDS;
    use dfv_engine::small::wic;
    use windows::core::w;
    use windows::Win32::Foundation::{CloseHandle, WAIT_ABANDONED, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{CreateMutexW, GetCurrentProcess, ReleaseMutex, TerminateProcess, WaitForSingleObject};

    use super::keys::{self, Mode, World, MACHINE, USER};
    use super::{No, Switched};

    /// The setup gives it the program's version in its name: the Explorer may still
    /// have the last one open when the next is installed.
    const DLL: &str = concat!("dfv_thumbs-", env!("CARGO_PKG_VERSION"), ".dll");

    /// The registry is one of a test's own, which the Explorer knows nothing of.
    static TESTED: AtomicBool = AtomicBool::new(false);

    /// It takes well under a second, and waits 20 for another that is switching.
    pub const LONGEST: Duration = Duration::from_secs(60);

    /// The setup and the uninstaller wait for the command without a limit of their own, and it asks
    /// what others made (a decoder from Windows' Store): if it hangs there, the process ends after
    /// this long, unless this is dropped before. What is half written the next switch and the uninstaller give back.
    pub struct Limit(#[allow(dead_code)] Sender<()>);

    impl Limit {
        pub fn of(longest: Duration) -> Limit {
            let (limit, ended) = channel();
            std::thread::spawn(move || {
                if ended.recv_timeout(longest) != Err(RecvTimeoutError::Timeout) {
                    return;
                }
                // (Told by a thread of its own: what hangs may hold the output.)
                let told = std::thread::spawn(|| crate::tell(crate::words::THUMBNAILS_HANG));
                let until = Instant::now() + Duration::from_secs(2);
                while !told.is_finished() && Instant::now() < until {
                    std::thread::sleep(Duration::from_millis(10));
                }
                end(crate::EXIT_FAILED);
            });
            Limit(limit)
        }
    }

    /// This process ends here and now.
    pub fn end(code: i32) -> ! {
        // SAFETY: this process itself. (An ordinary exit waits for DLLs, and one may be what hangs.)
        let _ = unsafe { TerminateProcess(GetCurrentProcess(), code as u32) };
        std::process::exit(code)
    }

    /// A process that hangs as no exit gets out of: a thread holds the lock on the DLLs for good.
    #[cfg(test)]
    #[test]
    fn a_hang_comes_to_an_end() {
        #[link(name = "ntdll")]
        unsafe extern "system" {
            fn LdrLockLoaderLock(flags: u32, state: *mut u32, cookie: *mut usize) -> i32;
        }
        const CHILD: &str = "DFV_TEST_HANGS";
        if std::env::var_os(CHILD).is_some() {
            drop(Limit::of(Duration::from_millis(50)));
            std::thread::sleep(Duration::from_millis(300));
            println!("one that ended in time goes on");
            let _limit = Limit::of(Duration::from_millis(1000));
            // (A thread that begins needs that lock, too.)
            std::thread::sleep(Duration::from_millis(500));
            let (mut state, mut cookie) = (0, 0);
            // SAFETY: two places for the answers.
            assert_eq!(unsafe { LdrLockLoaderLock(0, &mut state, &mut cookie) }, 0);
            std::thread::sleep(Duration::from_secs(600));
        }
        let began = Instant::now();
        let name = "cmd_thumbnails::here::a_hang_comes_to_an_end";
        let out = std::process::Command::new(std::env::current_exe().unwrap()).args([name, "--exact", "--nocapture"]).env(CHILD, "1").output().unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(said.contains("one that ended in time goes on"), "{said}");
        assert_eq!(out.status.code(), Some(crate::EXIT_FAILED), "{said}");
        assert!(began.elapsed() < Duration::from_secs(30), "{:?}", began.elapsed());
    }

    fn folder() -> Option<PathBuf> {
        Some(std::env::current_exe().ok()?.parent()?.to_path_buf())
    }

    /// The DLL, for who switches in `root`.
    fn dll(root: usize) -> Result<PathBuf, No> {
        let there = folder().map(|f| f.join(DLL)).filter(|dll| dll.is_file());
        there.ok_or_else(|| match keys::mode(root) {
            None | Some(Mode::Off) => No::Dll,
            Some(on) => No::Gone(on.word()),
        })
    }

    pub fn state() -> Result<&'static str, No> {
        // (The user's own entries would outlive the program in every other account.)
        if keys::mode(MACHINE).is_some() {
            return Err(No::Everybody);
        }
        dll(USER)?;
        Ok(keys::mode(USER).unwrap_or(Mode::Off).word())
    }

    pub fn switch(word: &str, all_users: bool) -> Result<Switched, No> {
        let (mode, root) = (Mode::of(word).expect("one of the three"), if all_users { MACHINE } else { USER });
        let _alone = Alone::wait().ok_or(No::Busy)?;
        if !all_users && mode != Mode::Off && keys::mode(MACHINE).is_some() {
            return Err(No::Everybody);
        }
        // (Giving back needs no DLL; and where nothing was ever taken nothing is written.)
        if mode == Mode::Off && !all_users && !keys::anything(root) {
            remove_older();
            return Ok(Switched::default());
        }
        let dll = if mode == Mode::Off { PathBuf::new() } else { dll(root)? };
        let exts: Vec<&str> = KINDS.iter().filter(|k| k.ready()).flat_map(|k| k.exts).copied().collect();
        let world = World { ask: &keys::ask_windows, windows_reads: &windows_reads, user: all_users.then_some(USER) };
        let done = keys::switch(root, mode, &dll, &exts, &world);
        // (Also after an error: some may have been given back.)
        tell_explorer();
        // (Types that are still DFV's may need the one that was there.)
        if done.as_ref().is_ok_and(|d| mode != Mode::Off || d.stuck.is_empty()) {
            remove_older();
        }
        done.map(|d| Switched { taken: d.taken, left: d.left, stuck: d.stuck }).map_err(No::Registry)
    }

    /// Windows has a maker for JPEG XL before it has a decoder, which comes from its Store.
    fn windows_reads(ext: &str) -> bool {
        /// One pixel.
        const JXL: [u8; 21] = [0xff, 0x0a, 0, 0x10, 0x10, 9, 8, 0, 1, 0, 0x24, 0, 0x4b, 0x18, 0x8b, 0x15, 0x42, 0x21, 0x31, 0x4e, 0x0e];
        ext != ".jxl" || wic::decode(&JXL, |_, _, _, _| Ok(())).is_ok()
    }

    /// Its windows ask for the pictures anew.
    fn tell_explorer() {
        if TESTED.load(Ordering::Relaxed) {
            return;
        }
        type Notify = unsafe extern "system" fn(i32, u32, *const c_void, *const c_void);
        const ASSOCIATIONS: i32 = 0x0800_0000;
        if let Some(notify) = keys::proc("shell32.dll", c"SHChangeNotify") {
            // SAFETY: the documented form of that function; this event comes with nothing.
            unsafe { std::mem::transmute::<_, Notify>(notify)(ASSOCIATIONS, 0, std::ptr::null(), std::ptr::null()) };
        }
    }

    /// The DLLs of earlier versions, which the setup leaves beside the new one, whether
    /// anything is switched on or not. (One that is still open goes the next time.)
    fn remove_older() {
        for file in folder().and_then(|f| f.read_dir().ok()).into_iter().flatten().flatten() {
            let name = file.file_name().to_string_lossy().to_ascii_lowercase();
            if name.starts_with("dfv_thumbs-") && name.ends_with(".dll") && name != DLL {
                let _ = std::fs::remove_file(file.path());
            }
        }
    }

    /// One at a time: the setup's and the setting's.
    struct Alone(windows::Win32::Foundation::HANDLE);

    impl Alone {
        fn wait() -> Option<Alone> {
            // SAFETY: a name that lives; the handle is ours until `drop`.
            unsafe {
                let mutex = CreateMutexW(None, false, w!("DFV thumbnails")).ok()?;
                if matches!(WaitForSingleObject(mutex, 20_000), WAIT_OBJECT_0 | WAIT_ABANDONED) {
                    return Some(Alone(mutex));
                }
                let _ = CloseHandle(mutex);
                None
            }
        }
    }

    impl Drop for Alone {
        fn drop(&mut self) {
            // SAFETY: the one of `wait`, held by this thread.
            unsafe {
                let _ = ReleaseMutex(self.0);
                let _ = CloseHandle(self.0);
            }
        }
    }

    /// For the tests: all that this process reads and writes is in the registry file `file`
    /// from now on, which has the keys "user" and "machine". False: it isn't, and nothing may be done.
    /// (Windows can't be shown both as one: it is shown the one that is written to.)
    pub fn only_in(file: &OsStr, all_users: bool) -> bool {
        use std::os::windows::ffi::OsStrExt;
        type Load = unsafe extern "system" fn(*const u16, *mut usize, u32, u32, u32) -> u32;
        type Open = unsafe extern "system" fn(usize, *const u16, u32, u32, *mut usize) -> u32;
        type Instead = unsafe extern "system" fn(usize, usize) -> u32;
        const ALL: u32 = 0xF_003F;
        const CLASSES: usize = 0x8000_0000_u32 as i32 as isize as usize;
        let at = |name| keys::proc("advapi32.dll", name);
        let (Some(load), Some(open), Some(instead)) = (at(c"RegLoadAppKeyW"), at(c"RegOpenKeyExW"), at(c"RegOverridePredefKey")) else { return false };
        let file: Vec<u16> = file.encode_wide().chain(Some(0)).collect();
        // SAFETY: the documented forms of those functions, names that end in a NUL, places for the
        // answers. The keys stay open as long as the process lives.
        unsafe {
            let (load, open, instead): (Load, Open, Instead) = (std::mem::transmute(load), std::mem::transmute(open), std::mem::transmute(instead));
            let mut hive = 0;
            if load(file.as_ptr(), &mut hive, ALL, 0, 0) != 0 {
                return false;
            }
            TESTED.store(true, Ordering::Relaxed);
            let classes = if all_users { w!(r"machine\Software\Classes") } else { w!(r"user\Software\Classes") };
            [(CLASSES, classes), (USER, w!("user")), (MACHINE, w!("machine"))].iter().all(|(root, path)| {
                let mut key = 0;
                open(hive, path.0, 0, ALL, &mut key) == 0 && instead(*root, key) == 0
            })
        }
    }
}
