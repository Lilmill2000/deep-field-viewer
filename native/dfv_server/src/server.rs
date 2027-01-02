//! The server as a program: its door, its threads, how it begins and how it ends.

use std::ffi::OsString;
use std::io::{self, ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, TcpListener, TcpStream};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::config::Config;
use crate::http::{Conn, Stream};
use crate::queue::{self, Queue, Spool};
use crate::routes::{self, Server};
use crate::sandbox::{self, Held};
use crate::{jobdir, log, worker};

/// 1: no picture is begun any more.
static ENDING: AtomicI32 = AtomicI32::new(0);
/// Connections there are.
static OPEN: AtomicUsize = AtomicUsize::new(0);
/// Beyond `--connections`, so many more are told that there are too many.
const TOLD: usize = 32;
/// For those at work when the server is told to end. (`docker stop` kills after 10 s.)
const LAST: Duration = Duration::from_secs(8);
const STACK: usize = 512 << 10;
/// How long a connection waits for its thread. (A worker that has taken all there are is ended
/// sooner: `Queue::watch`.)
const NO_THREAD: Duration = Duration::from_millis(500);

fn config(args: &[OsString]) -> Result<Config, String> {
    Config::read(args, &|name| std::env::var_os(name))
}

/// Ask the server that runs with the same options.
pub fn check(args: &[OsString]) -> Result<(), String> {
    // (The token may be in its environment, too.)
    sandbox::hide().map_err(|e| e.to_string())?;
    let c = config(args)?;
    let wait = Some(Duration::from_secs(5));
    let ask = |s: &mut dyn ReadWrite| -> io::Result<String> {
        s.write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\n\r\n")?;
        let mut told = String::new();
        s.take(10_000).read_to_string(&mut told)?;
        Ok(told)
    };
    let told = match &c.socket {
        Some(path) => UnixStream::connect(path).and_then(|mut s| {
            s.set_read_timeout(wait)?;
            ask(&mut s)
        }),
        None => {
            let mut to = c.listen;
            match to.ip() {
                IpAddr::V4(ip) if ip.is_unspecified() => to.set_ip(Ipv4Addr::LOCALHOST.into()),
                IpAddr::V6(ip) if ip.is_unspecified() => to.set_ip(Ipv6Addr::LOCALHOST.into()),
                _ => {}
            }
            TcpStream::connect_timeout(&to, Duration::from_secs(5)).and_then(|mut s| {
                s.set_read_timeout(wait)?;
                ask(&mut s)
            })
        }
    };
    match told {
        Ok(told) if told.starts_with("HTTP/1.1 200 ") => Ok(()),
        Ok(_) => Err("dfv-server doesn't answer as it should.".into()),
        Err(e) => Err(format!("dfv-server can't be reached: {e}")),
    }
}

trait ReadWrite: Read + Write {}
impl<T: Read + Write> ReadWrite for T {}

enum Door {
    Tcp(TcpListener),
    Unix(UnixListener),
}

impl Door {
    fn open(c: &Config) -> Result<Door, String> {
        let Some(path) = &c.socket else {
            return TcpListener::bind(c.listen).map(Door::Tcp).map_err(|e| format!("dfv-server can't listen on {}: {e}", c.listen));
        };
        let failed = |e: io::Error| format!("dfv-server can't listen on {}: {e}", path.display());
        // One that an earlier server left is taken away, and nothing else.
        if std::fs::symlink_metadata(path).is_ok_and(|is| is.file_type().is_socket()) {
            if UnixStream::connect(path).is_ok() {
                return Err(format!("Another program listens on {} already.", path.display()));
            }
            std::fs::remove_file(path).map_err(failed)?;
        }
        let door = UnixListener::bind(path).map_err(failed)?;
        std::fs::set_permissions(path, PermissionsExt::from_mode(0o660)).map_err(failed)?;
        Ok(Door::Unix(door))
    }

    /// Where it is. (The port may have been 0: any.)
    fn address(&self, c: &Config) -> String {
        match self {
            Door::Tcp(door) => door.local_addr().unwrap_or(c.listen).to_string(),
            Door::Unix(_) => c.socket.as_ref().map_or(String::new(), |path| path.display().to_string()),
        }
    }

    fn fd(&self) -> i32 {
        match self {
            Door::Tcp(door) => door.as_raw_fd(),
            Door::Unix(door) => door.as_raw_fd(),
        }
    }

    fn accept(&self) -> io::Result<Box<dyn Stream + Send>> {
        match self {
            Door::Tcp(door) => {
                let s = door.accept()?.0;
                s.set_nodelay(true)?;
                Ok(Box::new(Conn::new(s)?))
            }
            Door::Unix(door) => Ok(Box::new(Conn::new(door.accept()?.0)?)),
        }
    }
}

/// SIGTERM and SIGINT, as something to wait for. (Before there is another thread.)
fn signals() -> io::Result<OwnedFd> {
    // SAFETY: a set that is filled in before it is used; the new handle is ours.
    unsafe {
        let mut set = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGTERM);
        libc::sigaddset(&mut set, libc::SIGINT);
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        let fd = libc::signalfd(-1, &set, libc::SFD_CLOEXEC);
        if fd < 0 { Err(io::Error::last_os_error()) } else { Ok(OwnedFd::from_raw_fd(fd)) }
    }
}

/// Whether `fds` have something, within `ms` (-1: whenever that is).
fn any<const N: usize>(fds: [i32; N], ms: i32) -> [bool; N] {
    let mut all = fds.map(|fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 });
    // SAFETY: as many live pollfds as it is told.
    unsafe { libc::poll(all.as_mut_ptr(), N as libc::nfds_t, ms) };
    all.map(|one| one.revents != 0)
}

/// What this process is to be before it does anything.
fn prepare() {
    // SAFETY: plain calls; `limit` is a live structure.
    unsafe {
        // No worker reads its memory, or the token in its environment.
        libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0);
        libc::umask(0o077);
        // Handles for every connection, its file, its worker's pipes and folder.
        let mut limit = std::mem::zeroed();
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) == 0 {
            limit.rlim_cur = limit.rlim_max.min(65_536).max(limit.rlim_cur);
            libc::setrlimit(libc::RLIMIT_NOFILE, &limit);
        }
    }
}

/// Whether `folder` lies in memory.
fn in_memory(folder: &std::fs::File) -> bool {
    // SAFETY: an open folder and a live structure.
    unsafe {
        let mut disk: libc::statfs = std::mem::zeroed();
        libc::fstatfs(folder.as_raw_fd(), &mut disk) == 0 && disk.f_type == libc::TMPFS_MAGIC
    }
}

/// Serve, until it is told to end.
pub fn run(args: &[OsString]) -> Result<(), String> {
    let mut c = config(args)?;
    prepare();
    let signals = signals().map_err(|e| format!("dfv-server can't start: {e}"))?;
    // (Its lock is held for as long as the server runs: it is kept in `Queue`.)
    let taken = jobdir::take(&c.work).or_else(|e| match e.kind() {
        ErrorKind::PermissionDenied if Spool::open_up(&c.work) => jobdir::take(&c.work),
        _ => Err(e),
    });
    let work = taken.map_err(|e| {
        // SAFETY: both only ask.
        let (user, group) = unsafe { (libc::geteuid(), libc::getegid()) };
        let why = if e.kind() == ErrorKind::WouldBlock { "another dfv-server uses it".into() } else { e.to_string() };
        format!("dfv-server can't use its working folder {} (as user {user}, group {group}): {why}", c.work.display())
    })?;
    if in_memory(&work) {
        log::line(&format!("warning: {} lies in memory: what is put down there counts as memory", c.work.display()));
    }
    c.scratch = c.scratch.min(queue::disk_left(&c.work) / 2);
    let door = Door::open(&c)?;
    let c: &'static Config = Box::leak(Box::new(c));
    let spool = Spool::new(&c.work, c.spool).map_err(|e| format!("dfv-server can't use its working folder: {e}"))?;

    // One worker says how well they are locked in, and what there is to read and write.
    // (So no library of the engine's is ever loaded here.)
    let until = Instant::now() + Duration::from_secs(30);
    let first = worker::start(c).map_err(|e| format!("dfv-server can't start a worker: {e}"))?;
    let held = first.held().clone();
    if let Held::Partial(what) | Held::None(what) = &held {
        if !c.allow_weaker_sandbox {
            return Err(format!(
                "This system can't lock in the processes that read the pictures as it should: {what}. \
                 A hostile picture could then reach more than it may, so dfv-server doesn't start. \
                 --allow-weaker-sandbox lets it run all the same, one picture at a time."
            ));
        }
        log::line(&format!("warning: the workers are not locked in as they should be: {what}. One picture at a time."));
    }
    let weaker = held != Held::Full;
    let formats = first.formats(until).map_err(|fault| format!("dfv-server's worker doesn't work: {}", fault.message))?;

    let queue = Queue::new(c, work, weaker, &ENDING);
    let (since, requests, busy) = (Instant::now(), AtomicUsize::new(0), AtomicUsize::new(0));
    let server: &'static Server = Box::leak(Box::new(Server { c, queue, spool, formats, held, since, requests, busy }));
    let spawn = |name: &str, run: Box<dyn FnOnce() + Send>| {
        std::thread::Builder::new().name(name.into()).stack_size(STACK).spawn(run).map_err(|e| format!("dfv-server can't start a thread: {e}"))
    };
    let starter = spawn("workers", Box::new(move || server.queue.pool.run(&|| worker::start(c))))?;
    spawn("watch", Box::new(move || server.queue.watch()))?;
    let jobs = server.queue.jobs();
    log::line(&format!("dfv-server {} on {}: {jobs} at once, {} MB for them", routes::VERSION, door.address(c), c.memory >> 20));

    loop {
        let [told, knocks] = any([signals.as_raw_fd(), door.fd()], -1);
        if told {
            break;
        }
        if knocks {
            welcome(server, &door);
        }
    }
    // (Nobody new; those who wait for their turn are told at once.)
    ENDING.store(1, Ordering::Release);
    drop(door);
    if let Some(path) = &c.socket {
        let _ = std::fs::remove_file(path);
    }
    take_signal(&signals);
    server.queue.pool.end();
    let until = Instant::now() + LAST;
    while server.busy.load(Ordering::SeqCst) > 0 && Instant::now() < until && !any([signals.as_raw_fd()], 20)[0] {}
    server.queue.sweep(&|| server.busy.load(Ordering::SeqCst) == 0);
    let until = Instant::now() + Duration::from_millis(500);
    while !starter.is_finished() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(5));
    }
    log::line("dfv-server has ended");
    Ok(())
}

fn take_signal(signals: &OwnedFd) {
    let mut info = [0u8; std::mem::size_of::<libc::signalfd_siginfo>()];
    // SAFETY: a live buffer with its length.
    unsafe { libc::read(signals.as_raw_fd(), info.as_mut_ptr().cast(), info.len()) };
}

struct Opened;

impl Drop for Opened {
    fn drop(&mut self) {
        OPEN.fetch_sub(1, Ordering::SeqCst);
    }
}

fn welcome(server: &'static Server, door: &Door) {
    let mut s = match door.accept() {
        Ok(s) => s,
        // (No handles or no memory left: that passes.)
        Err(e) if matches!(e.raw_os_error(), Some(libc::EMFILE | libc::ENFILE | libc::ENOBUFS | libc::ENOMEM)) => {
            return std::thread::sleep(Duration::from_millis(50));
        }
        Err(_) => return,
    };
    let others = OPEN.fetch_add(1, Ordering::SeqCst);
    let open = Opened;
    if others >= server.c.connections + TOLD {
        return;
    }
    let until = Instant::now() + NO_THREAD;
    loop {
        // (It gets the connection when it is there: else this one still has it.)
        let (give, take) = mpsc::channel::<(Box<dyn Stream + Send>, Opened)>();
        let thread = std::thread::Builder::new().stack_size(STACK).spawn(move || {
            let Ok((mut s, _open)) = take.recv() else { return };
            if others < server.c.connections { server.serve(&mut *s) } else { routes::full(&mut *s) }
        });
        match thread {
            Ok(_) => {
                let _ = give.send((s, open));
                return;
            }
            Err(_) if Instant::now() < until => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => {
                log::line(&format!("no thread for a connection: {e}"));
                return routes::no_thread(&mut *s);
            }
        }
    }
}
