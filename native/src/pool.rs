//! The one thread pool every routine shares, and the progress / cancel hooks.
//!
//! A call never gets threads of its own: it puts up to `threads` tasks on the
//! pool, and the thread that called into the DLL stays outside it. That
//! thread is the only one that ever runs the caller's progress callback, and
//! it looks at the cancel flag every 20 ms or so.
//!
//! A callback may call back into the DLL (a preview resized from the rows
//! that have just arrived, say). While it runs, the call that it belongs to
//! may be holding pool threads that wait for the callback's own thread, so a
//! call made from inside a callback never waits for the pool: it does its
//! work on the calling thread (`in_callback`).
//!
//! The pool has one thread per CPU this process may use (`usable_cpus`; at
//! least `MIN_POOL` on a PC of two CPUs or more, P4-14), but
//! only `START_THREADS` of them are started with it; the others start when a
//! call first asks for that many tasks at once (`want`, PHASE4_DESIGN 3.6).
//! Nothing a small picture does then grows with the number of cores, and a
//! thread that never started costs nothing: rayon-core counts only started
//! threads as sleeping or idle (sleep/mod.rs), and the deque of one that has
//! not started is empty, so the started ones take every task. Results are
//! the same whatever number of threads runs them.

use std::cell::Cell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

/// How often the calling thread wakes to look at the cancel flag.
pub const TICK: Duration = Duration::from_millis(20);

/// Threads started with the pool; the rest only when asked for (`want`).
pub const START_THREADS: usize = 4;

static POOL: OnceLock<rayon_core::ThreadPool> = OnceLock::new();

/// The global pool's threads not started yet.
static DEFERRED: Deferred = Deferred::new();

/// Pool threads started so far (each counts itself as it starts): the
/// viewer's start-up steps report it (PHASE4_DESIGN 3.1, P4-1).
static STARTED: AtomicUsize = AtomicUsize::new(0);

/// How many of the pool's threads have started so far (0 before the pool).
pub fn threads_started() -> usize {
    STARTED.load(Ordering::Relaxed)
}

/// Threads of a pool kept back at its build, started on demand.
pub struct Deferred {
    /// rayon-core's builders of the threads not started yet, lowest index last.
    waiting: Mutex<Vec<rayon_core::ThreadBuilder>>,
    /// Threads started so far.
    spawned: AtomicUsize,
}

impl Deferred {
    pub const fn new() -> Deferred {
        Deferred { waiting: Mutex::new(Vec::new()), spawned: AtomicUsize::new(0) }
    }

    /// A pool of `size` threads (at least 1) of which `start` (at least 1)
    /// start now and the rest are kept here for `want`. One has to start, or
    /// the pool's tasks would never run; the others are kept too when they
    /// can't be had (P6-W5).
    pub fn build(
        &'static self,
        size: usize,
        start: usize,
        name: impl Fn(usize) -> String + 'static,
        started: impl Fn(usize) + Send + Sync + 'static,
    ) -> Result<rayon_core::ThreadPool, rayon_core::ThreadPoolBuildError> {
        let size = size.max(1);
        let start = start.clamp(1, size);
        let pool = rayon_core::ThreadPoolBuilder::new()
            .num_threads(size)
            .thread_name(name)
            .start_handler(started)
            .spawn_handler(move |thread| {
                let mut waiting = lock(&self.waiting);
                if thread.index() < start {
                    let room = if self.spawned() == 0 { room_for_a_thread } else { room_for_a_helper };
                    match spawn_kept(thread, &mut waiting, room) {
                        Ok(()) => self.spawned.fetch_add(1, Ordering::AcqRel),
                        Err(e) if self.spawned() == 0 && waiting.pop().is_some() => return Err(e),
                        Err(_) => 0,
                    };
                } else {
                    waiting.insert(0, thread);
                }
                Ok(())
            })
            .build()?;
        Ok(pool)
    }

    /// Threads started so far.
    pub fn spawned(&self) -> usize {
        self.spawned.load(Ordering::Acquire)
    }

    /// Start threads until at least `n` have (or every one has). A thread
    /// that cannot be started is put back for a later call; the ones already
    /// running do the work meanwhile.
    pub fn want(&self, n: usize) {
        if self.spawned() >= n {
            return;
        }
        let mut waiting = lock(&self.waiting);
        while self.spawned() < n {
            let Some(thread) = waiting.pop() else { break };
            if spawn_kept(thread, &mut waiting, room_for_a_helper).is_err() {
                break;
            }
            // (Not before: until then nobody may count on it.)
            self.spawned.fetch_add(1, Ordering::AcqRel);
        }
    }
}

impl Default for Deferred {
    fn default() -> Deferred {
        Deferred::new()
    }
}

fn builder_for(thread: &rayon_core::ThreadBuilder) -> std::thread::Builder {
    let mut b = std::thread::Builder::new();
    if let Some(name) = thread.name() {
        b = b.name(name.to_string());
    }
    if let Some(size) = thread.stack_size() {
        b = b.stack_size(size);
    }
    b
}

/// Whether there is room for one more thread: asked before one is started. On
/// Linux it can have its stack (2 MB) and then find none for what else it begins
/// with, and that ends the program: so 4 MB must be there. On Windows it takes
/// little, but where 2 MB can't be had it only gets in the way of the others.
pub fn room_for_a_thread() -> std::io::Result<()> {
    room_with(4 << 20)
}

/// The same for a thread that only makes work faster. Under `ulimit -v` it is to
/// leave more to that work: started as long as they could be, such threads left 2
/// to 4 MB, and a picture that needs little more failed at some limits and not at
/// those between them (P6-W5b).
pub fn room_for_a_helper() -> std::io::Result<()> {
    #[cfg(test)]
    if tests::NO_HELPERS.load(Ordering::Relaxed) {
        return Err(std::io::ErrorKind::OutOfMemory.into());
    }
    room_with(12 << 20)
}

/// `needs`: on Linux; elsewhere they are all the same.
fn room_with(needs: usize) -> std::io::Result<()> {
    #[cfg(not(target_os = "linux"))]
    let _ = needs;
    #[cfg(windows)]
    if !can_have(2 << 20) {
        return Err(std::io::ErrorKind::OutOfMemory.into());
    }
    #[cfg(target_os = "linux")]
    {
        use std::ffi::{c_int, c_void};
        extern "C" {
            fn mmap(at: *mut c_void, len: usize, prot: c_int, flags: c_int, file: c_int, offset: i64) -> *mut c_void;
            fn munmap(at: *mut c_void, len: usize) -> c_int;
        }
        // SAFETY: new pages of our own (read and write; private, no file), given back untouched.
        unsafe {
            let at = mmap(std::ptr::null_mut(), needs, 3, 0x22, -1, 0);
            if at as isize == -1 {
                return Err(std::io::Error::last_os_error());
            }
            munmap(at, needs);
        }
    }
    Ok(())
}

/// What this program can still have, in bytes, told without taking any (the
/// engine's `sys::memory`, set as the program starts; the DLL has none).
#[cfg(windows)]
pub static LEFT: std::sync::OnceLock<fn() -> Option<u64>> = std::sync::OnceLock::new();

/// Whether Windows would give this program `size` bytes more now. With 64 MB
/// beside them left it is a "yes"; else it is found by taking them, for a moment
/// and untouched (always so, they would show in the most the program had).
#[cfg(windows)]
pub fn can_have(size: usize) -> bool {
    use std::ffi::c_void;
    if LEFT.get().and_then(|left| left()).is_some_and(|left| left >= (64 << 20) + size as u64) {
        return true;
    }
    extern "system" {
        fn VirtualAlloc(at: *mut c_void, size: usize, kind: u32, protect: u32) -> *mut c_void;
        fn VirtualFree(at: *mut c_void, size: usize, kind: u32) -> i32;
    }
    // SAFETY: new pages of our own (reserved and committed; read and write), given back as a whole.
    unsafe {
        let at = VirtualAlloc(std::ptr::null_mut(), size, 0x3000, 4);
        !at.is_null() && VirtualFree(at, 0, 0x8000) != 0
    }
}

/// Start `thread` if there is `room`, or keep its builder in `waiting` when that can't be done.
fn spawn_kept(
    thread: rayon_core::ThreadBuilder,
    waiting: &mut Vec<rayon_core::ThreadBuilder>,
    room: fn() -> std::io::Result<()>,
) -> std::io::Result<()> {
    // std::thread::Builder::spawn takes the closure (and with it the
    // builder) even when it fails, so the builder rides in a slot it can be
    // taken back from.
    let slot = std::sync::Arc::new(Mutex::new(Some(thread)));
    let theirs = slot.clone();
    let b = builder_for(lock(&slot).as_ref().expect("just put there"));
    let start = || {
        b.spawn(move || {
            let thread = lock(&theirs).take();
            if let Some(thread) = thread {
                thread.run();
            }
        })
    };
    match room().and_then(|()| start()) {
        Ok(_) => Ok(()),
        Err(e) => {
            if let Some(thread) = lock(&slot).take() {
                waiting.push(thread);
            }
            Err(e)
        }
    }
}

/// Logical CPUs this process may run on: the bits of its affinity mask
/// (which a job object's affinity limit sets), never more than the CPUs
/// Rust's `available_parallelism` counts; the latter alone where the mask
/// can't say (several processor groups, or not Windows).
pub fn usable_cpus() -> usize {
    let all = std::thread::available_parallelism().map(|v| v.get()).unwrap_or(4);
    match affinity_cpus() {
        Some(n) => n.clamp(1, all.max(1)),
        None => all,
    }
}

#[cfg(windows)]
fn affinity_cpus() -> Option<usize> {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn GetProcessAffinityMask(process: *mut c_void, mask: *mut usize, system: *mut usize) -> i32;
        fn GetActiveProcessorGroupCount() -> u16;
    }
    // SAFETY: no arguments.
    if unsafe { GetActiveProcessorGroupCount() } > 1 {
        return None;
    }
    let (mut mask, mut system) = (0usize, 0usize);
    // SAFETY: the pseudo handle of this process and two live usizes to write.
    let ok = unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut mask, &mut system) } != 0;
    (ok && mask != 0).then(|| mask.count_ones() as usize)
}

#[cfg(not(windows))]
fn affinity_cpus() -> Option<usize> {
    None
}

/// The fewest threads the pool has on a PC of two CPUs or more (P4-14).
/// A PNG decode puts its reader and its stitcher on the pool beside the
/// threads that inflate; both mostly wait. With a pool of 2 (a 2-CPU PC, or
/// the small-PC profile) no thread was left to inflate and every PNG was
/// inflated on one thread: carina.png 489 ms, 0.48 CPU-s; with 4, two
/// inflate beside the calling thread's filters: 303 ms, 0.59 CPU-s
/// (engine_bench, small2). The extra threads start only when a call asks
/// for that many tasks (`want`), and callers size their work from
/// `usable_cpus`, so nothing else spreads wider.
pub const MIN_POOL: usize = 4;

/// The pool's size for a process that may use `cpus` CPUs: one thread per
/// CPU, at least `MIN_POOL` from 2 CPUs up (1 CPU: 1); at most 256.
pub fn size_for(cpus: usize) -> usize {
    if cpus <= 1 {
        1
    } else {
        cpus.max(MIN_POOL).min(256)
    }
}

/// The pool's size: DFV_POOL_THREADS when set (a whole number from 1), else
/// `size_for(usable_cpus())`; at most 256.
pub fn pool_size(asked: Option<&str>) -> usize {
    asked
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|n| *n > 0)
        .unwrap_or_else(|| size_for(usable_cpus()))
        .clamp(1, 256)
}

/// The shared pool: one thread per CPU this process may use (`pool_size`),
/// made on first use with `START_THREADS` of them started. DFV_POOL_THREADS
/// in the environment sets another size (read once, when the pool is made):
/// for tests that stand in for a smaller PC, and for holding the library
/// back on a shared machine.
///
/// Not one thread to be had: it unwinds with `NO_THREAD`, which the engine turns
/// into its words for want of memory (`refused`); the next call tries again.
pub fn pool() -> &'static rayon_core::ThreadPool {
    POOL.get_or_init(|| {
        let n = pool_size(std::env::var("DFV_POOL_THREADS").ok().as_deref());
        DEFERRED
            .build(n, START_THREADS, |i| format!("dfv-core-{i}"), |_| {
                STARTED.fetch_add(1, Ordering::Relaxed);
            })
            .unwrap_or_else(|_| {
                REFUSED.fetch_add(1, Ordering::AcqRel);
                // (A panic without its report: nothing is wrong with the program.)
                std::panic::resume_unwind(Box::new(NO_THREAD))
            })
    })
}

/// What `pool` says when the system gives it no thread at all.
pub const NO_THREAD: &str = "the thread pool could not be started";

static REFUSED: AtomicUsize = AtomicUsize::new(0);

/// How many times it said so.
pub fn refused() -> usize {
    REFUSED.load(Ordering::Acquire)
}

/// The threads the shared pool has, or will have once a call needs it: no
/// thread is started to find out.
pub fn threads() -> usize {
    POOL.get().map_or_else(|| pool_size(std::env::var("DFV_POOL_THREADS").ok().as_deref()), |p| p.current_num_threads())
}

/// Tasks held on the shared pool by the leases alive now (`pool_for`).
static LEASED: AtomicUsize = AtomicUsize::new(0);

/// The shared pool, lent for `tasks` tasks (`pool_for`): while it lives,
/// those tasks count as holding threads, so a later call asks for threads
/// beyond them. Derefs to the pool; dropped at the end of the statement that
/// made it (`pool_for(n).in_place_scope(..)`), after the scope has ended.
pub struct Lease {
    pool: &'static rayon_core::ThreadPool,
    tasks: AtomicUsize,
    /// Of `tasks`, how many found a pool thread no earlier lease holds.
    free: usize,
}

impl Lease {
    /// How many of the lease's tasks found a pool thread that no lease alive
    /// before it holds (`free_for`). A caller that also works itself and
    /// spawns only helpers spawns no more than this: a helper spawned beyond
    /// it waits for a long task of another call to end, and so does the
    /// scope that spawned it (a 2-CPU PC: the decode's two workers hold the
    /// whole pool, and the first frame's drawing would wait for the whole
    /// decode; PHASE4_DESIGN 3.6, never wait on a full pool).
    pub fn free(&self) -> usize {
        self.free
    }

    /// Up to `tasks` more, as many as there are pool threads that no lease
    /// holds now: how many, and those many are held from here on. A caller that
    /// works in small steps asks again between them, for the threads that
    /// others have given back.
    pub fn more(&self, tasks: usize) -> usize {
        let size = self.pool.current_num_threads();
        let take = |held| Some(free_for(size, held, tasks)).filter(|&free| free > 0).map(|free| held + free);
        let Ok(before) = LEASED.try_update(Ordering::AcqRel, Ordering::Acquire, take) else { return 0 };
        let asked = free_for(size, before, tasks);
        // (Not one that the system has just refused: P6-H1.)
        let free = free_for(want(before + asked), before, asked);
        LEASED.fetch_sub(asked - free, Ordering::AcqRel);
        self.tasks.fetch_add(free, Ordering::Relaxed);
        free
    }

    /// Run `wait` while none of the lease's tasks is on the pool: its threads
    /// are free for others until `wait` returns. (An encoder that follows a
    /// load waits for rows most of the time; held meanwhile, its threads were
    /// missing where the rows are made: P6-B1.)
    pub fn lend<T>(&self, wait: impl FnOnce() -> T) -> T {
        struct Back(usize);
        impl Drop for Back {
            fn drop(&mut self) {
                want(LEASED.fetch_add(self.0, Ordering::AcqRel) + self.0);
            }
        }
        let tasks = self.tasks.load(Ordering::Relaxed);
        LEASED.fetch_sub(tasks, Ordering::AcqRel);
        let _back = Back(tasks);
        wait()
    }
}

/// `Lease::free`: of `tasks` asked for on a pool of `size` threads while
/// earlier leases hold `held` tasks, those a thread is left for. (`size`: those that
/// run. One that could not be started takes no task, and who waits for a task that no
/// thread takes waits for ever, if the threads there are wait for him: P6-H1.)
pub fn free_for(size: usize, held: usize, tasks: usize) -> usize {
    tasks.min(size.saturating_sub(held))
}

impl std::ops::Deref for Lease {
    type Target = rayon_core::ThreadPool;
    fn deref(&self) -> &rayon_core::ThreadPool {
        self.pool
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        LEASED.fetch_sub(*self.tasks.get_mut(), Ordering::AcqRel);
    }
}

/// The shared pool with threads started for `tasks` tasks beyond those the
/// leases alive now hold (at most the pool's size): call it for a scope
/// that puts `tasks` tasks on the pool at once, and keep the lease for the
/// scope's length. Without the leases a scope that came second (the first
/// frame's drawing while a PNG decode holds its workers) would find every
/// started thread busy and its caller would wait for a long task to end
/// before its own tasks ran (PHASE4_DESIGN 3.6: never wait on a full pool).
pub fn pool_for(tasks: usize) -> Lease {
    let p = pool();
    let before = LEASED.fetch_add(tasks, Ordering::AcqRel);
    let held = before + tasks;
    Lease { pool: p, tasks: AtomicUsize::new(tasks), free: free_for(want(held), before, tasks) }
}

/// `pool_for`; None when the pool can't have a single thread, for callers that
/// then do all the work themselves.
pub fn pool_if(tasks: usize) -> Option<Lease> {
    if POOL.get().is_none() {
        std::panic::catch_unwind(pool).ok()?;
    }
    Some(pool_for(tasks))
}

/// Start the shared pool's threads until at least `n` have (at most its size), or until
/// one is refused; how many run now.
pub fn want(n: usize) -> usize {
    let _ = pool();
    DEFERRED.want(n);
    DEFERRED.spawned()
}

/// Start all of the shared pool's threads that haven't yet.
pub fn want_all() {
    want(usize::MAX);
}

/// How many tasks a call asking for `threads` may run at once.
pub fn tasks_for(threads: i32) -> usize {
    (threads.max(1) as usize).min(pool().current_num_threads())
}

thread_local! {
    /// How many of the caller's callbacks this thread is inside of.
    static CALLBACKS: Cell<u32> = const { Cell::new(0) };
}

/// Held around every call of a caller's callback (progress or band).
pub struct InCallback(());

impl InCallback {
    pub fn enter() -> InCallback {
        let _ = CALLBACKS.try_with(|c| c.set(c.get() + 1));
        InCallback(())
    }
}

impl Drop for InCallback {
    fn drop(&mut self) {
        let _ = CALLBACKS.try_with(|c| c.set(c.get().saturating_sub(1)));
    }
}

/// Is this thread inside one of the caller's callbacks? Then the call that
/// the callback belongs to may be holding pool threads that wait for this
/// very thread, and whatever is called now must not wait for the pool.
pub fn in_callback() -> bool {
    CALLBACKS.try_with(|c| c.get() > 0).unwrap_or(false)
}

/// Called on the thread that called into the DLL, with 0..100. Returning
/// non-zero asks for the work to stop.
pub type Progress = unsafe extern "C" fn(user: *mut c_void, percent: f64) -> i32;

/// The caller's ways of following and stopping a long call.
pub struct Hooks<'a> {
    /// NULL, or an int the caller sets non-zero (from any thread) to stop.
    pub cancel: *const AtomicI32,
    pub progress: Option<Progress>,
    pub user: *mut c_void,
    /// A Rust caller's bar: told the share done, 0 to 1, by whichever thread did it.
    pub told: Option<&'a (dyn Fn(f64) + Sync)>,
}

impl Hooks<'_> {
    /// Report `percent` and ask whether to go on. Only for the calling thread.
    pub fn poll(&self, percent: f64) -> bool {
        // SAFETY: the caller of the exported function promised that `cancel`
        // is NULL or points at a live int, and that `progress` may be called.
        unsafe {
            if !self.cancel.is_null() && (*self.cancel).load(Ordering::Relaxed) != 0 {
                return false;
            }
            match self.progress {
                Some(f) => {
                    let _inside = InCallback::enter();
                    f(self.user, percent) == 0
                }
                None => true,
            }
        }
    }
}

#[derive(Debug)]
pub enum Stop {
    Cancelled,
    Failed(String),
    /// Working memory could not be had.
    NoMemory,
}

/// What an item of `for_each` returns as its error when it could not get the
/// memory it needs: the call then ends with Stop::NoMemory.
pub const NO_MEMORY: &str = "\u{0}no memory";

fn failed(message: String) -> Stop {
    if message == NO_MEMORY {
        Stop::NoMemory
    } else {
        Stop::Failed(message)
    }
}

pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    // A poisoned lock only means another task panicked; that panic is passed
    // on by the pool's scope, and the plain data behind the lock is still fine.
    m.lock().unwrap_or_else(|e| e.into_inner())
}

struct Run {
    next: AtomicUsize,
    done: AtomicUsize,
    stop: AtomicBool,
    /// Tasks still running, and the first failure.
    state: Mutex<(usize, Option<String>)>,
    wake: Condvar,
}

/// Counts a task out when it ends, however it ends.
struct Exit<'a>(&'a Run);

impl Drop for Exit<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.stop.store(true, Ordering::SeqCst);
        }
        lock(&self.0.state).0 -= 1;
        self.0.wake.notify_all();
    }
}

/// Run `work(state, i)` for every i in 0..n on up to `threads` pool threads,
/// each with its own `init()` state. Progress (items done) goes to `hooks`,
/// mapped onto `from..to` percent; a cancel request stops the work at the
/// next item. A panic in `work` is passed on to the caller once every task
/// has stopped.
///
/// Called from inside one of the caller's callbacks, the items are done on
/// the calling thread instead (see the top of this file).
pub fn for_each<S>(
    threads: i32,
    n: usize,
    hooks: &Hooks,
    (from, to): (f64, f64),
    init: impl Fn() -> S + Sync,
    work: impl Fn(&mut S, usize) -> Result<(), String> + Sync,
) -> Result<(), Stop> {
    if n == 0 {
        return Ok(());
    }
    // A stop asked for before the call is honoured before any work starts.
    if !hooks.poll(from) {
        return Err(Stop::Cancelled);
    }
    if in_callback() {
        let mut state = init();
        let mut asked = Instant::now();
        for i in 0..n {
            if asked.elapsed() >= TICK {
                if !hooks.poll(from + (to - from) * i as f64 / n as f64) {
                    return Err(Stop::Cancelled);
                }
                asked = Instant::now();
            }
            work(&mut state, i).map_err(failed)?;
        }
        hooks.poll(to);
        return Ok(());
    }
    let tasks = tasks_for(threads).min(n);
    let run = Run {
        next: AtomicUsize::new(0),
        done: AtomicUsize::new(0),
        stop: AtomicBool::new(false),
        state: Mutex::new((tasks, None)),
        wake: Condvar::new(),
    };
    let (mut cancelled, told) = (false, hooks.told);
    pool_for(tasks).in_place_scope(|scope| {
        for _ in 0..tasks {
            scope.spawn(|_| {
                let run = &run;
                let _exit = Exit(run);
                let mut state = init();
                while !run.stop.load(Ordering::Relaxed) {
                    let i = run.next.fetch_add(1, Ordering::Relaxed);
                    if i >= n {
                        break;
                    }
                    if let Err(e) = work(&mut state, i) {
                        run.stop.store(true, Ordering::SeqCst);
                        lock(&run.state).1.get_or_insert(e);
                        break;
                    }
                    let done = run.done.fetch_add(1, Ordering::Relaxed) + 1;
                    if let Some(told) = told {
                        told((from + (to - from) * done as f64 / n as f64) / 100.0);
                    }
                }
            });
        }
        // The calling thread: wait, report, and pass a cancel request on.
        let mut guard = lock(&run.state);
        while guard.0 != 0 {
            guard = run.wake.wait_timeout(guard, TICK).unwrap_or_else(|e| e.into_inner()).0;
            if guard.0 == 0 {
                break;
            }
            drop(guard);
            let share = run.done.load(Ordering::Relaxed) as f64 / n as f64;
            if !cancelled && !hooks.poll(from + (to - from) * share) {
                cancelled = true;
                run.stop.store(true, Ordering::SeqCst);
            }
            guard = lock(&run.state);
        }
    });
    if let Some(e) = lock(&run.state).1.take() {
        return Err(failed(e));
    }
    if run.done.load(Ordering::Relaxed) < n {
        // Stopped early: by the caller, or by a callback seen just now.
        return Err(Stop::Cancelled);
    }
    // A stop request that comes now is too late to matter: the result is whole.
    hooks.poll(to);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    /// As if the system had no memory for a thread but the first.
    pub static NO_HELPERS: AtomicBool = AtomicBool::new(false);

    /// The pool's only thread waits for another one, which asks for helpers: there are none,
    /// and it is told so. (It put a task on the pool that nobody took, and waited for it with
    /// the pool's thread waiting for it: P6-H1.)
    #[test]
    fn nobody_waits_for_a_thread_that_could_not_be_started() {
        let mut run = std::process::Command::new(std::env::current_exe().unwrap());
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut run, 0x0800_0000); // CREATE_NO_WINDOW
        let out = run.env("DFV_POOL_THREADS", "8").args(["--exact", "--ignored", "pool::tests::with_one_thread_alone"]).output().unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && said.contains(" 1 passed"), "{said}{}", String::from_utf8_lossy(&out.stderr));
    }

    #[test]
    #[ignore = "refuses the pool its threads: nobody_waits_for_a_thread_that_could_not_be_started runs it"]
    fn with_one_thread_alone() {
        NO_HELPERS.store(true, Ordering::Relaxed);
        let (tell, told) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            pool_for(1).install(|| {
                let other = std::thread::spawn(|| {
                    let lease = pool_for(0);
                    let helpers = lease.more(3);
                    lease.in_place_scope(|s| (0..helpers).for_each(|_| s.spawn(|_| ())));
                    (helpers, pool_for(3).free())
                });
                tell.send(other.join().unwrap()).unwrap();
            })
        });
        let got = told.recv_timeout(Duration::from_secs(10));
        assert_eq!(got.expect("it waits for a thread that never started"), (0, 0));
        assert_eq!((DEFERRED.spawned(), pool().current_num_threads()), (1, 8));
        // Once there is memory, they are there.
        NO_HELPERS.store(false, Ordering::Relaxed);
        let start = Instant::now();
        while LEASED.load(Ordering::Acquire) > 0 && start.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(pool_for(0).more(3), 3);
    }

    unsafe extern "C" fn record(user: *mut c_void, percent: f64) -> i32 {
        lock(&*(user as *const Mutex<Vec<f64>>)).push(percent);
        0
    }

    unsafe extern "C" fn stop_on_second_call(user: *mut c_void, _percent: f64) -> i32 {
        let calls = &*(user as *const AtomicI32);
        (calls.fetch_add(1, Ordering::SeqCst) >= 1) as i32
    }

    fn quiet() -> Hooks<'static> {
        Hooks { cancel: std::ptr::null(), progress: None, user: std::ptr::null_mut(), told: None }
    }

    /// Work that takes a known time whatever the PC: 100 items of 5 ms.
    fn slow(threads: i32, hooks: &Hooks, done: &AtomicUsize) -> Result<(), Stop> {
        for_each(threads, 100, hooks, (10.0, 60.0), || (), |_, _| {
            std::thread::sleep(Duration::from_millis(5));
            done.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
    }

    #[test]
    fn progress_rises_through_its_range_while_the_work_runs() {
        let seen: Mutex<Vec<f64>> = Mutex::default();
        let between = || lock(&seen).iter().filter(|p| **p > 10.0 && **p < 60.0).count();
        let done = AtomicUsize::new(0);
        let hooks = Hooks { cancel: std::ptr::null(), progress: Some(record), user: &seen as *const _ as *mut c_void, told: None };
        // Three times the work goes on only once there was another report from
        // within the range: a full PC may be late with them (a tick is 50 ms),
        // but come they must while it runs.
        let late = Instant::now() + Duration::from_secs(20);
        let got = for_each(2, 100, &hooks, (10.0, 60.0), || (), |_, i| {
            while between() < i / 25 && Instant::now() < late {
                std::thread::sleep(Duration::from_millis(1));
            }
            done.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        assert!(got.is_ok());
        assert_eq!(done.load(Ordering::SeqCst), 100);
        let seen = lock(&seen);
        assert_eq!((seen[0], *seen.last().unwrap()), (10.0, 60.0));
        assert!(seen.windows(2).all(|p| p[0] <= p[1]), "{seen:?}");
        assert!(seen.iter().filter(|p| **p > 10.0 && **p < 60.0).count() >= 3, "{seen:?}");
    }

    #[test]
    fn a_cancel_request_stops_the_work_at_the_next_item() {
        // The flag already set: no item runs.
        let done = AtomicUsize::new(0);
        let flag = AtomicI32::new(1);
        let hooks = Hooks { cancel: &flag, ..quiet() };
        assert!(matches!(slow(4, &hooks, &done), Err(Stop::Cancelled)));
        assert_eq!(done.load(Ordering::SeqCst), 0);

        // The flag set from another thread while the work runs (half a second
        // on one thread): once the first item is done, not after a fixed time,
        // so that a pool kept busy by other tests cannot make it come before
        // the work has begun. (A full PC may leave that thread, or the one that
        // looks at the flag, without a processor for so long: it has to come out
        // right in one of five tries.)
        let by_flag = |_| {
            let (done, flag) = (AtomicUsize::new(0), AtomicI32::new(0));
            let hooks = Hooks { cancel: &flag, ..quiet() };
            let started = Instant::now();
            let result = std::thread::scope(|s| {
                s.spawn(|| {
                    while done.load(Ordering::SeqCst) == 0 && started.elapsed() < Duration::from_secs(60) {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    flag.store(1, Ordering::SeqCst);
                });
                slow(1, &hooks, &done)
            });
            let ran = done.load(Ordering::SeqCst);
            println!("by the flag: {ran} items ran, in {:?}", started.elapsed());
            matches!(result, Err(Stop::Cancelled)) && (1..60).contains(&ran)
        };
        assert!((0..5).any(by_flag));

        // The callback asking to stop: it is not called again afterwards.
        let by_callback = |_| {
            let (done, calls) = (AtomicUsize::new(0), AtomicI32::new(0));
            let hooks = Hooks { cancel: std::ptr::null(), progress: Some(stop_on_second_call), user: &calls as *const _ as *mut c_void, told: None };
            let stopped = matches!(slow(1, &hooks, &done), Err(Stop::Cancelled));
            let (ran, calls) = (done.load(Ordering::SeqCst), calls.load(Ordering::SeqCst));
            println!("by the callback: {ran} items ran, {calls} calls");
            assert!(calls <= 2, "called again after it asked to stop");
            stopped && ran < 60
        };
        assert!((0..5).any(by_callback));
    }

    #[test]
    fn a_failed_item_stops_the_rest_and_a_panic_is_passed_on() {
        let done = AtomicUsize::new(0);
        let result = for_each(1, 1000, &quiet(), (0.0, 100.0), || (), |_, i| {
            done.fetch_add(1, Ordering::SeqCst);
            if i == 3 { Err(format!("item {i} failed")) } else { Ok(()) }
        });
        assert!(matches!(result, Err(Stop::Failed(ref m)) if m == "item 3 failed"));
        assert_eq!(done.load(Ordering::SeqCst), 4);

        let caught = std::panic::catch_unwind(|| {
            for_each(3, 50, &quiet(), (0.0, 100.0), || (), |_, i| {
                if i == 7 {
                    panic!("item 7 went wrong");
                }
                Ok(())
            })
        });
        assert!(caught.is_err(), "the panic reaches the caller, where the exported function turns it into a code");
        // ... and the pool is still usable.
        assert!(for_each(3, 50, &quiet(), (0.0, 100.0), || (), |_, _| Ok(())).is_ok());
        assert!(for_each(3, 0, &quiet(), (0.0, 100.0), || (), |_, _| Err("never run".into())).is_ok());
    }

    /// A callback that calls for_each again gets its work done, on its own
    /// thread, even when the outer call holds every thread of the pool.
    #[test]
    fn work_asked_for_from_inside_a_callback_runs_on_the_calling_thread() {
        struct Inner {
            me: std::thread::ThreadId,
            ran: AtomicUsize,
            elsewhere: AtomicUsize,
            calls: AtomicUsize,
        }
        unsafe extern "C" fn nested(user: *mut c_void, _percent: f64) -> i32 {
            let inner = &*(user as *const Inner);
            assert!(in_callback());
            inner.calls.fetch_add(1, Ordering::SeqCst);
            let result = for_each(i32::MAX, 40, &quiet(), (0.0, 100.0), || (), |_, _| {
                if std::thread::current().id() != inner.me {
                    inner.elsewhere.fetch_add(1, Ordering::SeqCst);
                }
                inner.ran.fetch_add(1, Ordering::SeqCst);
                Ok(())
            });
            assert!(result.is_ok());
            0
        }
        let inner = Inner {
            me: std::thread::current().id(),
            ran: AtomicUsize::new(0),
            elsewhere: AtomicUsize::new(0),
            calls: AtomicUsize::new(0),
        };
        let hooks = Hooks { cancel: std::ptr::null(), progress: Some(nested), user: &inner as *const Inner as *mut c_void, told: None };
        // The outer call asks for every thread of the pool, and each of its
        // items holds its thread until the callback has run twice.
        let threads = pool().current_num_threads();
        assert!(!in_callback());
        let outer = for_each(i32::MAX, threads, &hooks, (0.0, 100.0), || (), |_, _| {
            let started = Instant::now();
            while inner.calls.load(Ordering::SeqCst) < 2 && started.elapsed() < Duration::from_secs(20) {
                std::thread::sleep(Duration::from_millis(1));
            }
            Ok(())
        });
        assert!(outer.is_ok());
        assert!(!in_callback());
        let calls = inner.calls.load(Ordering::SeqCst);
        assert!(calls >= 2);
        assert_eq!(inner.ran.load(Ordering::SeqCst), 40 * calls);
        assert_eq!(inner.elsewhere.load(Ordering::SeqCst), 0, "nested work went to the pool");
    }

    #[test]
    fn an_item_without_memory_ends_the_call_with_its_own_stop() {
        let result = for_each(2, 10, &quiet(), (0.0, 100.0), || (), |_, i| if i == 4 { Err(NO_MEMORY.to_string()) } else { Ok(()) });
        assert!(matches!(result, Err(Stop::NoMemory)), "{result:?}");
    }

    #[test]
    fn no_call_gets_more_tasks_than_it_asked_for() {
        assert_eq!(tasks_for(1), 1);
        assert_eq!(tasks_for(0), 1);
        assert_eq!(tasks_for(-5), 1);
        assert_eq!(tasks_for(i32::MAX), pool().current_num_threads());
        let (now, most) = (AtomicUsize::new(0), AtomicUsize::new(0));
        for_each(2, 40, &quiet(), (0.0, 100.0), || (), |_, _| {
            most.fetch_max(now.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(1));
            now.fetch_sub(1, Ordering::SeqCst);
            Ok(())
        })
        .unwrap();
        assert!(most.load(Ordering::SeqCst) <= 2);
    }

    /// PHASE4_DESIGN 3.6: a pool of 32 threads with 2 started runs scopes
    /// of 64 tasks on those 2 (an unstarted thread is never waited for, its
    /// empty deque is stolen from), then starts the others on demand, and
    /// every result is the same.
    #[test]
    fn a_pool_starts_its_threads_on_demand() {
        static D: Deferred = Deferred::new();
        static RUNNING: AtomicUsize = AtomicUsize::new(0);
        let pool = D.build(32, 2, |i| format!("deferred-test-{i}"), |_| {
            RUNNING.fetch_add(1, Ordering::SeqCst);
        })
        .unwrap();
        assert_eq!(pool.current_num_threads(), 32);
        assert_eq!(D.spawned(), 2);
        let sum_on = |pool: &rayon_core::ThreadPool| {
            let total = AtomicUsize::new(0);
            let names = Mutex::new(std::collections::BTreeSet::new());
            for _ in 0..20 {
                pool.in_place_scope(|s| {
                    for i in 0..64usize {
                        let (total, names) = (&total, &names);
                        s.spawn(move |_| {
                            total.fetch_add(i * i, Ordering::Relaxed);
                            lock(names).insert(std::thread::current().name().unwrap_or("").to_string());
                        });
                    }
                });
            }
            (total.into_inner(), names.into_inner().unwrap())
        };
        let (total, names) = sum_on(&pool);
        assert_eq!(total, 20 * (0..64usize).map(|i| i * i).sum::<usize>());
        assert!(names.iter().all(|n| n == "deferred-test-0" || n == "deferred-test-1"), "{names:?}");
        // A scope of 64 tasks inside a task (nested, on a pool thread) too.
        let inner = AtomicUsize::new(0);
        pool.install(|| {
            pool.scope(|s| {
                for _ in 0..64 {
                    s.spawn(|_| {
                        inner.fetch_add(1, Ordering::Relaxed);
                    });
                }
            })
        });
        assert_eq!(inner.load(Ordering::Relaxed), 64);
        let started = Instant::now();
        while RUNNING.load(Ordering::SeqCst) < 2 && started.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(RUNNING.load(Ordering::SeqCst), 2);

        D.want(5);
        assert_eq!(D.spawned(), 5);
        D.want(3);
        assert_eq!(D.spawned(), 5, "asking for fewer starts nothing");
        D.want(1000);
        assert_eq!(D.spawned(), 32, "never more than the pool's size");
        let started = Instant::now();
        while RUNNING.load(Ordering::SeqCst) < 32 && started.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(RUNNING.load(Ordering::SeqCst), 32);
        let (again, _) = sum_on(&pool);
        assert_eq!(again, total);
    }

    /// P4-14: one thread per usable CPU, but never fewer than `MIN_POOL` on
    /// a PC of two or more, so a PNG's reader and stitcher (pool tasks that
    /// mostly wait) leave two threads to inflate: on 2 CPUs a pool of 2 made
    /// every PNG inflate on one thread.
    #[test]
    fn a_small_pc_still_gets_a_pool_of_four() {
        assert_eq!(size_for(1), 1);
        assert_eq!(size_for(2), 4);
        assert_eq!(size_for(3), 4);
        assert_eq!(size_for(4), 4);
        assert_eq!(size_for(6), 6);
        assert_eq!(size_for(32), 32);
        assert_eq!(size_for(1000), 256);
    }

    #[test]
    fn the_shared_pool_is_sized_by_the_usable_cpus_and_starts_small() {
        assert_eq!(pool_size(Some("3")), 3);
        assert_eq!(pool_size(Some(" 7 ")), 7);
        assert_eq!(pool_size(Some("100000")), 256);
        assert_eq!(pool_size(Some("0")), size_for(usable_cpus()));
        assert_eq!(pool_size(Some("x")), size_for(usable_cpus()));
        assert_eq!(pool_size(None), size_for(usable_cpus()));
        let all = std::thread::available_parallelism().map(|v| v.get()).unwrap_or(4);
        assert!((1..=all).contains(&usable_cpus()));
        // Nothing narrows this test process's affinity: every CPU.
        assert_eq!(usable_cpus(), all);
        // The global pool: at least START_THREADS started (or all, if fewer),
        // and pool_for starts what a call asks for.
        let p = pool();
        assert!(DEFERRED.spawned() >= START_THREADS.min(p.current_num_threads()));
        let n = p.current_num_threads();
        drop(pool_for(n.min(6)));
        assert!(DEFERRED.spawned() >= n.min(6));
        // A lease held: the next call's tasks get threads beyond it.
        {
            let _held = pool_for(n.min(3));
            let _more = pool_for(n.min(4));
            assert!(DEFERRED.spawned() >= n.min(7));
        }
        // A lease never says more tasks are free than it asked for, or than the pool has.
        let one = pool_for(n.min(2));
        assert!(one.free() <= n.min(2));
        // A few at a time: never more than asked for, nor than the pool has.
        let taken = [one.more(2), one.more(2), one.more(n), one.more(n)];
        assert!(taken[0] <= 2 && taken.iter().sum::<usize>() <= n && one.more(0) == 0, "{taken:?}");
        drop(one);
        assert!(DEFERRED.spawned() <= n);
    }

    #[test]
    fn a_lease_counts_the_threads_left_to_it() {
        // A 2-CPU PC: the decode's 2 workers hold the pool; a drawing's helper finds none.
        assert_eq!(free_for(2, 2, 1), 0);
        assert_eq!(free_for(2, 3, 1), 0);
        assert_eq!(free_for(3, 2, 1), 1);
        assert_eq!(free_for(32, 28, 7), 4);
        assert_eq!(free_for(32, 0, 7), 7);
        assert_eq!(free_for(1, 0, 0), 0);
    }

    #[test]
    fn who_waits_lends_the_threads_out() {
        // (More than the other tests ever hold.)
        const MANY: usize = 1 << 20;
        let held = || LEASED.load(Ordering::Acquire) >= MANY;
        let lease = pool_for(MANY);
        assert!(held());
        assert_eq!(lease.more(1), 0, "no thread is left");
        assert!(!lease.lend(held));
        assert!(held());
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| lease.lend(|| panic!("no rows"))));
        assert!(held());
        drop(lease);
        assert!(!held());
    }

    /// `usable_cpus` follows an affinity mask: a child process whose mask
    /// is 2 CPUs (set by `start /affinity 3`) runs this test binary's
    /// `affinity_child` case, which checks it sees 2.
    #[cfg(windows)]
    #[test]
    fn usable_cpus_follow_the_affinity_mask() {
        if std::env::var("DFV_AFFINITY_CHILD").is_ok() {
            return;
        }
        if std::thread::available_parallelism().map(|v| v.get()).unwrap_or(1) < 2 {
            return;
        }
        use std::os::windows::process::CommandExt;
        let me = std::env::current_exe().unwrap();
        // `start` takes a quoted first argument for the window's title.
        let line = format!(
            "/C start \"\" /B /WAIT /AFFINITY 3 \"{}\" --exact pool::tests::affinity_child --nocapture --test-threads=1",
            me.display()
        );
        let out = std::process::Command::new("cmd").raw_arg(line).env("DFV_AFFINITY_CHILD", "2").output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{text}");
        assert!(text.contains("usable cpus in the child: 2"), "{text}");
        // `start /WAIT` does not pass the child's exit code on: its own
        // result line is what says the child's checks held.
        assert!(text.contains("test result: ok. 1 passed"), "{text}");
    }

    #[cfg(windows)]
    #[test]
    fn affinity_child() {
        let Ok(want) = std::env::var("DFV_AFFINITY_CHILD") else { return };
        let n = usable_cpus();
        println!("usable cpus in the child: {n}");
        assert_eq!(n.to_string(), want);
        // P4-14: a 2-CPU process gets a pool of `MIN_POOL`.
        assert_eq!(pool().current_num_threads(), size_for(n));
        assert_eq!(size_for(n), MIN_POOL);
    }
}
