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

use std::cell::Cell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

/// How often the calling thread wakes to look at the cancel flag.
pub const TICK: Duration = Duration::from_millis(20);

static POOL: OnceLock<rayon_core::ThreadPool> = OnceLock::new();

/// The shared pool: one thread per logical CPU, started on first use.
/// DFV_POOL_THREADS in the environment sets another size (read once, when the
/// pool starts): for tests that stand in for a smaller PC, and for holding
/// the library back on a shared machine.
pub fn pool() -> &'static rayon_core::ThreadPool {
    POOL.get_or_init(|| {
        let asked = std::env::var("DFV_POOL_THREADS").ok().and_then(|v| v.trim().parse::<usize>().ok()).filter(|n| *n > 0);
        let n = asked
            .unwrap_or_else(|| std::thread::available_parallelism().map(|v| v.get()).unwrap_or(4))
            .clamp(1, 256);
        rayon_core::ThreadPoolBuilder::new()
            .num_threads(n)
            .thread_name(|i| format!("dfv-core-{i}"))
            .build()
            .expect("the thread pool could not be started")
    })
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
pub struct Hooks {
    /// NULL, or an int the caller sets non-zero (from any thread) to stop.
    pub cancel: *const AtomicI32,
    pub progress: Option<Progress>,
    pub user: *mut c_void,
}

impl Hooks {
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
    let mut cancelled = false;
    pool().in_place_scope(|scope| {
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
                    run.done.fetch_add(1, Ordering::Relaxed);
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

    unsafe extern "C" fn record(user: *mut c_void, percent: f64) -> i32 {
        (*(user as *mut Vec<f64>)).push(percent);
        0
    }

    unsafe extern "C" fn stop_on_second_call(user: *mut c_void, _percent: f64) -> i32 {
        let calls = &*(user as *const AtomicI32);
        (calls.fetch_add(1, Ordering::SeqCst) >= 1) as i32
    }

    fn quiet() -> Hooks {
        Hooks { cancel: std::ptr::null(), progress: None, user: std::ptr::null_mut() }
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
        let mut seen: Vec<f64> = Vec::new();
        let done = AtomicUsize::new(0);
        let hooks = Hooks { cancel: std::ptr::null(), progress: Some(record), user: &mut seen as *mut _ as *mut c_void };
        assert!(slow(2, &hooks, &done).is_ok());
        assert_eq!(done.load(Ordering::SeqCst), 100);
        assert_eq!((seen[0], *seen.last().unwrap()), (10.0, 60.0));
        assert!(seen.windows(2).all(|p| p[0] <= p[1]), "{seen:?}");
        // A quarter of a second of work is at least five ticks.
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
        // the work has begun.
        let flag = AtomicI32::new(0);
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
        assert!(matches!(result, Err(Stop::Cancelled)));
        let ran = done.load(Ordering::SeqCst);
        assert!(ran >= 1 && ran < 60, "{ran} items ran, in {:?}", started.elapsed());

        // The callback asking to stop: it is not called again afterwards.
        let done = AtomicUsize::new(0);
        let calls = AtomicI32::new(0);
        let hooks = Hooks { cancel: std::ptr::null(), progress: Some(stop_on_second_call), user: &calls as *const _ as *mut c_void };
        assert!(matches!(slow(1, &hooks, &done), Err(Stop::Cancelled)));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert!(done.load(Ordering::SeqCst) < 60);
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
        let hooks = Hooks { cancel: std::ptr::null(), progress: Some(nested), user: &inner as *const Inner as *mut c_void };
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
}
