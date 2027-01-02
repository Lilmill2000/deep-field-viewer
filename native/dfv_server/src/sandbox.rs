//! How a worker locks itself in: limits, Landlock, seccomp (ENGINE_DESIGN 5.2). It is the
//! wall around files that strangers made: what is not named here is refused.
//!
//! Landlock says which files there are; seccomp which system calls. Each covers what the
//! other can't: Landlock knows nothing of `chmod`, of `prlimit` and (before its sixth
//! version) of signals, and seccomp can't read a file's name.
//!
//! `RLIMIT_DATA` holds the engine to its share. It does not hold a worker that was taken
//! over, which can have memory that isn't counted there (made read-only, say), and no limit
//! of a process counts its threads or its files: the supervisor does (`worker::Watched`). In
//! a container the workers are the first to go when memory is short (`oom_score_adj`).

use std::ffi::{CStr, CString};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use libc::{c_int, c_long, c_ulong, c_void, sock_filter};

use crate::calls;

/// How much of it there was on this machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Held {
    Full,
    /// What is missing.
    Partial(String),
    None(String),
}

/// What a worker may take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bounds {
    /// Seconds of all its threads together.
    pub cpu: u64,
    /// Bytes of one file.
    pub scratch: u64,
    /// Bytes of memory: the hard limit.
    pub memory: u64,
    /// Whether a system call that isn't on the list ends the process, and is told. Else it
    /// is only refused: a C library that is newer than the list tries one, and does without.
    pub strict: bool,
}

/// Bytes of memory for looking at a picture, before it is granted any.
pub const LOOKING: u64 = dfv_jobs::needs::A_THREAD;

/// From here on this process has `folder` and what it needs to read, and nothing else.
/// To be called before the first thread is made: a thread that is there already would stay
/// outside.
pub fn enter(folder: &Path, bounds: &Bounds) -> Result<Held, String> {
    let threads = std::fs::read_dir("/proc/self/task").map_err(|e| format!("/proc can't be read: {e}"))?.count();
    if threads != 1 {
        return Err(format!("{threads} threads are there already"));
    }
    // (First of all, as the file belongs to root once this process can't be dumped.)
    std::fs::write("/proc/self/oom_score_adj", "1000").map_err(|e| format!("oom_score_adj: {e}"))?;
    told("PR_SET_NO_NEW_PRIVS", prctl(libc::PR_SET_NO_NEW_PRIVS, 1))?;
    hide().map_err(|e| format!("PR_SET_DUMPABLE: {e}"))?;
    told("PR_SET_PDEATHSIG", prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as c_ulong))?;

    limit(libc::RLIMIT_CORE, 0, 0)?;
    limit(libc::RLIMIT_CPU, bounds.cpu, bounds.cpu)?; // (A soft one would end it with a dump.)
    limit(libc::RLIMIT_FSIZE, bounds.scratch, bounds.scratch)?;
    limit(libc::RLIMIT_NOFILE, 256, 256)?;
    limit(libc::RLIMIT_DATA, LOOKING.min(bounds.memory), bounds.memory)?;
    // (The supervisor goes before them, however many threads they have, and whatever `nice`
    // it was started with: nobody may go back to 5 from there.)
    // SAFETY: only for this process.
    told("setpriority", unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, (libc::getpriority(libc::PRIO_PROCESS, 0) + 5).min(19)) }.into())?;

    let missing: Vec<String> = [("Landlock", landlock(folder)), ("seccomp", seccomp(bounds.strict))]
        .into_iter()
        .filter_map(|(what, held)| held.err().map(|e| format!("{what}: {e}")))
        .collect();
    Ok(match missing.len() {
        0 => Held::Full,
        1 => Held::Partial(missing.concat()),
        _ => Held::None(missing.join("; ")),
    })
}

/// No process of the same user can read this one's memory or environment, and no crash
/// leaves a dump of it.
pub fn hide() -> io::Result<()> {
    answer(prctl(libc::PR_SET_DUMPABLE, 0)).map(|_| ())
}

fn prctl(what: c_int, value: c_ulong) -> c_long {
    // SAFETY: these take a number, and zeros behind it.
    unsafe { libc::prctl(what, value, 0 as c_ulong, 0 as c_ulong, 0 as c_ulong).into() }
}

fn answer(n: c_long) -> io::Result<c_long> {
    if n < 0 { Err(io::Error::last_os_error()) } else { Ok(n) }
}

fn told(what: &str, n: c_long) -> Result<(), String> {
    answer(n).map(|_| ()).map_err(|e| format!("{what}: {e}"))
}

/// Never above the hard limit that is there: it can't be raised.
fn limit(what: libc::__rlimit_resource_t, soft: u64, hard: u64) -> Result<(), String> {
    let mut old = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: structures of its own, one to write to and one to read.
    unsafe {
        told("getrlimit", libc::getrlimit(what, &mut old).into())?;
        let new = libc::rlimit { rlim_cur: soft.min(old.rlim_max), rlim_max: hard.min(old.rlim_max) };
        told("setrlimit", libc::setrlimit(what, &new).into())
    }
}

// -- Landlock ----------------------------------------------------------------------

// (linux/landlock.h; the crate has no names for these.)
const WRITE_FILE: u64 = 1 << 1;
const READ_FILE: u64 = 1 << 2;
const READ_DIR: u64 = 1 << 3;
const REMOVE_FILE: u64 = 1 << 5;
const MAKE_REG: u64 = 1 << 8;
const TRUNCATE: u64 = 1 << 14;
const RULE_PATH_BENEATH: c_int = 1;
const CREATE_RULESET_VERSION: u32 = 1;

/// What is refused unless a rule allows it.
#[repr(C)]
struct Handled {
    files: u64,
    /// Ports to listen at and to connect to.
    net: u64,
    /// Sockets without a file, and signals to processes outside.
    scoped: u64,
}

#[repr(C, packed)]
struct Beneath {
    allowed: u64,
    parent: c_int,
}

/// What there is to read: the libraries that are loaded when they are needed, fonts, and
/// what the engine and the C library ask of memory and processors. (Of /proc/self no more:
/// the machine's connections and mounts are in there, too.)
const READ: [&CStr; 15] = [
    c"/usr/lib",
    c"/usr/lib64",
    c"/usr/local/lib",
    c"/lib",
    c"/lib64",
    c"/etc/ld.so.cache",
    c"/etc/fonts",
    c"/usr/share/fonts",
    c"/usr/local/share/fonts",
    c"/proc/self/cgroup",
    c"/proc/self/statm",
    c"/proc/self/status",
    c"/proc/meminfo",
    c"/sys/fs/cgroup",
    c"/sys/devices/system/cpu",
];

fn landlock(folder: &Path) -> io::Result<()> {
    // SAFETY: plain calls, each with live structures of the size it is told. The handle of
    // the rules is ours and closed once.
    unsafe {
        let version = answer(libc::syscall(libc::SYS_landlock_create_ruleset, 0usize, 0usize, CREATE_RULESET_VERSION))?;
        let handled = Handled {
            // (Each version knows more: 13 kinds of access, then links between folders,
            // cutting a file short, the devices' `ioctl`.)
            files: match version {
                ..=1 => (1 << 13) - 1,
                2 => (1 << 14) - 1,
                3 | 4 => (1 << 15) - 1,
                _ => (1 << 16) - 1,
            },
            net: if version >= 4 { 3 } else { 0 },
            scoped: if version >= 6 { 3 } else { 0 },
        };
        let size = match version {
            ..=3 => 8usize,
            4 | 5 => 16,
            _ => 24,
        };
        let rules = answer(libc::syscall(libc::SYS_landlock_create_ruleset, &handled, size, 0u32))? as c_int;
        let all = READ.iter().try_for_each(|path| allow(rules, path, READ_FILE | READ_DIR, true)).and_then(|()| {
            let folder = CString::new(folder.as_os_str().as_bytes())?;
            allow(rules, &folder, (READ_FILE | READ_DIR | WRITE_FILE | REMOVE_FILE | MAKE_REG | TRUNCATE) & handled.files, false)
        });
        let held = all.and_then(|()| answer(libc::syscall(libc::SYS_landlock_restrict_self, rules, 0u32)));
        libc::close(rules);
        held.map(|_| ())
    }
}

/// Allow `access` to `path` and what is in it. One that isn't there is passed over, if it `may` be.
unsafe fn allow(rules: c_int, path: &CStr, access: u64, may: bool) -> io::Result<()> {
    let parent = libc::open(path.as_ptr(), libc::O_PATH | libc::O_CLOEXEC);
    if parent < 0 {
        return if may { Ok(()) } else { Err(io::Error::last_os_error()) };
    }
    let mut is: libc::stat = std::mem::zeroed();
    answer(libc::fstat(parent, &mut is).into())?;
    let folder = is.st_mode & libc::S_IFMT == libc::S_IFDIR;
    let beneath = Beneath { allowed: if folder { access } else { access & !READ_DIR }, parent };
    answer(libc::syscall(libc::SYS_landlock_add_rule, rules, RULE_PATH_BENEATH, &beneath, 0u32))?;
    // (Those of /proc stay open. A rule holds for the inode, and the system makes a new one
    // for these when it has let go of the name for want of memory.)
    if !path.to_bytes().starts_with(b"/proc/") {
        libc::close(parent);
    }
    Ok(())
}

// -- seccomp -----------------------------------------------------------------------

// Two calls no filter is asked about, on x86-64 (kernel/seccomp.c: "Our single exception to
// filtering"): `uretprobe` (335), from Linux 6.11 on, and `uprobe` (336), from 6.18 on. They are for
// the page that a tracer of root's puts into a process. From anywhere else the first ends the
// process that calls it, by SIGILL, and the second answers ENXIO: neither is a way out.

/// The flags with which the C library makes a thread, and none else: VM, FS, FILES,
/// SIGHAND, THREAD, SYSVSEM, SETTLS, PARENT_SETTID, CHILD_CLEARTID.
const A_THREAD: u32 = 0x003d_0f00;

const ALLOW: u32 = libc::SECCOMP_RET_ALLOW;
const fn refuse(why: c_int) -> u32 {
    libc::SECCOMP_RET_ERRNO | why as u32
}

/// Where `seccomp_data` has the call's number, its processor, and the lower half of its
/// argument `n`. (Both processors put that first.)
const NUMBER: u32 = 0;
const ARCH: u32 = 4;
const fn argument(n: u32) -> u32 {
    16 + 8 * n
}

fn load(at: u32) -> sock_filter {
    sock_filter { code: (libc::BPF_LD | libc::BPF_W | libc::BPF_ABS) as u16, jt: 0, jf: 0, k: at }
}

/// Go on if it is `k`, else pass over `over` of them.
fn unless(k: u32, over: usize) -> sock_filter {
    let jf = over.try_into().expect("a short way");
    sock_filter { code: (libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K) as u16, jt: 0, jf, k }
}

fn give(k: u32) -> sock_filter {
    sock_filter { code: (libc::BPF_RET | libc::BPF_K) as u16, jt: 0, jf: 0, k }
}

/// Go on if none of the bits `k` is set, else pass over `over` of them.
fn without(k: u32, over: usize) -> sock_filter {
    sock_filter { code: (libc::BPF_JMP | libc::BPF_JSET | libc::BPF_K) as u16, jt: over.try_into().expect("a short way"), jf: 0, k }
}

/// Argument `n` is one of `these`: allowed. Else EPERM.
fn one_of(n: u32, these: &[u32]) -> Vec<sock_filter> {
    let each = these.iter().flat_map(|k| [unless(*k, 1), give(ALLOW)]);
    [load(argument(n))].into_iter().chain(each).chain([give(refuse(libc::EPERM))]).collect()
}

/// The filter of a process with the number `me`.
fn filter(me: u32, strict: bool) -> Vec<sock_filter> {
    let eperm = || vec![give(refuse(libc::EPERM))];
    // Another's limits can be set with it, the supervisor's too: only this one's are told.
    let limits = vec![
        load(argument(0)),
        unless(0, 5),
        load(argument(2)),
        unless(0, 3),
        load(argument(2) + 4),
        unless(0, 1),
        give(ALLOW),
        give(refuse(libc::EPERM)),
    ];
    // Memory that `RLIMIT_DATA` doesn't count: shared with nobody's file, or a stack.
    let (shared, stack) = ((libc::MAP_SHARED | libc::MAP_ANONYMOUS) as u32, libc::MAP_GROWSDOWN as u32);
    let maps = vec![
        load(argument(3)),
        without(stack, 2),
        sock_filter { code: (libc::BPF_ALU | libc::BPF_AND | libc::BPF_K) as u16, jt: 0, jf: 0, k: shared },
        unless(shared, 1),
        give(refuse(libc::EPERM)),
        give(ALLOW),
    ];
    // (No `F_SETFL`, `F_SETOWN`, `F_SETSIG`: with those a pipe sends its owner, which may be
    // the supervisor, any signal.)
    let files = [libc::F_GETFD, libc::F_SETFD, libc::F_GETFL, libc::F_DUPFD_CLOEXEC].map(|k| k as u32);
    let mut asked: Vec<(c_long, Vec<sock_filter>)> = vec![
        (libc::SYS_clone, one_of(0, &[A_THREAD])),
        // (Its flags are in memory, where they can't be looked at: the C library falls back to `clone`.)
        (libc::SYS_clone3, vec![give(refuse(libc::ENOSYS))]),
        (libc::SYS_tgkill, one_of(0, &[me])),
        (libc::SYS_prlimit64, limits),
        (libc::SYS_mmap, maps),
        // (It takes the whole disk in an instant. The engine does without.)
        (libc::SYS_fallocate, vec![give(refuse(libc::EOPNOTSUPP))]),
        (libc::SYS_fcntl, one_of(1, &files)),
        (libc::SYS_prctl, one_of(0, &[libc::PR_SET_NAME as u32, libc::PR_SET_VMA as u32])),
        (libc::SYS_ioctl, vec![give(refuse(libc::ENOTTY))]),
    ];
    asked.extend(calls::MODES.iter().map(|call| (*call, eperm())));

    let ours = sock_filter { jt: 1, ..unless(calls::ARCH, 0) };
    let mut all = vec![load(ARCH), ours, give(libc::SECCOMP_RET_KILL_PROCESS), load(NUMBER)];
    for call in calls::ALLOWED {
        all.extend([unless(*call as u32, 1), give(ALLOW)]);
    }
    for (call, body) in asked {
        all.push(unless(call as u32, body.len()));
        all.extend(body);
    }
    all.push(give(if strict { libc::SECCOMP_RET_TRAP } else { refuse(libc::ENOSYS) }));
    all
}

fn seccomp(strict: bool) -> io::Result<()> {
    if strict {
        tell_it();
    }
    // SAFETY: only asks.
    let mut all = filter(unsafe { libc::getpid() } as u32, strict);
    let program = libc::sock_fprog { len: all.len() as u16, filter: all.as_mut_ptr() };
    // SAFETY: the filter outlives the call, which copies it.
    answer(unsafe { libc::syscall(libc::SYS_seccomp, libc::SECCOMP_SET_MODE_FILTER, 0u32, &program) }).map(|_| ())
}

/// The system call that isn't on the list becomes the worker's last words.
fn tell_it() {
    extern "C" fn on_sys(_: c_int, info: *mut libc::siginfo_t, _: *mut c_void) {
        // SAFETY: what the system tells of this signal: the address it came from, then the
        // call's number. Only plain calls that are on the list.
        unsafe {
            let call = info.cast::<u8>().add(24).cast::<c_int>().read();
            let mut text = *b"fault=crashed\nmessage=system call 0000\n\n";
            let (mut n, mut at) = (call, text.len() - 3);
            while n > 0 && text[at] == b'0' {
                text[at] += (n % 10) as u8;
                (n, at) = (n / 10, at - 1);
            }
            libc::write(crate::worker::SAY, text.as_ptr().cast(), text.len());
            libc::_exit(1);
        }
    }
    // SAFETY: a handler of the form that SA_SIGINFO asks for.
    unsafe {
        let mut how: libc::sigaction = std::mem::zeroed();
        how.sa_sigaction = on_sys as *const () as usize;
        how.sa_flags = libc::SA_SIGINFO;
        libc::sigaction(libc::SIGSYS, &how, std::ptr::null_mut());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What `filter` answers to a call.
    fn run(all: &[sock_filter], arch: u32, call: c_long, args: [u64; 6]) -> u32 {
        let mut data = [0u32; 16];
        (data[0], data[1]) = (call as u32, arch);
        for (n, arg) in args.iter().enumerate() {
            (data[4 + 2 * n], data[5 + 2 * n]) = (*arg as u32, (*arg >> 32) as u32);
        }
        let (mut at, mut held) = (0, 0);
        loop {
            let one = all[at];
            at += 1;
            match one.code as u32 & 7 {
                libc::BPF_ALU => held &= one.k,
                libc::BPF_LD => held = data[one.k as usize / 4],
                libc::BPF_JMP if one.code as u32 & libc::BPF_JSET != 0 => at += usize::from(if held & one.k != 0 { one.jt } else { one.jf }),
                libc::BPF_JMP => at += usize::from(if held == one.k { one.jt } else { one.jf }),
                libc::BPF_RET => return one.k,
                _ => unreachable!(),
            }
        }
    }

    #[test]
    fn the_filter() {
        let all = filter(77, false);
        assert!(all.len() < libc::BPF_MAXINSNS as usize);
        let ask = |call, args| run(&all, calls::ARCH, call, args);
        let none = [0; 6];
        let (eperm, enosys) = (refuse(libc::EPERM), refuse(libc::ENOSYS));
        for call in calls::ALLOWED {
            assert_eq!(ask(*call, [u64::MAX; 6]), ALLOW, "{call}");
        }
        for call in calls::MODES {
            assert_eq!(ask(*call, none), eperm, "{call}");
        }
        use libc::*;
        // (A list of its own: nobody is to add one of these without a look here.)
        for call in [
            SYS_execve, SYS_execveat, SYS_kill, SYS_tkill, SYS_rt_sigqueueinfo, SYS_rt_tgsigqueueinfo, SYS_pidfd_open, SYS_pidfd_getfd,
            SYS_pidfd_send_signal, SYS_ptrace, SYS_process_vm_readv, SYS_process_vm_writev, SYS_socket, SYS_socketpair, SYS_connect,
            SYS_bind, SYS_sendmsg, SYS_sendto, SYS_memfd_create, SYS_io_uring_setup, SYS_unshare, SYS_setns, SYS_mount, SYS_chroot,
            SYS_pivot_root, SYS_bpf, SYS_perf_event_open, SYS_userfaultfd, SYS_keyctl, SYS_add_key, SYS_setrlimit, SYS_linkat,
            SYS_symlinkat, SYS_mkdirat, SYS_mknodat, SYS_truncate, SYS_fchown, SYS_fchownat, SYS_utimensat, SYS_setxattr,
            SYS_sched_setaffinity, SYS_sched_setscheduler, SYS_setpriority, SYS_shmget, SYS_msgget, SYS_semget, SYS_mq_open,
            SYS_inotify_init1, SYS_fanotify_init, SYS_open_by_handle_at, SYS_seccomp, SYS_personality, SYS_kcmp, SYS_splice, SYS_pipe2,
            SYS_process_madvise, SYS_openat2, 0x4000_0000, 0x4000_0000 | SYS_openat, -1,
        ] {
            assert_eq!(ask(call, none), enosys, "{call}");
        }
        assert_eq!(ask(SYS_clone3, none), enosys);
        assert_eq!(ask(SYS_ioctl, none), refuse(ENOTTY));
        assert_eq!(run(&all, 0x4000_0003, SYS_read, none), SECCOMP_RET_KILL_PROCESS);
        assert_eq!(run(&filter(77, true), calls::ARCH, SYS_kill, none), SECCOMP_RET_TRAP);

        for (flags, answer) in [
            (MAP_PRIVATE, ALLOW),
            (MAP_SHARED, ALLOW),
            (MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE | MAP_FIXED | MAP_STACK, ALLOW),
            (MAP_SHARED | MAP_ANONYMOUS, eperm),
            (MAP_SHARED_VALIDATE | MAP_ANONYMOUS | MAP_NORESERVE, eperm),
            (MAP_PRIVATE | MAP_ANONYMOUS | MAP_GROWSDOWN, eperm),
            (MAP_SHARED | MAP_GROWSDOWN, eperm),
        ] {
            assert_eq!(ask(SYS_mmap, [0, 1, 3, flags as u64, u64::MAX, 0]), answer, "{flags:x}");
        }
        assert_eq!(ask(SYS_fallocate, none), refuse(EOPNOTSUPP));

        let first = |n: u64| [n, 0, 0, 0, 0, 0];
        let second = |n: c_int| [0, n as u64, 0, 0, 0, 0];
        assert_eq!(ask(SYS_clone, first(A_THREAD.into())), ALLOW);
        for flags in [SIGCHLD as u64, 0, A_THREAD as u64 | CLONE_NEWUSER as u64, A_THREAD as u64 & !(CLONE_THREAD as u64), CLONE_VFORK as u64] {
            assert_eq!(ask(SYS_clone, first(flags)), eperm, "{flags:x}");
        }
        assert_eq!((ask(SYS_tgkill, first(77)), ask(SYS_tgkill, first(78)), ask(SYS_tgkill, first(0))), (ALLOW, eperm, eperm));
        assert_eq!(ask(SYS_prlimit64, [0, 7, 0, 99, 0, 0]), ALLOW);
        for (pid, new) in [(1, 0), (77, 0), (0, 99), (0, 1 << 32), (78, 99)] {
            assert_eq!(ask(SYS_prlimit64, [pid, 7, new, 0, 0, 0]), eperm, "{pid} {new}");
        }
        for what in [F_GETFD, F_SETFD, F_GETFL, F_DUPFD_CLOEXEC] {
            assert_eq!(ask(SYS_fcntl, second(what)), ALLOW);
        }
        // (10: F_SETSIG.)
        for what in [F_SETFL, F_SETOWN, 10, F_SETLEASE, F_NOTIFY, F_SETPIPE_SZ, F_ADD_SEALS, F_DUPFD, F_SETLKW] {
            assert_eq!(ask(SYS_fcntl, second(what)), eperm, "{what}");
        }
        assert_eq!((ask(SYS_prctl, first(PR_SET_NAME as u64)), ask(SYS_prctl, first(PR_SET_VMA as u64))), (ALLOW, ALLOW));
        for what in [PR_SET_PDEATHSIG, PR_SET_DUMPABLE, PR_SET_SECCOMP, PR_SET_MM, PR_SET_PTRACER, PR_CAPBSET_DROP] {
            assert_eq!(ask(SYS_prctl, first(what as u64)), eperm, "{what}");
        }
    }

    /// Arm's list can't be tried here: it has to be this one, but for the calls that
    /// processor doesn't have.
    #[test]
    fn the_lists_of_both_processors_say_the_same() {
        let names = |text: &'static str| {
            let list = text.split_once("ALLOWED: &[c_long] = &[").unwrap().1;
            let plain = list.lines().filter(|line| !line.trim_start().starts_with("//"));
            let mut all: Vec<&str> = plain.flat_map(|line| line.split([',', ' ', '[', ']', ';'])).filter(|word| word.starts_with("SYS_")).collect();
            all.sort();
            let n = all.len();
            all.dedup();
            assert_eq!(all.len(), n, "one is there twice");
            all
        };
        let old = "open stat lstat access readlink unlink rename poll time arch_prctl chmod".split(' ').map(|name| format!("SYS_{name}"));
        let old: Vec<String> = old.collect();
        let mut here: Vec<&str> = names(include_str!("calls_x86_64.rs")).into_iter().filter(|name| !old.iter().any(|old| old == name)).collect();
        here.push("SYS_ppoll");
        here.sort();
        assert_eq!(here, names(include_str!("calls_aarch64.rs")));
    }
}
