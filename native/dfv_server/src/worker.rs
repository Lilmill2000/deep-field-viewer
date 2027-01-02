//! A process for each picture, used once (ENGINE_DESIGN 4): the supervisor's side of it
//! (`Worker`) and its own (`main`).
//!
//! What they say (`wire`), the supervisor first:
//!
//! | it says | and is answered |
//! |---|---|
//! | `cpu scratch memory strict` | `held missing`, once it is locked in |
//! | `ask in pixels out_pixels memory cores others` | `memory sees cores threads saved_on` |
//! | `grant threads beside` | `width height mime pages note`; the picture is the file `out` |
//! | `formats` | the same; the list is the file `out` |
//!
//! or, each time, by `fault message`.

use std::alloc::{GlobalAlloc, Layout};
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::process::CommandExt;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{mpsc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use dfv_engine::kinds::KINDS;
use dfv_engine::sys::alloc;
use dfv_engine::Budget;
use dfv_jobs::gate::Share;
use dfv_jobs::list;
use dfv_jobs::needs::{self, Needs};
use dfv_jobs::options::{Ask, Route};
use dfv_jobs::service::{self, Code, Fault, Grant, Limits, Made};

use crate::config::Config;
use crate::jobdir::{self, JobDir, OUT};
use crate::sandbox::{self, Bounds, Held, LOOKING};
use crate::wire::{self, Said};

const MB: u64 = 1 << 20;

/// The program that is started; None: this one. (For tests, whose own program isn't the server.)
pub static PROGRAM: OnceLock<PathBuf> = OnceLock::new();

/// What a fault says whose client is gone: nobody reads it.
pub const GONE: &str = "the client is gone";

/// Time for a worker to start and to lock itself in. (It takes 3 ms.)
const STARTS: Duration = Duration::from_secs(20);

/// Time for looking at a picture beside others: as few can be looked at, one that doesn't end
/// holds up those behind it. (By itself it may have all of its time. A look takes milliseconds.)
const LOOKS: Duration = Duration::from_secs(15);

/// The JSON of `/v1/info` and `/v1/formats`.
const JSON: &str = "application/json";

/// One that is ready: started, and locked in. It ends with this.
#[derive(Debug)]
pub struct Worker {
    // (In this order: the folder is emptied when nobody is left to fill it.)
    process: Process,
    folder: JobDir,
    held: Held,
    /// How many pictures are at work or wait beside this one: with others it is worth one
    /// thread. To be set before `look`.
    pub others: usize,
    limits: Limits,
    /// Bytes for all pictures, and the limits it was started with.
    budget: u64,
    bounds: Bounds,
    /// What it was asked for, and what it said that the picture takes.
    asked: Option<Ask>,
    share: u64,
}

/// Start one. (A worker ends with the thread that started it, so that is done by a thread
/// of its own, which lives as long as this process: any thread may call this.)
pub fn start(c: &Config) -> io::Result<Worker> {
    type Order = (Config, mpsc::Sender<io::Result<Worker>>);
    static STARTER: Mutex<Option<mpsc::Sender<Order>>> = Mutex::new(None);
    let (answer, got) = mpsc::channel();
    {
        let mut starter = STARTER.lock().unwrap_or_else(|p| p.into_inner());
        if starter.is_none() {
            let (orders, all) = mpsc::channel::<Order>();
            std::thread::Builder::new().name("starter".into()).spawn(move || {
                for (c, answer) in all {
                    let one = catch_unwind(|| start_here(&c)).unwrap_or_else(|_| Err(io::Error::other("the start failed")));
                    let _ = answer.send(one);
                }
            })?;
            *starter = Some(orders);
        }
        let orders = starter.as_ref().expect("put there just now");
        orders.send((c.clone(), answer)).map_err(|_| io::Error::other("no thread to start workers"))?;
    }
    got.recv().map_err(|_| io::Error::other("no thread to start workers"))?
}

/// `start` on this thread, with which the worker ends.
pub fn start_here(c: &Config) -> io::Result<Worker> {
    // (Where Landlock is missing, no worker is to read this one's memory or environment.)
    sandbox::hide()?;
    let folder = JobDir::new(&c.work)?;
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    // (The processor's time counts all threads together.)
    let time = c.timeout.max(c.convert_timeout).as_secs() + 5;
    let strict = std::env::var_os("DFV_SERVER_STRICT").is_some(); // (Tests: see `Bounds`.)
    let bounds = Bounds { cpu: time * cores as u64, scratch: c.scratch, memory: may_have(c.memory, cores), strict };

    let program = PROGRAM.get().map_or(Path::new("/proc/self/exe"), |p| p);
    let mut child = Command::new(program)
        .args([OsStr::new("worker"), folder.path().as_os_str()])
        .env_clear()
        .env("TMPDIR", folder.path())
        .current_dir("/")
        .process_group(0) // (Ctrl+C is the supervisor's to hear.)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let (ask, say) = (child.stdin.take().expect("piped"), child.stdout.take().expect("piped"));
    let process = Process { pid: child.id() as libc::pid_t, ended: None, ask: ask.into(), say: say.into(), got: Vec::new(), cpu: bounds.cpu };
    no_wait(process.ask.as_fd())?;
    let limits = Limits { pixels: c.max_pixels, out_pixels: c.max_out_pixels };
    let mut worker = Worker { process, folder, held: Held::Full, others: 0, limits, budget: c.memory, bounds, asked: None, share: 0 };
    let numbers = [bounds.cpu, bounds.scratch, bounds.memory].map(|n| n.to_string());
    let strict = if strict { "1" } else { "0" };
    let said = worker
        .process
        .ask(&[("cpu", &numbers[0]), ("scratch", &numbers[1]), ("memory", &numbers[2]), ("strict", strict)], Instant::now() + STARTS, None)
        .map_err(|e| io::Error::other(format!("a worker doesn't start: {}", e.message)))?;
    let missing = wire::words(said.get("missing").unwrap_or(""));
    worker.held = match said.get("held") {
        Some("full") => Held::Full,
        Some("partial") => Held::Partial(missing),
        _ => Held::None(missing),
    };
    Ok(worker)
}

/// The limit of `RLIMIT_DATA` for a picture that is granted `memory` on `threads` threads.
/// It counts addresses, and what is reckoned is memory: half as much again, and room for
/// stacks, of which each C library's thread takes 8 MB.
fn may_have(memory: u64, threads: usize) -> u64 {
    (memory / 2 * 3).saturating_add(LOOKING + threads as u64 * 8 * MB)
}

impl Worker {
    pub fn folder(&self) -> &JobDir {
        &self.folder
    }

    /// Its process's number.
    pub fn pid(&self) -> i32 {
        self.process.pid
    }

    /// How well it is locked in.
    pub fn held(&self) -> &Held {
        &self.held
    }

    /// Bytes for the look itself, which has `LOOKING` else: for the second try of one that
    /// failed for want of memory, when no other picture is at work.
    pub fn look_with(&mut self, memory: u64) -> io::Result<()> {
        self.process.limit(libc::RLIMIT_DATA, may_have(memory, 1).min(self.bounds.memory), self.bounds.memory)
    }

    /// The list of `/v1/formats` (`dfv_jobs::list::for_programs`), in place of a picture.
    pub fn formats(mut self, until: Instant) -> Result<String, Fault> {
        let said = self.process.ask(&[("formats", "1")], until, None)?;
        let (_, mut file) = self.made(&said, |mime| mime == JSON)?;
        let mut text = String::new();
        file.read_to_string(&mut text).map_err(|_| garbled())?;
        Ok(text)
    }

    /// Have it look at the picture in its folder, for `line` (`Ask::to_line`). It is given
    /// up at `until`, or when `client` is gone.
    pub fn look(&mut self, line: &str, until: Instant, client: BorrowedFd) -> Result<Needs, Fault> {
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
        let numbers = [self.limits.pixels, self.limits.out_pixels, self.budget, cores as u64, self.others as u64].map(|n| n.to_string());
        let picture = self.folder.picture().unwrap_or("in");
        let pairs = [
            ("ask", line),
            ("in", picture),
            ("pixels", &numbers[0]),
            ("out_pixels", &numbers[1]),
            ("memory", &numbers[2]),
            ("cores", &numbers[3]),
            ("others", &numbers[4]),
        ];
        self.asked = Ask::from_line(line).ok();
        let until = if self.others > 0 { until.min(Instant::now() + LOOKS) } else { until };
        let said = self.process.ask(&pairs, until, Some(client)).map_err(|f| self.believed(f))?;
        let number = |key, most| said.number(key, most).map_err(|_| garbled());
        let share = Share { memory: number("memory", 1 << 50)?, sees: number("sees", 1 << 51)?, cores: number("cores", 1 << 20)?.max(1) as usize };
        self.share = share.memory;
        let threads = |key| number(key, 1 << 10).map(|n| n.max(1) as usize);
        Ok(Needs { share, threads: threads("threads")?, saved_on: threads("saved_on")? })
    }

    /// Have it made, with what it was granted. (Of `Route::Info` the file is the JSON.) The
    /// worker is gone when this returns, and its memory free, however it went.
    pub fn go(mut self, g: Grant, until: Instant, client: BorrowedFd) -> Result<(Made, File), Fault> {
        // (Beside others it is held to what was reckoned, however much is free now: that may
        // be another's in a moment. By itself it may have what there is.)
        let memory = if g.beside { g.memory.min(self.share) } else { g.memory };
        let memory = may_have(memory, g.threads).min(self.bounds.memory);
        self.process.limit(libc::RLIMIT_DATA, memory, memory).map_err(|e| Fault::new(Code::Crashed, format!("the worker's limit: {e}")))?;
        let numbers = [g.memory, g.threads as u64, g.beside.into()].map(|n| n.to_string());
        let said = self.process.ask(&[("grant", &numbers[0]), ("threads", &numbers[1]), ("beside", &numbers[2])], until, Some(client)).map_err(|f| self.believed(f))?;
        let asked = self.asked.take();
        self.made(&said, |mime| asked.as_ref().is_none_or(|ask| service::may_be(ask, mime)))
    }

    /// Of a small picture, or facts, no option can turn out to be wrong: what is said so is
    /// taken for the server's own fault by who asked.
    fn believed(&self, fault: Fault) -> Fault {
        let options = self.asked.as_ref().is_none_or(|ask| ask.route == Route::Convert);
        if fault.code == Code::BadRequest && !options { garbled() } else { fault }
    }

    /// What it says it has made, of a type that is `wanted`, and the file, when it is gone.
    fn made(&mut self, said: &Said, wanted: impl Fn(&str) -> bool) -> Result<(Made, File), Fault> {
        self.process.end();
        // (The facts of a picture are what its file says: a TIFF may say that it is 2^32 - 1 high.)
        let side = |key| said.number(key, u32::MAX.into()).map_err(|_| garbled());
        let mime = said.get("mime").and_then(mime).filter(|mime| wanted(mime)).ok_or_else(garbled)?;
        let note = said.get("note").map(wire::words).filter(|note| !note.is_empty());
        let made = Made { width: side("width")? as u32, height: side("height")? as u32, mime, pages: side("pages")? as u32, note };
        Ok((made, self.folder.made(self.bounds.scratch).map_err(|_| garbled())?))
    }
}

/// The MIME type of that name, out of our own table.
fn mime(name: &str) -> Option<&'static str> {
    KINDS.iter().map(|kind| kind.mime).chain([JSON]).find(|known| *known == name)
}

/// What can be wrong with a picture. The other codes are the server's own, and whoever
/// asked draws conclusions from them: no worker is believed one.
fn of_a_picture(code: &Code) -> bool {
    use Code::*;
    matches!(code, BadRequest | Unsupported | Damaged | TooManyPixels | NoSuchPage | Crashed | NotAvailable | NoMemory)
}

/// It didn't say what a worker says.
fn garbled() -> Fault {
    Fault::new(Code::Crashed, "The picture could not be read: its reader failed.")
}

/// A worker's process. It is killed and waited for, at the latest when this is dropped.
#[derive(Debug)]
struct Process {
    pid: libc::pid_t,
    /// How it ended, and how many seconds its threads had worked. From then on the number
    /// may be another process's.
    ended: Option<(libc::c_int, u64)>,
    ask: OwnedFd,
    say: OwnedFd,
    /// What came of its next message.
    got: Vec<u8>,
    /// Its `RLIMIT_CPU`.
    cpu: u64,
}

impl Process {
    /// Tell it `pairs`, and wait for its answer until then, or until `client` is gone.
    /// Whatever goes wrong, it is dead and gone when this returns.
    fn ask(&mut self, pairs: &[(&str, &str)], until: Instant, client: Option<BorrowedFd>) -> Result<Said, Fault> {
        let said = self.ask_it(pairs, until, client);
        if said.is_err() {
            self.end();
        }
        let said = said?;
        match said.get("fault") {
            None => Ok(said),
            Some(name) => {
                self.end();
                let code = Code::named(name).filter(of_a_picture).ok_or_else(garbled)?;
                Err(Fault::new(code, wire::words(said.get("message").unwrap_or(""))))
            }
        }
    }

    fn ask_it(&mut self, pairs: &[(&str, &str)], until: Instant, client: Option<BorrowedFd>) -> Result<Said, Fault> {
        let text = wire::message(pairs).ok_or_else(|| Fault::new(Code::BadRequest, "The options are too long."))?;
        // (No more than the pipe holds, so it goes at once. One that doesn't take it is
        // dead, or was taken over.)
        if File::from(self.ask.try_clone().map_err(|e| Fault::new(Code::Crashed, e.to_string()))?).write_all(&text).is_err() {
            return Err(self.died(until));
        }
        loop {
            if let Some(said) = wire::take(&mut self.got).map_err(|_| garbled())? {
                return Ok(said);
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(too_late());
            }
            let wait = |fd: RawFd, events| libc::pollfd { fd, events, revents: 0 };
            // (One that only has nothing more to say isn't gone, and a closed TCP connection looks
            // the same until something is sent to it: `http::gone`, `http::nudge`.)
            let mut two = [wait(self.say.as_raw_fd(), libc::POLLIN), wait(client.map_or(-1, |c| c.as_raw_fd()), 0)];
            // SAFETY: two live structures; a negative handle is passed over.
            unsafe { libc::poll(two.as_mut_ptr(), 2, left.as_millis().clamp(1, 60_000) as i32) };
            if two[1].revents != 0 {
                return Err(Fault::new(Code::Timeout, GONE));
            }
            if two[0].revents == 0 {
                continue;
            }
            let mut some = [0u8; wire::MOST];
            // SAFETY: a buffer with its length.
            match unsafe { libc::read(self.say.as_raw_fd(), some.as_mut_ptr().cast(), some.len()) } {
                0 => return Err(self.died(until)),
                n if n > 0 => self.got.extend(&some[..n as usize]),
                _ if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted => {}
                _ => return Err(self.died(until)),
            }
        }
    }

    /// Why it says nothing more.
    fn died(&mut self, until: Instant) -> Fault {
        // (Its pipes are closed just before it can be waited for. One that only closed them
        // doesn't end by itself.)
        let soon = (Instant::now() + Duration::from_secs(2)).min(until);
        while !self.reap(libc::WNOHANG) && Instant::now() < soon {
            std::thread::sleep(Duration::from_micros(200));
        }
        self.ended.map_or_else(garbled, |(status, worked)| why(status, worked, self.cpu))
    }

    /// Kill it, and wait until it is gone: its memory is free then.
    fn end(&mut self) {
        if self.ended.is_none() {
            // SAFETY: a child of ours that wasn't waited for, so the number is still its own.
            unsafe { libc::kill(self.pid, libc::SIGKILL) };
            self.reap(0);
        }
    }

    /// Whether it has ended.
    fn reap(&mut self, how: libc::c_int) -> bool {
        while self.ended.is_none() {
            let mut status = 0;
            // SAFETY: structures of its own to write to; a child of ours.
            let (pid, used) = unsafe {
                let mut used: libc::rusage = std::mem::zeroed();
                (libc::wait4(self.pid, &mut status, how, &mut used), used)
            };
            match pid {
                0 => return false,
                -1 if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted => {}
                // (Somebody else has waited for it.)
                -1 => self.ended = Some((0, 0)),
                _ => self.ended = Some((status, (used.ru_utime.tv_sec + used.ru_stime.tv_sec) as u64)),
            }
        }
        true
    }

    fn limit(&self, what: libc::__rlimit_resource_t, soft: u64, hard: u64) -> io::Result<()> {
        if self.ended.is_some() {
            return Err(io::ErrorKind::NotFound.into());
        }
        let new = libc::rlimit { rlim_cur: soft, rlim_max: hard };
        // SAFETY: a child of ours that wasn't waited for, and a structure to read.
        match unsafe { libc::prlimit(self.pid, what, &new, std::ptr::null_mut()) } {
            0 => Ok(()),
            _ => Err(io::Error::last_os_error()),
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.end();
    }
}

/// Threads a worker may have: none of ours comes near that.
fn most_threads() -> u64 {
    64 + 4 * std::thread::available_parallelism().map_or(1, |n| n.get()) as u64
}
/// Files in its folder. (Ours has five or so.)
const FILES: usize = 1000;
/// Memory beyond its `RLIMIT_DATA`: its stack, its libraries' own, and its page tables.
const BEYOND: u64 = 64 * MB;

/// A worker as it is seen from outside, for what no limit of its own holds: `Queue::watch`.
#[derive(Debug)]
pub struct Watched {
    /// It never means another process, as `pid` may when this one is gone.
    process: OwnedFd,
    pid: libc::pid_t,
    folder: File,
}

impl Watched {
    /// (None before Linux 5.3.)
    pub fn of(worker: &Worker) -> Option<Watched> {
        let pid = worker.pid();
        // SAFETY: a child that nobody has waited for yet; the new handle is ours.
        let process = unsafe {
            let fd = libc::syscall(libc::SYS_pidfd_open, pid, 0);
            (fd >= 0).then(|| OwnedFd::from_raw_fd(fd as RawFd))?
        };
        Some(Watched { process, pid, folder: worker.folder.handle().ok()? })
    }

    pub fn kill(&self) {
        // SAFETY: an open handle of a process, and no more about the signal.
        unsafe { libc::syscall(libc::SYS_pidfd_send_signal, self.process.as_raw_fd(), libc::SIGKILL, std::ptr::null::<libc::siginfo_t>(), 0) };
    }

    /// What it has taken that is more than any picture needs.
    pub fn too_much(&self) -> Option<String> {
        let files = jobdir::count(self.folder.as_fd(), FILES + 1).unwrap_or(0);
        if files > FILES {
            return Some(format!("more than {FILES} files"));
        }
        let status = std::fs::read_to_string(format!("/proc/{}/status", self.pid)).ok()?;
        let number = |name: &str| status.lines().find_map(|line| line.strip_prefix(name)?.split_whitespace().next()?.parse::<u64>().ok()).unwrap_or(0);
        let threads = number("Threads:");
        if threads > most_threads() {
            return Some(format!("{threads} threads"));
        }
        let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        // SAFETY: only asks, and has a structure to write to.
        if unsafe { libc::prlimit(self.pid, libc::RLIMIT_DATA, std::ptr::null(), &mut limit) } != 0 {
            return None;
        }
        let memory = ["RssAnon:", "RssShmem:", "VmPTE:"].map(number).iter().sum::<u64>() << 10;
        (memory > limit.rlim_cur.saturating_add(BEYOND)).then(|| format!("{} MB of memory, and had leave for {}", memory / MB, limit.rlim_cur / MB))
    }

    /// Bytes of the disk in its folder.
    pub fn on_disk(&self) -> u64 {
        jobdir::bytes(self.folder.as_fd(), FILES).unwrap_or(0)
    }
}

/// What a worker died of that ended with `status`, whose threads had worked so many of
/// their `cpu` seconds. (When the supervisor itself killed it, this isn't asked.)
fn why(status: libc::c_int, worked: u64, cpu: u64) -> Fault {
    let no_memory = || Fault::new(Code::NoMemory, "There is not enough memory for this picture.");
    match libc::WIFSIGNALED(status).then(|| libc::WTERMSIG(status)) {
        Some(libc::SIGKILL) if worked + 1 >= cpu => too_late(),
        Some(libc::SIGKILL) => no_memory(),
        Some(libc::SIGXFSZ) => Fault::new(Code::NoMemory, "There is not enough room on the disk for this picture."),
        None if libc::WEXITSTATUS(status) == REFUSED => no_memory(),
        _ => garbled(),
    }
}

fn too_late() -> Fault {
    Fault::new(Code::Timeout, "The picture took too long.")
}

/// Writing there never waits. (Only this end of the pipe.)
fn no_wait(pipe: BorrowedFd) -> io::Result<()> {
    // SAFETY: an open handle.
    match unsafe { libc::fcntl(pipe.as_raw_fd(), libc::F_SETFL, libc::O_WRONLY | libc::O_NONBLOCK) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

// -- The worker's own side ---------------------------------------------------------

/// The program's allocator: the engine's, which remembers that it has refused something. Some
/// of who asks (usvg, for a large drawing) can't be told no, and Rust ends the program then:
/// for want of memory, which is another thing than a broken reader (`on_abort`).
pub struct Alloc;

static WAS_REFUSED: AtomicBool = AtomicBool::new(false);
/// The exit code of a worker that ended so.
const REFUSED: libc::c_int = 3;

fn noted(ptr: *mut u8) -> *mut u8 {
    if ptr.is_null() {
        WAS_REFUSED.store(true, Ordering::Relaxed);
    }
    ptr
}

// SAFETY: all of it is the engine's allocator's.
unsafe impl GlobalAlloc for Alloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        noted(alloc::Alloc.alloc(layout))
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        noted(alloc::Alloc.alloc_zeroed(layout))
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        alloc::Alloc.dealloc(ptr, layout)
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        noted(alloc::Alloc.realloc(ptr, layout, new_size))
    }
}

/// (When this returns, `abort` ends the process all the same.)
extern "C" fn on_abort(_: libc::c_int) {
    if WAS_REFUSED.load(Ordering::Relaxed) {
        leave(REFUSED);
    }
}

/// Where a worker speaks. (What a library prints is not to get in between.)
pub(crate) const SAY: RawFd = 3;

/// A worker's ends of the pipes.
pub struct Line {
    ask: File,
    say: File,
    got: Vec<u8>,
}

impl Line {
    /// The next message. It ends the process when there is none to come: the supervisor is gone.
    pub fn hear(&mut self) -> Said {
        loop {
            match wire::take(&mut self.got) {
                Ok(Some(said)) => return said,
                Ok(None) => {}
                Err(_) => leave(1),
            }
            let mut some = [0u8; wire::MOST];
            match self.ask.read(&mut some) {
                Ok(n) if n > 0 => self.got.extend(&some[..n]),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                _ => leave(1),
            }
        }
    }

    pub fn say(&mut self, pairs: &[(&str, &str)]) {
        let text = wire::message(pairs).unwrap_or_else(|| b"fault=crashed\n\n".to_vec());
        if self.say.write_all(&text).is_err() {
            leave(1);
        }
    }

    fn fault(&mut self, f: &Fault) -> ! {
        self.say(&[("fault", f.code.name()), ("message", &wire::words(&f.message))]);
        leave(0)
    }
}

/// The end, without what a program does at its end: nothing of this is needed any more.
fn leave(code: i32) -> ! {
    // SAFETY: ends the process.
    unsafe { libc::_exit(code) }
}

/// The worker's own side: `dfv-server worker FOLDER`.
pub fn main(folder: &Path) -> ! {
    run(folder, serve)
}

/// Locked in, then `serve`. (Apart for the tests, which do there what a worker would that
/// was taken over.)
pub fn run(folder: &Path, serve: fn(&Path, &mut Line) -> Result<(), Fault>) -> ! {
    // SAFETY: handles of this process, before anything else uses them: the pipe is moved to
    // `SAY`, and nothing but the two pipes and what isn't one of ours stays open.
    let mut line = unsafe {
        if libc::dup2(1, SAY) != SAY || libc::syscall(libc::SYS_close_range, SAY + 1, u32::MAX, 0) != 0 && !close_from(SAY + 1) {
            leave(1);
        }
        let nothing = libc::open(c"/dev/null".as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
        if nothing < 0 || libc::dup2(nothing, 1) != 1 {
            leave(1);
        }
        libc::close(nothing);
        Line { ask: File::from_raw_fd(0), say: File::from_raw_fd(SAY), got: Vec::new() }
    };
    // SAFETY: a handler of the form this call asks for, which only ends the process.
    unsafe { libc::signal(libc::SIGABRT, on_abort as extern "C" fn(libc::c_int) as libc::sighandler_t) };
    let said = line.hear();
    let number = |key| said.number(key, u64::MAX);
    let (Ok(cpu), Ok(scratch), Ok(memory)) = (number("cpu"), number("scratch"), number("memory")) else { leave(1) };
    let bounds = Bounds { cpu, scratch, memory, strict: said.get("strict") == Some("1") };
    match sandbox::enter(folder, &bounds) {
        Ok(Held::Full) => line.say(&[("held", "full")]),
        Ok(Held::Partial(missing)) => line.say(&[("held", "partial"), ("missing", &wire::words(&missing))]),
        Ok(Held::None(missing)) => line.say(&[("held", "none"), ("missing", &wire::words(&missing))]),
        Err(why) => line.fault(&Fault::new(Code::NotAvailable, why)),
    }
    match catch_unwind(AssertUnwindSafe(|| serve(folder, &mut line))) {
        Ok(Ok(())) => leave(0),
        Ok(Err(f)) => line.fault(&f),
        Err(_) => line.fault(&garbled()),
    }
}

/// (Kernels before 5.9 have no `close_range`.)
unsafe fn close_from(first: RawFd) -> bool {
    let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit);
    for fd in first..limit.rlim_cur.min(1 << 20) as RawFd {
        libc::close(fd);
    }
    true
}

fn serve(folder: &Path, line: &mut Line) -> Result<(), Fault> {
    let said = line.hear();
    work(folder, line, said)
}

/// What a worker does when it is locked in, and has `said` to do it.
pub fn work(folder: &Path, line: &mut Line, said: Said) -> Result<(), Fault> {
    let out = folder.join(OsStr::new(OUT.to_str().expect("letters")));
    if said.get("formats").is_some() {
        text(&out, &list::for_programs())?;
        line.say(&[("width", "0"), ("height", "0"), ("mime", JSON), ("pages", "1")]);
        return Ok(());
    }
    let number = |key| said.number(key, u64::MAX).map_err(|_| garbled());
    let ask = Ask::from_line(said.get("ask").unwrap_or(""))?;
    let input = folder.join(said.get("in").unwrap_or("in"));
    let limits = Limits { pixels: number("pixels")?, out_pixels: number("out_pixels")? };
    let (cores, others) = (number("cores")? as usize, number("others")? as usize);

    // (As `batch` does: looked at with the memory that it could get at the most, or it
    // would seem too big. What is taken for that is held down by the limit.)
    let workers = needs::at_least(needs::cpus(cores, others + 1));
    let looked = service::look(&input, &ask, &limits, Budget { ram: number("memory")?, workers })?;
    let needs = looked.needs(cores, others);
    let numbers = [needs.share.memory, needs.share.sees, needs.share.cores as u64, needs.threads as u64, needs.saved_on as u64].map(|n| n.to_string());
    line.say(&[("memory", &numbers[0]), ("sees", &numbers[1]), ("cores", &numbers[2]), ("threads", &numbers[3]), ("saved_on", &numbers[4])]);

    let said = line.hear();
    let number = |key| said.number(key, u64::MAX).map_err(|_| garbled());
    let grant = Grant { memory: number("grant")?, threads: number("threads")?.max(1) as usize, beside: number("beside")? != 0 };
    let made = service::make(looked, &out, grant, &AtomicI32::new(0))?;
    let numbers = [made.width, made.height, made.pages].map(|n| n.to_string());
    let note = wire::words(made.note.as_deref().unwrap_or(""));
    line.say(&[("width", &numbers[0]), ("height", &numbers[1]), ("pages", &numbers[2]), ("mime", made.mime), ("note", &note)]);
    Ok(())
}

fn text(out: &Path, text: &str) -> Result<(), Fault> {
    std::fs::write(out, text).map_err(|e| Fault::new(Code::NoMemory, format!("The answer could not be written: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_it_died_of() {
        // (A status: the signal, or the exit code above it.)
        let code = |status, worked| why(status, worked, 100).code;
        assert_eq!(code(libc::SIGKILL, 20), Code::NoMemory);
        assert_eq!((code(libc::SIGKILL, 99), code(libc::SIGKILL, 100)), (Code::Timeout, Code::Timeout));
        assert_eq!(code(libc::SIGXFSZ, 0), Code::NoMemory);
        assert_eq!(code(REFUSED << 8, 0), Code::NoMemory);
        for status in [libc::SIGSEGV, libc::SIGABRT, libc::SIGBUS, libc::SIGSYS, 0, 1 << 8] {
            assert_eq!(code(status, 100), Code::Crashed, "{status}");
        }
    }

    #[test]
    fn types_out_of_our_own_table() {
        assert_eq!((mime("image/jpeg"), mime(JSON)), (Some("image/jpeg"), Some(JSON)));
        assert_eq!((mime("text/html"), mime("")), (None, None));
    }
}
