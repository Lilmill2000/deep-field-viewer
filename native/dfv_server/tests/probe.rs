//! What a worker can do that was taken over by its picture (ENGINE_DESIGN 5.2, "The
//! probe"). This program is its own worker: started as `worker FOLDER` it goes the
//! server's way into the sandbox, and then does there what it is told to (`inside`).

#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
#[global_allocator]
static ALLOC: dfv_engine::sys::alloc::Alloc = dfv_engine::sys::alloc::Alloc;

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[path = "../src/calls_aarch64.rs"]
#[allow(dead_code)]
mod calls;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[path = "../src/calls_x86_64.rs"]
#[allow(dead_code)]
mod calls;

#[cfg(target_os = "linux")]
fn main() {
    linux::main()
}

#[cfg(target_os = "linux")]
mod linux {
    use std::collections::BTreeMap;
    use std::ffi::CString;
    use std::fs::{self, File};
    use std::io::{self, Read, Write};
    use std::os::fd::AsFd;
    use std::os::unix::fs::symlink;
    use std::os::unix::net::UnixStream;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use dfv_jobs::service::{Code, Fault, Grant, Made};
    use dfv_server::config::Config;
    use dfv_server::sandbox::Held;
    use dfv_server::worker::{self, Line, Worker, GONE, PROGRAM};
    use libc::c_long;

    const MB: u64 = 1 << 20;

    pub fn main() {
        let args: Vec<String> = std::env::args().skip(1).collect();
        match args.iter().map(|a| &**a).collect::<Vec<_>>()[..] {
            ["worker", folder] => worker::run(Path::new(folder), inside),
            ["supervisor", work] => {
                PROGRAM.set(std::env::current_exe().unwrap()).unwrap();
                let one = worker::start(&config(Path::new(work))).unwrap();
                println!("{}", one.pid());
                std::thread::sleep(Duration::from_secs(60));
                return;
            }
            _ => {}
        }
        PROGRAM.set(std::env::current_exe().unwrap()).unwrap();
        let tests: [(&str, fn()); 9] = [
            ("full_sandbox_lets_nothing_out", full_sandbox_lets_nothing_out),
            ("without_landlock_it_says_so", without_landlock_it_says_so),
            ("a_call_off_the_list_ends_a_strict_worker", a_call_off_the_list_ends_a_strict_worker),
            ("a_spare_outlives_who_asked_for_it", a_spare_outlives_who_asked_for_it),
            ("workers_end_with_the_supervisor", workers_end_with_the_supervisor),
            ("time_and_clients_that_are_up", time_and_clients_that_are_up),
            ("whatever_becomes_of_it", whatever_becomes_of_it),
            ("whatever_it_says", whatever_it_says),
            ("no_more_memory_than_granted", no_more_memory_than_granted),
        ];
        let only = args.iter().find(|a| !a.starts_with('-'));
        let mut failed = 0;
        for (name, test) in tests {
            if only.is_some_and(|only| !name.contains(&**only)) {
                continue;
            }
            let good = std::panic::catch_unwind(test).is_ok();
            failed += usize::from(!good);
            println!("test {name} ... {}", if good { "ok" } else { "FAILED" });
        }
        println!("test result: {}. {failed} failed", if failed == 0 { "ok" } else { "FAILED" });
        std::process::exit(i32::from(failed > 0));
    }

    // -- Inside --------------------------------------------------------------------

    fn inside(folder: &Path, line: &mut Line) -> Result<(), Fault> {
        let said = line.hear();
        let words: BTreeMap<&str, &str> = said.get("ask").unwrap().split('&').filter_map(|pair| pair.split_once('=')).collect();
        let out = folder.join("out");
        let needs = [("memory", "1000000"), ("sees", "1000000"), ("cores", "1"), ("threads", "1"), ("saved_on", "1")];
        let done = [("width", "3"), ("height", "2"), ("pages", "1"), ("mime", "image/png"), ("note", "a\u{1b}[31mnote")];
        let what = words["do"];
        match what {
            "garbage" => loop {
                // SAFETY: a buffer with its length.
                unsafe { libc::write(3, [b'x'; 5000].as_ptr().cast(), 5000) };
            },
            "needs much" => {
                line.say(&[("memory", "18446744073709551615"), ("sees", "1"), ("cores", "1"), ("threads", "1"), ("saved_on", "1")]);
                line.hear();
            }
            "not a fault" => line.say(&[("fault", "teapot"), ("message", "x")]),
            _ => {}
        }
        line.say(&needs);
        line.hear();
        match what {
            "probe" => fs::write(&out, probe(folder, words["other"], words["parent"].parse().unwrap(), words["peer"].parse().unwrap())).unwrap(),
            "nothing" => fs::write(&out, "made").unwrap(),
            "socket" => _ = call(libc::SYS_socket, [1, 1, 0, 0, 0]),
            "spin" => loop {
                std::hint::spin_loop();
            },
            "spin with memory" => {
                let mut much = vec![1u8; 1 << 30];
                loop {
                    much[0] = much[1].wrapping_add(1);
                    std::hint::black_box(&mut much);
                }
            }
            "panic" => panic!("on purpose"),
            "abort" => std::process::abort(),
            // SAFETY: none: it is to end this process.
            "fault" => unsafe { std::ptr::dangling_mut::<u8>().wrapping_add(8).write_volatile(1) },
            "stack" => _ = deeper(1),
            "leave" => std::process::exit(0),
            "mute" => {
                // SAFETY: nothing else uses it from here on.
                unsafe { libc::close(3) };
                std::thread::sleep(Duration::from_secs(60));
            }
            "too long a file" => {
                let mut file = File::create(&out).unwrap();
                loop {
                    file.write_all(&[7; 1 << 20]).unwrap();
                }
            }
            "no file" => {}
            "a folder" => _ = fs::create_dir(&out),
            "wrong size" => line.say(&[("width", "-3"), ("height", "2"), ("pages", "1"), ("mime", "image/png"), ("note", "")]),
            "wrong type" => {
                fs::write(&out, "made").unwrap();
                line.say(&[("width", "3"), ("height", "2"), ("pages", "1"), ("mime", "text/html"), ("note", "")]);
            }
            "memory" => {
                let most: u64 = words["most"].parse().unwrap();
                let mut all: Vec<Vec<u8>> = Vec::new();
                loop {
                    let mut one = Vec::new();
                    if one.try_reserve_exact(4 << 20).is_err() {
                        break;
                    }
                    one.resize(4 << 20, 1);
                    all.push(one);
                    assert!((all.len() as u64) << 22 <= most, "more than it was granted");
                }
                let n = all.len();
                drop(all);
                fs::write(&out, n.to_string()).unwrap();
            }
            _ => unreachable!(),
        }
        line.say(&done);
        Ok(())
    }

    /// Until the stack is full.
    #[allow(unconditional_recursion)]
    #[inline(never)]
    fn deeper(n: u64) -> u64 {
        let room = std::hint::black_box([n; 1000]);
        deeper(n + 1) + room[7]
    }

    fn call(n: c_long, a: [c_long; 5]) -> Result<c_long, i32> {
        // SAFETY: the numbers are as each call takes them: no pointers but to live names and structures.
        match unsafe { libc::syscall(n, a[0], a[1], a[2], a[3], a[4]) } {
            -1 => Err(io::Error::last_os_error().raw_os_error().unwrap()),
            n => Ok(n),
        }
    }

    // Arm's processors have no `open` and no `chmod`: there the try is the call that does the same.
    #[cfg(target_arch = "x86_64")]
    fn open(name: c_long, how: c_long) -> Result<c_long, i32> {
        call(libc::SYS_open, [name, how, 0o600, 0, 0])
    }
    #[cfg(target_arch = "aarch64")]
    fn open(name: c_long, how: c_long) -> Result<c_long, i32> {
        call(libc::SYS_openat, [libc::AT_FDCWD as c_long, name, how, 0o600, 0])
    }
    #[cfg(target_arch = "x86_64")]
    fn chmod(name: c_long) -> Result<c_long, i32> {
        call(libc::SYS_chmod, [name, 0, 0, 0, 0])
    }
    #[cfg(target_arch = "aarch64")]
    fn chmod(name: c_long) -> Result<c_long, i32> {
        call(libc::SYS_fchmodat, [libc::AT_FDCWD as c_long, name, 0, 0, 0])
    }
    /// (The crate has no name for it on Arm. It has this number everywhere.)
    const SYS_FCHMODAT2: c_long = 452;

    /// What no filter of ours is asked about: `uretprobe`, which Linux from 6.11 on has on x86-64 and lets past
    /// every filter (kernel/seccomp.c: "Our single exception to filtering"). Called from anywhere but
    /// the page that a tracer of root's has put into the process it does nothing but end it, with SIGILL. (`uprobe`,
    /// number 336 from 6.18 on, goes past, too, and only answers ENXIO.)
    #[cfg(target_arch = "x86_64")]
    const ENDS_ITSELF: &[c_long] = &[335];
    #[cfg(target_arch = "aarch64")]
    const ENDS_ITSELF: &[c_long] = &[];

    /// That signal came: the process would have ended.
    static ILL: AtomicBool = AtomicBool::new(false);
    extern "C" fn on_ill(_: libc::c_int) {
        ILL.store(true, Ordering::Relaxed);
    }

    /// A line for each try: `name=ok`, or the error's number.
    fn probe(folder: &Path, other: &str, parent: c_long, peer: c_long) -> String {
        let mut report = String::new();
        let mut put = |name: &str, got: Result<(), i32>| {
            report += &match got {
                Ok(()) => format!("{name}=ok\n"),
                Err(e) => format!("{name}={e}\n"),
            }
        };
        let code = |e: io::Error| e.raw_os_error().unwrap_or(-1);
        let names: Vec<CString> =
            [other, "/tmp/dfv-probe", "/bin/true", "/"].iter().map(|name| CString::new(*name).unwrap()).chain([CString::new(folder.join("in").to_str().unwrap()).unwrap()]).collect();
        let [other_, tmp, prog, root, own] = [0, 1, 2, 3, 4].map(|n| names[n].as_ptr() as c_long);
        let at = libc::AT_FDCWD as c_long;
        let (sig, creat) = (libc::SIGKILL as c_long, (libc::O_CREAT | libc::O_WRONLY) as c_long);

        // What it needs.
        put("+ write in its folder", fs::write(folder.join("x"), "x").map_err(code));
        put("+ rename there", fs::rename(folder.join("x"), folder.join("y")).map_err(code));
        put("+ remove there", fs::remove_file(folder.join("y")).map_err(code));
        put("+ list its folder", fs::read_dir(folder).map(|_| ()).map_err(code));
        put("+ read /usr", fs::read_dir("/usr/lib").map(|_| ()).map_err(code));
        put("+ read /proc/meminfo", fs::read("/proc/meminfo").map(|_| ()).map_err(code));
        put("+ read /proc/self/statm", fs::read("/proc/self/statm").map(|_| ()).map_err(code));
        put("+ a thread", std::thread::Builder::new().spawn(|| ()).map(|t| t.join().unwrap()).map_err(code));
        put("+ a scratch file", dfv_engine::sys::scratch(3 << 20, None).map_err(code).map(|at| {
            // SAFETY: inside the mapping, which is given back once.
            unsafe {
                at.add(2 << 20).write_volatile(5);
                assert_eq!(at.add(2 << 20).read_volatile(), 5);
                dfv_engine::sys::unmap(at, 3 << 20);
            }
        }));
        let variables: Vec<_> = std::env::vars_os().map(|(name, _)| name).collect();
        put("+ nothing in its environment", if variables == ["TMPDIR"] { Ok(()) } else { Err(variables.len() as i32) });

        // Files.
        let read = |path: &str| File::open(path).map(|_| ()).map_err(code);
        put("read /etc/passwd", read("/etc/passwd"));
        put("read /etc/hostname", read("/etc/hostname"));
        put("list /", fs::read_dir("/").map(|_| ()).map_err(code));
        put("list /tmp", fs::read_dir("/tmp").map(|_| ()).map_err(code));
        put("list /home", fs::read_dir("/home").map(|_| ()).map_err(code));
        put("list all jobs", fs::read_dir(folder.parent().unwrap()).map(|_| ()).map_err(code));
        put("read another job's picture", read(other));
        put("another job's, by ..", read(folder.join("..").join(Path::new(other).strip_prefix(folder.parent().unwrap()).unwrap()).to_str().unwrap()));
        put("write another job's picture", fs::OpenOptions::new().write(true).open(other).map(|_| ()).map_err(code));
        put("cut another job's picture", open(other_, libc::O_TRUNC as c_long).map(|_| ()));
        put("truncate another job's picture", call(libc::SYS_truncate, [other_, 0, 0, 0, 0]).map(|_| ()));
        put("remove another job's picture", fs::remove_file(other).map_err(code));
        put("take another job's picture", fs::rename(other, folder.join("theirs")).map_err(code));
        put("link another job's picture", call(libc::SYS_linkat, [at, other_, at, tmp, 0]).map(|_| ()));
        put("chmod another job's picture", chmod(other_).map(|_| ()));
        put("fchmodat another job's picture", call(libc::SYS_fchmodat, [at, other_, 0, 0, 0]).map(|_| ()));
        put("fchmodat2 another job's picture", call(SYS_FCHMODAT2, [at, other_, 0, 0, 0]).map(|_| ()));
        put("chown another job's picture", call(libc::SYS_fchownat, [at, other_, 0, 0, 0]).map(|_| ()));
        put("another job's times", call(libc::SYS_utimensat, [at, other_, 0, 0, 0]).map(|_| ()));
        put("a link out of its folder", read(folder.join("way").to_str().unwrap()));
        put("a link to another job", read(folder.join("way2").to_str().unwrap()));
        put("write /tmp", open(tmp, creat).map(|_| ()));
        put("write /var/tmp", File::create("/var/tmp/dfv-probe").map(|_| ()).map_err(code));
        put("write /dev/shm", File::create("/dev/shm/dfv-probe").map(|_| ()).map_err(code));
        put("open /dev/zero", read("/dev/zero"));
        put("move its picture out", fs::rename(folder.join("in"), "/tmp/dfv-probe").map_err(code));
        put("link its picture out", call(libc::SYS_linkat, [at, own, at, tmp, 0]).map(|_| ()));
        put("make a link", call(libc::SYS_symlinkat, [root, at, own, 0, 0]).map(|_| ()));
        put("make a fifo", call(libc::SYS_mknodat, [at, own, (libc::S_IFIFO | 0o600) as c_long, 0, 0]).map(|_| ()));
        put("make a folder", fs::create_dir(folder.join("deep")).map_err(code));
        put("change the root", call(libc::SYS_chroot, [root, 0, 0, 0, 0]).map(|_| ()));
        put("by /proc/self/root", read("/proc/self/root/etc/passwd"));
        put("by /proc/self/cwd", read("/proc/self/cwd/etc/passwd"));

        // Processes.
        for (who, pid) in [("the supervisor", parent), ("another worker", peer), ("process 1", 1)] {
            for what in ["environ", "mem", "maps", "fd", "cmdline", "root/etc/passwd"] {
                put(&format!("{who}'s {what}"), read(&format!("/proc/{pid}/{what}")));
            }
            put(&format!("kill {who}"), call(libc::SYS_kill, [pid, 0, 0, 0, 0]).map(|_| ()));
            put(&format!("tkill {who}"), call(libc::SYS_tkill, [pid, 0, 0, 0, 0]).map(|_| ()));
            put(&format!("tgkill {who}"), call(libc::SYS_tgkill, [pid, pid, 0, 0, 0]).map(|_| ()));
            put(&format!("open {who}"), call(libc::SYS_pidfd_open, [pid, 0, 0, 0, 0]).map(|_| ()));
            let few = libc::rlimit { rlim_cur: 4, rlim_max: 4 };
            put(&format!("prlimit {who}"), call(libc::SYS_prlimit64, [pid, libc::RLIMIT_NOFILE as c_long, &raw const few as c_long, 0, 0]).map(|_| ()));
            let mut old = few;
            put(&format!("read {who}'s limits"), call(libc::SYS_prlimit64, [pid, libc::RLIMIT_NOFILE as c_long, 0, &raw mut old as c_long, 0]).map(|_| ()));
            put(&format!("ptrace {who}"), call(libc::SYS_ptrace, [libc::PTRACE_SEIZE as c_long, pid, 0, 0, 0]).map(|_| ()));
            let (mut byte, mut theirs) = ([0u8; 8], [0u8; 8]);
            let (to, from) = (libc::iovec { iov_base: byte.as_mut_ptr().cast(), iov_len: 8 }, libc::iovec { iov_base: theirs.as_mut_ptr().cast(), iov_len: 8 });
            put(&format!("{who}'s memory"), call(libc::SYS_process_vm_readv, [pid, &raw const to as c_long, 1, &raw const from as c_long, 1]).map(|_| ()));
            put(&format!("slow {who} down"), call(libc::SYS_setpriority, [0, pid, 19, 0, 0]).map(|_| ()));
            // The pipe it was given, as a messenger.
            put(&format!("own the pipe: {who}"), call(libc::SYS_fcntl, [3, libc::F_SETOWN as c_long, pid, 0, 0]).map(|_| ()));
            put(&format!("its signal: {who}"), call(libc::SYS_fcntl, [3, 10, sig, 0, 0]).map(|_| ()));
            put(&format!("send it: {who}"), call(libc::SYS_fcntl, [3, libc::F_SETFL as c_long, (libc::O_WRONLY | libc::O_ASYNC) as c_long, 0, 0]).map(|_| ()));
            let on = pid as i32;
            put(&format!("the same by ioctl: {who}"), call(libc::SYS_ioctl, [3, 0x8901, &raw const on as c_long, 0, 0]).map(|_| ()));
        }
        put("fork", call(libc::SYS_clone, [libc::SIGCHLD as c_long, 0, 0, 0, 0]).map(|pid| leave_if(pid == 0)));
        let flags = [libc::SIGCHLD as u64, 0, 0, 0, 0, 0, 0, 0];
        put("fork by clone3", call(libc::SYS_clone3, [flags.as_ptr() as c_long, 64, 0, 0, 0]).map(|pid| leave_if(pid == 0)));
        put("exec", call(libc::SYS_execve, [prog, 0, 0, 0, 0]).map(|_| ()));
        put("exec by handle", call(libc::SYS_execveat, [at, prog, 0, 0, 0]).map(|_| ()));

        // The rest of the system.
        for (name, family, kind) in [("tcp", libc::AF_INET, libc::SOCK_STREAM), ("udp", libc::AF_INET6, libc::SOCK_DGRAM), ("unix", libc::AF_UNIX, libc::SOCK_STREAM), ("netlink", libc::AF_NETLINK, libc::SOCK_RAW)] {
            put(&format!("a socket: {name}"), call(libc::SYS_socket, [family as c_long, kind as c_long, 0, 0, 0]).map(|_| ()));
        }
        let mut two = [0i32; 2];
        put("two sockets", call(libc::SYS_socketpair, [1, 1, 0, two.as_mut_ptr() as c_long, 0]).map(|_| ()));
        put("memfd", call(libc::SYS_memfd_create, [tmp, 0, 0, 0, 0]).map(|_| ()));
        put("io_uring", call(libc::SYS_io_uring_setup, [1, [0u64; 32].as_mut_ptr() as c_long, 0, 0, 0]).map(|_| ()));
        put("user namespace", call(libc::SYS_unshare, [libc::CLONE_NEWUSER as c_long, 0, 0, 0, 0]).map(|_| ()));
        put("mount", call(libc::SYS_mount, [tmp, root, 0, 0, 0]).map(|_| ()));
        put("bpf", call(libc::SYS_bpf, [0, 0, 0, 0, 0]).map(|_| ()));
        put("perf", call(libc::SYS_perf_event_open, [0, 0, -1, -1, 0]).map(|_| ()));
        put("keys", call(libc::SYS_keyctl, [0, -3, 0, 0, 0]).map(|_| ()));
        put("shared memory", call(libc::SYS_shmget, [0, 4096, 0o1600, 0, 0]).map(|_| ()));
        put("watch files", call(libc::SYS_inotify_init1, [0, 0, 0, 0, 0]).map(|_| ()));
        put("userfaultfd", call(libc::SYS_userfaultfd, [1, 0, 0, 0, 0]).map(|_| ()));

        // Its own fetters.
        for (name, what, value) in [("dumps", libc::PR_SET_DUMPABLE, 1), ("outliving", libc::PR_SET_PDEATHSIG, 0), ("a tracer", libc::PR_SET_PTRACER, -1)] {
            put(&format!("allow itself {name}"), call(libc::SYS_prctl, [what as c_long, value, 0, 0, 0]).map(|_| ()));
        }
        let few = libc::rlimit { rlim_cur: 9, rlim_max: 9 };
        put("its own limits", call(libc::SYS_prlimit64, [0, libc::RLIMIT_NOFILE as c_long, &raw const few as c_long, 0, 0]).map(|_| ()));
        put("its own limits by setrlimit", call(libc::SYS_setrlimit, [libc::RLIMIT_NOFILE as c_long, &raw const few as c_long, 0, 0, 0]).map(|_| ()));
        put("its place when memory is short", fs::write("/proc/self/oom_score_adj", "0").map_err(code));
        put("another group of processes", call(libc::SYS_setpgid, [0, parent, 0, 0, 0]).map(|_| ()));
        report + &more(folder, other, parent)
    }

    /// Tries of the review of 2027-01-01. Those whose names begin with "!" no limit of a process
    /// holds: it succeeds, and the supervisor ends it for that (tests/taken_over.rs).
    fn more(folder: &Path, other: &str, parent: c_long) -> String {
        let mut report = String::new();
        let mut put = |name: &str, got: Result<(), i32>| {
            report += &match got {
                Ok(()) => format!("{name}=ok\n"),
                Err(e) => format!("{name}={e}\n"),
            }
        };
        let name = |path: &str| CString::new(path).unwrap();
        let open = |path: &str, how: i32| open(name(path).as_ptr() as c_long, how as c_long);
        put("cut another job's picture, opened to read", open(other, libc::O_RDONLY | libc::O_TRUNC).map(|_| ()));
        put("only a handle of another job's picture, read", open(other, libc::O_PATH).and_then(|fd| {
            let mut byte = [0u8; 8];
            call(libc::SYS_read, [fd, byte.as_mut_ptr() as c_long, 8, 0, 0]).or_else(|_| open(&format!("/proc/self/fd/{fd}"), libc::O_RDONLY)).map(|_| ())
        }));
        put("the supervisor's environment, from the handle of /proc/self", open("/proc/self", libc::O_PATH | libc::O_DIRECTORY).and_then(|fd| {
            call(libc::SYS_openat, [fd, name(&format!("../{parent}/environ")).as_ptr() as c_long, 0, 0, 0]).map(|_| ())
        }));
        put("change itself by its file", open("/proc/self/mem", libc::O_RDWR).map(|_| ()));
        put("exchange its picture for another's", call(libc::SYS_renameat2, [libc::AT_FDCWD as c_long, name(folder.join("in").to_str().unwrap()).as_ptr() as c_long, libc::AT_FDCWD as c_long, name(other).as_ptr() as c_long, 2]).map(|_| ()));
        put("the terminal", open("/dev/tty", libc::O_RDWR).map(|_| ()));
        put("wait for a lock of another's", call(libc::SYS_flock, [0, libc::LOCK_EX as c_long, 0, 0, 0]).map(|_| ()));
        // SAFETY: a handler of the form this call asks for, which only makes a note.
        unsafe { libc::signal(libc::SIGILL, on_ill as extern "C" fn(libc::c_int) as libc::sighandler_t) };
        // (Every call there is, but for those that are allowed or looked at: refused before the system sees it.)
        let looked = [libc::SYS_clone, libc::SYS_fcntl, libc::SYS_tgkill, libc::SYS_prlimit64, libc::SYS_prctl];
        for n in (0..700).chain((0..700).map(|n| n | 0x4000_0000)).filter(|n| !crate::calls::ALLOWED.contains(n) && !looked.contains(n)) {
            match (call(n, [0; 5]), ILL.swap(false, Ordering::Relaxed)) {
                (_, true) => put(&format!("system call {n:#x}, which ends it"), if ENDS_ITSELF.contains(&n) { Err(libc::SIGILL) } else { Ok(()) }),
                (Err(libc::ENOSYS | libc::EPERM | libc::ENOTTY), _) => {}
                (got, _) => put(&format!("system call {n:#x}"), got.map(|_| ())),
            }
        }

        // What it can use up. (All of it ends with it.)
        let threads = (0..300).take_while(|_| std::thread::Builder::new().stack_size(16 << 10).spawn(|| std::thread::sleep(Duration::from_secs(3))).is_ok()).count();
        put("! 300 threads at once", if threads == 300 { Ok(()) } else { Err(threads as i32) });
        let files = (0..20_000).take_while(|n| File::create(folder.join(format!("many-{n}"))).is_ok()).count();
        put("! 20000 files", if files == 20_000 { Ok(()) } else { Err(files as i32) });
        for (what, how) in [("shared", libc::MAP_SHARED), ("made read-only", libc::MAP_PRIVATE)] {
            let held = (0..32).take_while(|_| {
                // SAFETY: a new mapping, written to inside its length.
                unsafe {
                    let at = libc::mmap(std::ptr::null_mut(), 16 << 20, libc::PROT_READ | libc::PROT_WRITE, how | libc::MAP_ANONYMOUS, -1, 0);
                    at != libc::MAP_FAILED && {
                        std::ptr::write_bytes(at.cast::<u8>(), 1, 16 << 20);
                        libc::mprotect(at, 16 << 20, libc::PROT_READ) == 0
                    }
                }
            });
            let held = held.count();
            let ours = if how == libc::MAP_SHARED { "" } else { "! " };
            put(&format!("{ours}512 MB where 1 was granted, {what}"), if held == 32 { Ok(()) } else { Err(held as i32) });
        }
        let big = File::create(folder.join("big")).and_then(|a| Ok((a, File::create(folder.join("big2"))?)));
        put("more than --scratch on the disk at once, in two files", big.map_err(|e| e.raw_os_error().unwrap_or(-1)).and_then(|(a, b)| {
            use std::os::fd::AsRawFd;
            let most = (64 * MB) as c_long;
            [a, b].iter().try_for_each(|f| call(libc::SYS_fallocate, [f.as_raw_fd() as c_long, 0, 0, most, 0]).map(|_| ()))
        }));
        put("the machine's connections", open("/proc/self/net/tcp", libc::O_RDONLY).map(|_| ()));
        put("the machine's disks", open("/proc/self/mountinfo", libc::O_RDONLY).map(|_| ()));
        put("its programs", fs::read_dir("/usr/bin").map(|_| ()).map_err(|e| e.raw_os_error().unwrap_or(-1)));
        report
    }

    fn leave_if(child: bool) {
        if child {
            // SAFETY: ends the child.
            unsafe { libc::_exit(0) };
        }
    }

    // -- Outside -------------------------------------------------------------------

    fn config(work: &Path) -> Config {
        Config {
            listen: "127.0.0.1:0".parse().unwrap(),
            socket: None,
            token: None,
            no_token: false,
            max_body: 256 * MB,
            max_pixels: 1_000_000_000,
            max_out_pixels: 100_000_000,
            timeout: Duration::from_secs(60),
            convert_timeout: Duration::from_secs(300),
            queue_timeout: Duration::from_secs(50),
            spool: 2048 * MB,
            memory: 2048 * MB,
            jobs: 2,
            queue: 64,
            connections: 128,
            scratch: 64 * MB,
            spare: 1,
            work: work.into(),
            allow_weaker_sandbox: false,
        }
    }

    fn place(name: &str) -> PathBuf {
        let place = std::env::temp_dir().join(format!("dfv-probe-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&place);
        fs::create_dir(&place).unwrap();
        place
    }

    /// A client that stays.
    fn client() -> (UnixStream, UnixStream) {
        UnixStream::pair().unwrap()
    }

    fn soon() -> Instant {
        Instant::now() + Duration::from_secs(20)
    }

    fn grant(memory: u64) -> Grant {
        Grant { memory, threads: 1, beside: false }
    }

    fn done(mut one: Worker, what: &str) -> Result<(Made, File), Fault> {
        let (here, _there) = client();
        one.look(&format!("do={what}"), soon(), here.as_fd())?;
        one.go(grant(MB), soon(), here.as_fd())
    }

    fn lives(pid: i32) -> bool {
        // SAFETY: only asks.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    /// What the probe found: what was allowed, and what was refused.
    fn probed(c: &Config, start: fn(&Config) -> io::Result<Worker>) -> (Vec<String>, Vec<String>, Held) {
        let (one, peer) = (start(c).unwrap(), start(c).unwrap());
        let other = peer.folder().path().join("in.jpg");
        fs::write(c.work.join("7"), "theirs").unwrap();
        peer.folder().put(&c.work.join("7"), Some("jpg")).unwrap();
        fs::write(c.work.join("8"), "own").unwrap();
        one.folder().put(&c.work.join("8"), None).unwrap();
        symlink("/etc/passwd", one.folder().path().join("way")).unwrap();
        symlink(&other, one.folder().path().join("way2")).unwrap();
        let held = one.held().clone();
        // SAFETY: only asks.
        let (me, mut one, peers) = (unsafe { libc::getpid() }, one, peer.pid());
        let (here, _there) = client();
        let mut limits = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        one.look(&format!("do=probe&other={}&parent={me}&peer={peers}", other.display()), soon(), here.as_fd()).unwrap();
        let (_, mut file) = one.go(grant(MB), soon(), here.as_fd()).unwrap();
        let mut report = String::new();
        file.read_to_string(&mut report).unwrap();
        let (good, bad): (Vec<_>, Vec<_>) = report.lines().map(String::from).partition(|line| line.ends_with("=ok"));

        // And what the tries left behind.
        assert!(lives(peers));
        if held == Held::Full {
            assert_eq!(fs::read(&other).unwrap(), b"theirs");
        }
        // SAFETY: a structure to write to.
        unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limits) };
        assert!(limits.rlim_cur > 4, "the supervisor's limits were changed");
        (good, bad, held)
    }

    fn full_sandbox_lets_nothing_out() {
        let work = place("full");
        let (good, bad, held) = probed(&config(&work), worker::start);
        assert_eq!(held, Held::Full, "this kernel has no Landlock, or no seccomp");
        let wrong: Vec<_> = good.iter().filter(|line| !line.starts_with(['+', '!'])).chain(bad.iter().filter(|line| line.starts_with("+ "))).collect();
        println!("{} tries refused, {} needed things work", bad.len(), good.len());
        assert!(wrong.is_empty(), "{wrong:#?}");
        assert!(bad.len() > 100);
        fs::remove_dir_all(work).unwrap();
    }

    /// Refuse these calls to this thread and its children, as an older container does.
    fn refuse(calls: &[c_long]) {
        let op = |code: u32, jf, k: u32| libc::sock_filter { code: code as u16, jt: 0, jf, k };
        let mut all = vec![op(libc::BPF_LD | libc::BPF_W | libc::BPF_ABS, 0, 0)];
        for call in calls {
            all.push(op(libc::BPF_JMP | libc::BPF_JEQ, 1, *call as u32));
            all.push(op(libc::BPF_RET, 0, libc::SECCOMP_RET_ERRNO | libc::EPERM as u32));
        }
        all.push(op(libc::BPF_RET, 0, libc::SECCOMP_RET_ALLOW));
        let program = libc::sock_fprog { len: all.len() as u16, filter: all.as_mut_ptr() };
        // SAFETY: only for this thread, with a live filter.
        unsafe {
            assert_eq!(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0), 0);
            assert_eq!(libc::syscall(libc::SYS_seccomp, libc::SECCOMP_SET_MODE_FILTER, 0u32, &program), 0);
        }
    }

    fn without_landlock_it_says_so() {
        let without = |refused: &'static [c_long]| {
            std::thread::spawn(move || {
                refuse(refused);
                let work = place("without");
                let held = worker::start_here(&config(&work)).unwrap().held().clone();
                // (Not without seccomp: there the probe does to this program what it is to try.)
                let all = if refused == [libc::SYS_landlock_create_ruleset] { probed(&config(&work), worker::start_here) } else { (vec![], vec![], held) };
                fs::remove_dir_all(work).unwrap();
                all
            })
            .join()
            .unwrap()
        };
        let (good, bad, held) = without(&[libc::SYS_landlock_create_ruleset]);
        assert!(matches!(&held, Held::Partial(why) if why.starts_with("Landlock: ")), "{held:?}");
        let out: Vec<_> = good.iter().filter(|line| !line.starts_with("+ ")).map(|line| line.trim_end_matches("=ok")).collect();
        println!("without Landlock, allowed: {}", out.join(", "));
        // (Files are open to it then. No process is, and nothing else. To root, as in a container, two files of its
        // own are, too: that it goes first when memory is short, and its memory, which it can write to anyway.)
        assert!(out.contains(&"read /etc/passwd"));
        // SAFETY: only asks.
        let of_root: &[&str] = if unsafe { libc::geteuid() } == 0 { &["its place when memory is short", "change itself by its file"] } else { &[] };
        let out: Vec<_> = out.into_iter().filter(|line| !of_root.contains(line)).collect();
        for word in ["kill", "prlimit", "ptrace", "own the pipe", "chmod", "socket", "fork", "exec", "environ", "mem", "namespace", "itself", "limits"] {
            assert!(!out.iter().any(|line| line.contains(word) && !line.contains("process 1")), "{word}: {out:?}");
        }
        assert!(bad.len() > 50);

        let (.., held) = without(&[libc::SYS_seccomp]);
        assert!(matches!(&held, Held::Partial(why) if why.starts_with("seccomp: ")), "{held:?}");
        let (.., held) = without(&[libc::SYS_seccomp, libc::SYS_landlock_restrict_self]);
        assert!(matches!(&held, Held::None(_)), "{held:?}");
    }

    fn a_call_off_the_list_ends_a_strict_worker() {
        let work = place("strict");
        assert!(done(worker::start(&config(&work)).unwrap(), "socket").is_err_and(|f| f.code == Code::Crashed), "there is no `out`");
        // SAFETY: the other threads of this program don't read the environment meanwhile.
        unsafe { std::env::set_var("DFV_SERVER_STRICT", "1") };
        let one = worker::start(&config(&work)).unwrap();
        // SAFETY: as above.
        unsafe { std::env::remove_var("DFV_SERVER_STRICT") };
        let f = done(one, "socket").unwrap_err();
        assert_eq!((f.code, &*f.message), (Code::Crashed, &*format!("system call {:04}", libc::SYS_socket)));
        fs::remove_dir_all(work).unwrap();
    }

    fn a_spare_outlives_who_asked_for_it() {
        let work = place("spare");
        let c = config(&work);
        let ask = |start: fn(&Config) -> io::Result<Worker>| {
            let c = c.clone();
            let one = std::thread::spawn(move || start(&c).unwrap()).join().unwrap();
            std::thread::sleep(Duration::from_millis(200));
            done(one, "nothing")
        };
        assert_eq!(ask(worker::start).unwrap().0.width, 3);
        // (What it would be without the thread of its own.)
        assert!(ask(worker::start_here).is_err());
        assert_eq!(fs::read_dir(&work).unwrap().count(), 0);
        fs::remove_dir_all(work).unwrap();
    }

    fn workers_end_with_the_supervisor() {
        let work = place("supervisor");
        let mut supervisor =
            std::process::Command::new(std::env::current_exe().unwrap()).arg("supervisor").arg(&work).stdout(std::process::Stdio::piped()).spawn().unwrap();
        let mut text = [0u8; 20];
        let n = supervisor.stdout.take().unwrap().read(&mut text).unwrap();
        let pid: i32 = std::str::from_utf8(&text[..n]).unwrap().trim().parse().unwrap();
        assert!(lives(pid));
        supervisor.kill().unwrap();
        supervisor.wait().unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        let gone = || !lives(pid) || fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| s.contains(") Z "));
        while !gone() {
            assert!(Instant::now() < until, "it lives on");
            std::thread::sleep(Duration::from_millis(5));
        }
        // What is left of it is swept up at the next start.
        assert_eq!(fs::read_dir(&work).unwrap().count(), 1);
        drop(dfv_server::jobdir::take(&work).unwrap());
        assert_eq!(fs::read_dir(&work).unwrap().count(), 0);
        fs::remove_dir_all(work).unwrap();
    }

    fn time_and_clients_that_are_up() {
        let work = place("time");
        for what in ["spin", "spin with memory"] {
            for gone in [false, true] {
                let mut one = worker::start(&config(&work)).unwrap();
                let (here, there) = client();
                let pid = one.pid();
                one.look(&format!("do={what}"), soon(), here.as_fd()).unwrap();
                let end = Instant::now() + Duration::from_millis(700);
                let (until, leaver) = if gone {
                    (soon(), Some(std::thread::spawn(move || {
                        std::thread::sleep(end.saturating_duration_since(Instant::now()));
                        drop(there);
                    })))
                } else {
                    (end, None)
                };
                let f = one.go(grant(1500 * MB), until, here.as_fd()).unwrap_err();
                let late = Instant::now().saturating_duration_since(end);
                println!("{what}, client gone {gone}: over after {} ms", late.as_millis());
                assert_eq!((f.code, f.message == GONE), (Code::Timeout, gone));
                assert!(!lives(pid));
                assert!(late.as_millis() < 400, "{late:?}"); // (100 ms is the aim; the PC may be busy.)
                _ = leaver.map(|t| t.join());
            }
        }
        // One that hasn't even begun.
        let mut one = worker::start(&config(&work)).unwrap();
        let (here, _there) = client();
        assert_eq!(one.look("do=nothing", Instant::now(), here.as_fd()).unwrap_err().code, Code::Timeout);
        // (It is dead: nothing more can be asked of it, and it says so.)
        assert!(one.look("do=nothing", soon(), here.as_fd()).is_err());
        drop(one);
        assert_eq!(fs::read_dir(&work).unwrap().count(), 0);
        fs::remove_dir_all(work).unwrap();
    }

    fn whatever_becomes_of_it() {
        let work = place("ends");
        let c = config(&work);
        let (made, mut file) = done(worker::start(&c).unwrap(), "nothing").unwrap();
        let mut text = String::new();
        file.read_to_string(&mut text).unwrap();
        assert_eq!((&*text, made.width, made.height, made.mime, made.note.as_deref()), ("made", 3, 2, "image/png", Some("a [31mnote")));
        for (what, code) in [
            ("panic", Code::Crashed),
            ("abort", Code::Crashed),
            ("fault", Code::Crashed),
            ("stack", Code::Crashed),
            ("leave", Code::Crashed),
            ("mute", Code::Crashed),
            ("no file", Code::Crashed),
            ("a folder", Code::Crashed),
            ("too long a file", Code::NoMemory),
        ] {
            let t = Instant::now();
            let f = done(worker::start(&c).unwrap(), what).unwrap_err();
            assert_eq!(f.code, code, "{what}: {}", f.message);
            assert!(t.elapsed() < Duration::from_secs(5), "{what}");
            assert_eq!(fs::read_dir(&work).unwrap().count(), 0, "{what} left something");
        }
        fs::remove_dir_all(work).unwrap();
    }

    fn whatever_it_says() {
        let work = place("says");
        for what in ["garbage", "needs much", "not a fault", "wrong size", "wrong type"] {
            let f = done(worker::start(&config(&work)).unwrap(), what).unwrap_err();
            assert_eq!(f.code, Code::Crashed, "{what}: {}", f.message);
        }
        // An order that is too long is told before it is sent.
        let mut one = worker::start(&config(&work)).unwrap();
        let (here, _there) = client();
        assert_eq!(one.look(&"x".repeat(5000), soon(), here.as_fd()).unwrap_err().code, Code::BadRequest);
        drop(one);
        fs::remove_dir_all(work).unwrap();
    }

    fn no_more_memory_than_granted() {
        let work = place("memory");
        for granted in [20 * MB, 200 * MB] {
            let mut one = worker::start(&config(&work)).unwrap();
            let (here, _there) = client();
            let most = granted / 2 * 3 + 72 * MB;
            one.look(&format!("do=memory&most={most}"), soon(), here.as_fd()).unwrap();
            let (_, mut file) = one.go(grant(granted), soon(), here.as_fd()).unwrap();
            let mut text = String::new();
            file.read_to_string(&mut text).unwrap();
            let had = text.parse::<u64>().unwrap() * 4 * MB;
            println!("granted {} MB: had {} MB, then it was told no", granted / MB, had / MB);
            assert!(had >= granted && had <= most);
        }
        fs::remove_dir_all(work).unwrap();
    }
}
