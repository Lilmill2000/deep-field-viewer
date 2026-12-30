//! Calls into the system that may never return, waited for with an end (P6-N3h).
//!
//! ImageIO and VideoToolbox have a service of macOS' decode, and wait for its answer: for one damaged
//! HEIC it never came (`VTTileDecompressionSessionDecodeTile`, on every Intel Mac). No call ends such
//! a wait. So whatever may end there is done on a thread that can be left behind ([`ask`]), and whoever asked goes
//! on when its picture is cancelled, or when the step has lasted longer than it may.
//!
//! **What such a thread touches is its own.** The compiler sees to that: its work is `'static`, it borrows
//! nothing of the asker's. What it has made it shows ([`Desk::show`]), and stands still while the asker looks at
//! it: so rows get into the frame by the asker's hand only, and nobody writes there once that one has gone. One that comes back
//! late lets go of all it has and does nothing else.
//!
//! **Few of them pile up.** A [`Road`] knows who is at work, who was left and isn't back, and who hangs, having had its time.
//! With as many hanging as whoever asks allows, the next is refused at once. While none hangs any number may be at work at
//! once, as sound pictures are to be; from the first on no more than bring both together to that number, and who comes next waits.
//! So a road's hanging threads are never more than that number, or than were at work when the first had its time (a
//! batch has one a core). Where a hang is to be expected, [`Road::one_by_one`] lets in one at a time: there it is one, whoever asks.
//! Of those left that may still be at honest work (the picture was cancelled) there are few, too: beside two nobody begins
//! another. Whoever waits to be let in does so until its picture is cancelled; those it waits for all have their end.
//!
//! What the threads hold isn't promised in `room.rs`: what they took is missing from the free memory anyway, and whoever
//! waits there does so until the promise ends, so that one thread that hangs would hold up all others for good.
//!
//! The program ends beside them as beside any thread. (`mf.rs` and `wic.rs` have `crew.rs`, whose threads work for a
//! caller that waits for all of them, and are left only inside a call.)

use std::any::Any;
use std::cell::Cell;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// How often whoever waits looks whether it still has to.
const LOOK: Duration = Duration::from_millis(20);
/// A look that took longer than this wasn't one: the computer slept. (With much to do it may take five times [`LOOK`]: GitHub's
/// Intel Mac made 24.5 s of 10 while no more than twice that was counted.)
const SLEPT: Duration = Duration::from_millis(500);
/// Of a road's threads that were left and may still come back so many go on beside the next.
const BUSY: usize = 2;
/// For how long a thread waits for more to do.
const IDLE: Duration = Duration::from_secs(2);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// Why nothing came of it.
pub(super) enum Not {
    /// Whoever asked was told to stop.
    Cancelled,
    /// It took longer than it may.
    TooLong,
    /// Too many hang there already.
    TooMany,
    /// There was no thread for it.
    NoThread,
    Panicked(Box<dyn Any + Send>),
}

// -- Who was left ---------------------------------------------------------------------

/// The threads in one kind of calls: each by a number, and once it was left, when its time is over.
pub(super) struct Road {
    on: Mutex<On>,
    /// Somebody is back, or was left.
    change: Condvar,
    alone: bool,
}

struct On {
    last: u64,
    threads: Vec<(u64, Option<Instant>)>,
}

impl On {
    fn add(&mut self) -> u64 {
        self.last += 1;
        self.threads.push((self.last, None));
        self.last
    }

    /// Those at work that are waited for, those that were left and may still come back, and those that hang.
    fn count(&self) -> (usize, usize, usize) {
        let now = Instant::now();
        let of = |is: &dyn Fn(Option<Instant>) -> bool| self.threads.iter().filter(|t| is(t.1)).count();
        (of(&|t| t.is_none()), of(&|t| t.is_some_and(|t| t > now)), of(&|t| t.is_some_and(|t| t <= now)))
    }
}

impl Road {
    const fn with(alone: bool) -> Road {
        Road { on: Mutex::new(On { last: 0, threads: Vec::new() }), change: Condvar::new(), alone }
    }

    pub const fn new() -> Road {
        Road::with(false)
    }

    /// One that lets nobody in while another is at it, waited for or not: so one at most comes to hang there.
    pub const fn one_by_one() -> Road {
        Road::with(true)
    }

    /// How many have had their time and aren't back.
    pub fn hanging(&self) -> usize {
        lock(&self.on).count().2
    }

    /// For tests: as if none had been left. (They are where they are.)
    pub fn forget(&self) {
        lock(&self.on).threads.clear();
        self.change.notify_all();
    }

    /// Wait until there is room for one more, and take it: whoever is let in counts from here on, so that nobody else
    /// gets the same room.
    fn enter(&self, most: usize, stop: &dyn Fn() -> bool) -> Result<u64, Not> {
        let mut on = lock(&self.on);
        loop {
            let (works, left, hanging) = on.count();
            if hanging >= most {
                return Err(Not::TooMany);
            }
            if stop() {
                return Err(Not::Cancelled);
            }
            let room = if self.alone { works + left == 0 } else { left < BUSY && (hanging == 0 || works + left + hanging < most) };
            if room {
                return Ok(on.add());
            }
            on = self.change.wait_timeout(on, LOOK).unwrap_or_else(|p| p.into_inner()).0;
        }
    }

    /// Nobody waits any more for `id`, whose time is over in `after`.
    fn is_left(&self, id: u64, after: Duration) {
        if let Some(t) = lock(&self.on).threads.iter_mut().find(|t| t.0 == id) {
            t.1 = Some(Instant::now() + after);
        }
        self.change.notify_all();
    }

    fn is_back(&self, id: u64) {
        lock(&self.on).threads.retain(|t| t.0 != id);
        self.change.notify_all();
    }
}

// -- The two sides ----------------------------------------------------------------------

/// What the thread is at.
enum Is<M, T> {
    Works,
    /// This is to be looked at.
    Shows(M),
    /// It is being looked at.
    Shown,
    Done(std::thread::Result<T>),
}

struct State<M, T> {
    is: Is<M, T>,
    /// How long this step may last, and which it is.
    most: Duration,
    step: usize,
    /// Nobody waits any more.
    gone: bool,
}

struct Shared<M, T> {
    state: Mutex<State<M, T>>,
    /// For the asker, and for the thread.
    told: Condvar,
    go: Condvar,
}

/// Nobody waits any more: whoever gets this lets go of all and ends.
#[derive(Debug)]
pub(super) struct Gone;

trait Asker<M> {
    fn show(&self, m: M) -> Result<(), Gone>;
    fn allow(&self, most: Duration) -> Result<(), Gone>;
}

/// The thread's side of it.
pub(super) struct Desk<'a, M>(&'a dyn Asker<M>);

impl<M> Desk<'_, M> {
    /// The asker looks at `m`, and this waits until it has. (One that goes says so, however it goes.)
    pub fn show(&self, m: M) -> Result<(), Gone> {
        self.0.show(m)
    }

    /// What comes now may last `most`, from now on. (So may each step after it.)
    pub fn allow(&self, most: Duration) -> Result<(), Gone> {
        self.0.allow(most)
    }
}

impl<M, T> Asker<M> for Shared<M, T> {
    fn show(&self, m: M) -> Result<(), Gone> {
        let mut s = lock(&self.state);
        if !s.gone {
            s.is = Is::Shows(m);
            self.told.notify_one();
            while !s.gone && !matches!(s.is, Is::Works) {
                s = self.go.wait(s).unwrap_or_else(|p| p.into_inner());
            }
        }
        if !s.gone {
            return Ok(());
        }
        // (What nobody looked at goes behind the lock.)
        let is = std::mem::replace(&mut s.is, Is::Works);
        drop(s);
        drop(is);
        Err(Gone)
    }

    fn allow(&self, most: Duration) -> Result<(), Gone> {
        let mut s = lock(&self.state);
        s.most = most;
        s.step += 1;
        if s.gone { Err(Gone) } else { Ok(()) }
    }
}

/// The asker's side: when it goes, however it does, the thread hears of it.
struct Waits<'a, M, T> {
    shared: &'a Shared<M, T>,
    road: &'static Road,
    /// The thread's number there.
    id: u64,
    /// How much longer the thread may be at it.
    left: Duration,
}

impl<M, T> Drop for Waits<'_, M, T> {
    fn drop(&mut self) {
        self.leave(&mut lock(&self.shared.state));
    }
}

impl<M, T> Waits<'_, M, T> {
    /// The thread is on its own from now on, if it isn't done.
    fn leave(&self, s: &mut State<M, T>) {
        if s.gone {
            return;
        }
        if matches!(s.is, Is::Done(_)) {
            return self.road.is_back(self.id);
        }
        // (Both under the lock: the thread can't be back before it is known to have been left.)
        self.road.is_left(self.id, self.left);
        s.gone = true;
        self.shared.go.notify_one();
    }
}

/// `work` on a thread that is left behind when `stop` says so, or when a step of it lasts longer than `most` ([`Desk::allow`]).
/// `take` gets what it shows, on this thread; if it fails that is the answer, and the thread is told.
/// Refused at once if `hanging` threads of `road`'s hang already; and it may have to wait for others there ([`Road`]).
pub(super) fn ask<M: Send + 'static, T: Send + 'static, E>(
    road: &'static Road,
    hanging: usize,
    most: Duration,
    stop: &dyn Fn() -> bool,
    work: impl FnOnce(&Desk<M>) -> T + Send + 'static,
    take: &mut dyn FnMut(M) -> Result<(), E>,
) -> Result<Result<T, E>, Not> {
    let id = road.enter(hanging, stop)?;
    let shared = begin(road, id, most, work).ok_or(Not::NoThread)?;
    let mut waits = Waits { shared: &shared, road, id, left: most };
    let (mut step, mut lasted, mut before) = (0, Duration::ZERO, Instant::now());
    let mut s = lock(&shared.state);
    loop {
        match std::mem::replace(&mut s.is, Is::Works) {
            Is::Done(got) => {
                // (`waits` sees that nobody is left.)
                s.is = Is::Done(Err(Box::new(())));
                return got.map(Ok).map_err(Not::Panicked);
            }
            Is::Shows(m) => {
                s.is = Is::Shown;
                drop(s);
                if let Err(e) = take(m) {
                    return Ok(Err(e));
                }
                s = lock(&shared.state);
                s.is = Is::Works;
                s.step += 1;
                shared.go.notify_one();
            }
            is => s.is = is,
        }
        if s.step != step {
            (step, lasted, before) = (s.step, Duration::ZERO, Instant::now());
        }
        lasted += counted(before.elapsed());
        before = Instant::now();
        waits.left = s.most.saturating_sub(lasted);
        let not = if stop() {
            Not::Cancelled
        } else if waits.left.is_zero() {
            Not::TooLong
        } else {
            s = shared.told.wait_timeout(s, LOOK.min(waits.left)).unwrap_or_else(|p| p.into_inner()).0;
            continue;
        };
        // (Before the lock is let go: what gets ready from here on is let go of by the thread that made it, never by this
        // one, as that may be another call without an end.)
        waits.leave(&mut s);
        return Err(not);
    }
}

/// What a look that took so long counts for: a computer that slept gave the other thread no time either.
fn counted(look: Duration) -> Duration {
    look.min(SLEPT)
}

/// `work`, which nobody needs the end of: waited for no longer than `soon`, and it hangs when it takes longer than `most`.
/// False: there was no thread, and nothing is done. (It waits for nobody's leave: what is to end is there already.)
pub(super) fn last(road: &'static Road, soon: Duration, most: Duration, work: impl FnOnce() + Send + 'static) -> bool {
    let id = lock(&road.on).add();
    let Some(shared) = begin::<(), ()>(road, id, most, move |_| work()) else { return false };
    let _waits = Waits { shared: &shared, road, id, left: most.saturating_sub(soon) };
    let done = |s: &mut State<(), ()>| !matches!(s.is, Is::Done(_));
    drop(shared.told.wait_timeout_while(lock(&shared.state), soon, done).unwrap_or_else(|p| p.into_inner()));
    true
}

/// `work` on its way, `id` with the road; None: there is no thread for it, and the road is told.
fn begin<M: Send + 'static, T: Send + 'static>(
    road: &'static Road,
    id: u64,
    most: Duration,
    work: impl FnOnce(&Desk<M>) -> T + Send + 'static,
) -> Option<Arc<Shared<M, T>>> {
    let state = State { is: Is::Works, most, step: 0, gone: false };
    let shared = Arc::new(Shared { state: Mutex::new(state), told: Condvar::new(), go: Condvar::new() });
    let own = Arc::clone(&shared);
    let job = move || {
        // (`work` has let go of all it had when it is back, however it ended.)
        let got = catch_unwind(AssertUnwindSafe(|| work(&Desk(&*own))));
        let mut s = lock(&own.state);
        if !s.gone {
            s.is = Is::Done(got);
            own.told.notify_one();
            return;
        }
        drop(s);
        // (What it made may be all that is left of the picture, and panic, too.)
        let _ = catch_unwind(AssertUnwindSafe(|| drop(got)));
        road.is_back(id);
    };
    let given = give(Box::new(job));
    if !given {
        road.is_back(id);
    }
    given.then_some(shared)
}

// -- The threads --------------------------------------------------------------------------

type Job = Box<dyn FnOnce() + Send>;

/// Threads that wait for something to do, and what they are to do.
struct Threads {
    idle: usize,
    jobs: Vec<Job>,
}

static THREADS: (Mutex<Threads>, Condvar) = (Mutex::new(Threads { idle: 0, jobs: Vec::new() }), Condvar::new());

/// `job` to a thread that waits for one, or to a new one: making one takes longer than most calls do. False: none is to be had.
fn give(job: Job) -> bool {
    let mut t = lock(&THREADS.0);
    if t.idle > t.jobs.len() {
        t.jobs.push(job);
        THREADS.1.notify_one();
        return true;
    }
    drop(t);
    dfv_core::api::room_for_a_helper().is_ok() && std::thread::Builder::new().name("dfv-waited".into()).spawn(move || works(job)).is_ok()
}

fn works(first: Job) {
    first();
    let mut t = lock(&THREADS.0);
    loop {
        if let Some(job) = t.jobs.pop() {
            drop(t);
            job();
            t = lock(&THREADS.0);
            continue;
        }
        t.idle += 1;
        let (now, waited) = THREADS.1.wait_timeout_while(t, IDLE, |t| t.jobs.is_empty()).unwrap_or_else(|p| p.into_inner());
        t = now;
        t.idle -= 1;
        if waited.timed_out() && t.jobs.is_empty() {
            return;
        }
    }
}

// -- How long ---------------------------------------------------------------------------------

/// How long ImageIO may take for a step of a picture of `pixels` pixels in a file of `bytes`, whether another reader
/// has found its data `damaged`.
///
/// The slowest it was seen at is 0.6 s a megapixel: 64 s for 110 of them in 9,000 tiles, on GitHub's Intel Mac without
/// the machine's help. A sound picture may take eight times that, and its file come over a slow line. A damaged one may
/// have what it gives soon, or not at all.
pub(super) fn patience(pixels: u64, bytes: u64, damaged: bool) -> Duration {
    let millis = if damaged { 10_000 + pixels / 500 } else { 30_000 + pixels / 200 + bytes / 1000 };
    Duration::from_millis(millis)
}

thread_local!(static DAMAGED: Cell<bool> = const { Cell::new(false) });

/// `ask`, on this thread, for a picture whose data another reader has found damaged, if `yes`.
pub(super) fn doubting<T>(yes: bool, ask: impl FnOnce() -> T) -> T {
    /// (Put back though `ask` panics.)
    struct Was(bool);
    impl Drop for Was {
        fn drop(&mut self) {
            DAMAGED.set(self.0);
        }
    }
    let _was = Was(DAMAGED.replace(yes));
    ask()
}

pub(super) fn doubted() -> bool {
    DAMAGED.get()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::mpsc::channel;

    const NEVER: &dyn Fn() -> bool = &|| false;
    const LONG: Duration = Duration::from_secs(60);

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// (A function's, so that the lock isn't held beside it.)
    fn left(road: &Road) -> usize {
        lock(&road.on).threads.len()
    }

    /// What a decoder has that hangs: it says so when it is let go of.
    struct Own(Vec<u8>, Arc<AtomicUsize>);

    impl Own {
        fn new(alive: &Arc<AtomicUsize>) -> Own {
            alive.fetch_add(1, Ordering::AcqRel);
            Own(vec![7; 100_000], Arc::clone(alive))
        }
    }

    impl Drop for Own {
        fn drop(&mut self) {
            self.0.fill(0);
            self.1.fetch_sub(1, Ordering::AcqRel);
        }
    }

    fn until(what: &str, is: impl Fn() -> bool) {
        let began = Instant::now();
        while !is() {
            assert!(began.elapsed() < LONG, "{what}");
            std::thread::sleep(ms(1));
        }
    }

    /// Rows as `apple.rs` shows them: `n` times some that are drawn anew in the same place.
    fn rows(desk: &Desk<Arc<Mutex<Own>>>, own: Own, n: u8, each: Duration) -> Result<u8, Gone> {
        let own = Arc::new(Mutex::new(own));
        for k in 0..n {
            std::thread::sleep(each);
            // (`try_lock`: nobody may be looking while it is drawn.)
            own.try_lock().expect("somebody looks at it").0.fill(k);
            desk.show(Arc::clone(&own))?;
        }
        Ok(n)
    }

    #[test]
    fn a_slow_good_one_gives_all_it_has_in_order() {
        static ROAD: Road = Road::new();
        let alive = Arc::default();
        let (own, mut frame) = (Own::new(&alive), Vec::new());
        // (All of it lasts longer than a step may.)
        let got = ask(&ROAD, 1, ms(400), NEVER, move |desk| rows(desk, own, 20, ms(30)), &mut |own: Arc<Mutex<Own>>| -> Result<(), ()> {
            frame.push(own.try_lock().unwrap().0[99_999]);
            Ok(())
        });
        assert!(matches!(got, Ok(Ok(Ok(20)))));
        assert_eq!(frame, (0..20).collect::<Vec<u8>>());
        assert_eq!((alive.load(Ordering::Acquire), left(&ROAD)), (0, 0));
        // And a step that is allowed more than those before it.
        let got = ask(&ROAD, 1, ms(200), NEVER, |desk: &Desk<()>| desk.allow(LONG).map(|()| std::thread::sleep(ms(500))), &mut |()| Ok::<(), ()>(()));
        assert!(matches!(got, Ok(Ok(Ok(())))));
    }

    /// It is given up when its time is over, no later; what it has stays its own; and when it does come back it writes nothing and lets go of all.
    #[test]
    fn one_that_never_answers_is_left_with_all_it_has() {
        static ROAD: Road = Road::new();
        let alive = Arc::new(AtomicUsize::new(0));
        let own = Own::new(&alive);
        let (go, goes) = channel::<()>();
        let (seen, wrote, began) = (AtomicUsize::new(0), Arc::new(AtomicBool::new(false)), Instant::now());
        let late = Arc::clone(&wrote);
        let got = ask(
            &ROAD,
            1,
            ms(150),
            NEVER,
            move |desk| {
                let own = Arc::new(Mutex::new(own));
                desk.show(Arc::clone(&own))?;
                let _ = goes.recv();
                own.lock().unwrap().0.fill(9);
                let after = desk.show(Arc::clone(&own));
                late.store(after.is_ok(), Ordering::Release);
                after
            },
            &mut |_: Arc<Mutex<Own>>| {
                seen.fetch_add(1, Ordering::AcqRel);
                Ok::<(), ()>(())
            },
        );
        assert!(matches!(got, Err(Not::TooLong)));
        assert!(began.elapsed() >= ms(150), "{:?}", began.elapsed());
        assert_eq!((alive.load(Ordering::Acquire), ROAD.hanging()), (1, 1));
        // While it hangs the next is refused at once, or not where more may hang.
        let asked = |hanging| ask(&ROAD, hanging, LONG, NEVER, |_: &Desk<()>| 5, &mut |()| Ok::<(), ()>(()));
        assert!(matches!(asked(1), Err(Not::TooMany)) && matches!(asked(2), Ok(Ok(5))));
        drop(go);
        until("it keeps what it has", || alive.load(Ordering::Acquire) == 0 && ROAD.hanging() == 0);
        assert!(!wrote.load(Ordering::Acquire) && seen.into_inner() == 1);
        assert!(matches!(asked(1), Ok(Ok(5))));
    }

    #[test]
    fn a_cancel_is_heard_at_once_and_is_no_word_against_the_road() {
        static ROAD: Road = Road::new();
        let (alive, stop) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicBool::new(false)));
        let mut open = Vec::new();
        for n in 1..=2 {
            let own = Own::new(&alive);
            let ((go, goes), (is, there), word) = (channel::<()>(), channel::<()>(), Arc::clone(&stop));
            stop.store(false, Ordering::Release);
            open.push(go);
            let says = std::thread::spawn(move || {
                there.recv().unwrap();
                word.store(true, Ordering::Release);
                Instant::now()
            });
            let work = move |_: &Desk<()>| {
                is.send(()).unwrap();
                let _ = goes.recv();
                drop(own);
            };
            let got = ask(&ROAD, 1, LONG, &|| stop.load(Ordering::Acquire), work, &mut |()| Ok::<(), ()>(()));
            assert!(matches!(got, Err(Not::Cancelled)));
            // (Twenty times as long as it should take: the machine is busy.)
            assert!(says.join().unwrap().elapsed() < LOOK * 20);
            assert_eq!((left(&ROAD), ROAD.hanging(), alive.load(Ordering::Acquire)), (n, 0, n));
        }
        // Two are still at it: the next waits for one of them, unless it is told to stop.
        let asked = |stop: &dyn Fn() -> bool| ask(&ROAD, 1, LONG, stop, |_: &Desk<()>| 5, &mut |()| Ok::<(), ()>(()));
        assert!(matches!(asked(&|| true), Err(Not::Cancelled)));
        let later = std::thread::spawn(move || {
            std::thread::sleep(ms(60));
            drop(open.pop());
            open
        });
        let began = Instant::now();
        assert!(matches!(asked(NEVER), Ok(Ok(5))) && began.elapsed() >= ms(50));
        drop(later.join().unwrap());
        until("they aren't back", || alive.load(Ordering::Acquire) == 0 && left(&ROAD) == 0);
    }

    #[test]
    fn several_hang_at_once_and_no_more_than_may() {
        static ROAD: Road = Road::new();
        let alive = Arc::new(AtomicUsize::new(0));
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let nots: Vec<_> = std::thread::scope(|s| {
            let each = |_| {
                let (own, gate) = (Own::new(&alive), Arc::clone(&gate));
                let work = move |_: &Desk<()>| {
                    drop(gate.1.wait_while(lock(&gate.0), |open| !*open));
                    drop(own);
                };
                s.spawn(move || ask(&ROAD, 4, ms(100), NEVER, work, &mut |()| Ok::<(), ()>(())).err().unwrap())
            };
            (0..4).map(each).collect::<Vec<_>>().into_iter().map(|t| t.join().unwrap()).collect()
        });
        assert!(nots.iter().all(|n| matches!(n, Not::TooLong)));
        assert_eq!((ROAD.hanging(), alive.load(Ordering::Acquire)), (4, 4));
        let began = Instant::now();
        assert!(matches!(ask(&ROAD, 4, LONG, NEVER, |_: &Desk<()>| (), &mut |()| Ok::<(), ()>(())), Err(Not::TooMany)));
        assert!(began.elapsed() < Duration::from_secs(5));
        *lock(&gate.0) = true;
        gate.1.notify_all();
        until("they aren't back", || alive.load(Ordering::Acquire) == 0 && ROAD.hanging() == 0);
    }

    /// Askers that all come at once, `n` of them, each with work that hangs until the gate opens: what each was told, how many
    /// threads hang then, and how many were at work at most.
    fn all_at_once(road: &'static Road, hanging: usize, n: usize, most: Duration) -> (Vec<Not>, usize, usize) {
        let (alive, begun) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let (start, before) = (std::sync::Barrier::new(n), left(road));
        let nots = std::thread::scope(|s| {
            let each = |_| {
                let (own, gate, begun, start) = (Own::new(&alive), Arc::clone(&gate), Arc::clone(&begun), &start);
                let work = move |_: &Desk<()>| {
                    begun.fetch_add(1, Ordering::AcqRel);
                    drop(gate.1.wait_while(lock(&gate.0), |open| !*open));
                    drop(own);
                };
                s.spawn(move || {
                    start.wait();
                    ask(road, hanging, most, NEVER, work, &mut |()| Ok::<(), ()>(())).err().unwrap()
                })
            };
            (0..n).map(each).collect::<Vec<_>>().into_iter().map(|t| t.join().unwrap()).collect()
        });
        let hang = road.hanging();
        *lock(&gate.0) = true;
        gate.1.notify_all();
        until("they aren't back", || alive.load(Ordering::Acquire) == 0 && left(road) == before);
        (nots, hang, begun.load(Ordering::Acquire))
    }

    /// Where a hang is to be expected one hangs, however many ask at once; all others are told so.
    #[test]
    fn of_many_doubted_at_once_one_hangs() {
        static ROAD: Road = Road::one_by_one();
        let (nots, hang, begun) = all_at_once(&ROAD, 1, 30, ms(200));
        let of = |is: fn(&Not) -> bool| nots.iter().filter(|n| is(n)).count();
        assert_eq!((of(|n| matches!(n, Not::TooLong)), of(|n| matches!(n, Not::TooMany))), (1, 29));
        assert_eq!((hang, begun), (1, 1));
        // Those that don't hang all get their turn, one at a time, and a cancel is heard by whoever waits for his.
        let at = Arc::new(AtomicUsize::new(0));
        std::thread::scope(|s| {
            for _ in 0..12 {
                let at = Arc::clone(&at);
                let work = move |_: &Desk<()>| {
                    assert_eq!(at.fetch_add(1, Ordering::AcqRel), 0, "two at once");
                    std::thread::sleep(ms(2));
                    at.fetch_sub(1, Ordering::AcqRel);
                };
                s.spawn(move || assert!(matches!(ask(&ROAD, 1, LONG, NEVER, work, &mut |()| Ok::<(), ()>(())), Ok(Ok(())))));
            }
        });
        let ((go, goes), (is, there)) = (channel::<()>(), channel::<()>());
        let first = move |_: &Desk<()>| {
            is.send(()).unwrap();
            let _ = goes.recv();
        };
        std::thread::scope(|s| {
            let first = s.spawn(move || ask(&ROAD, 1, LONG, NEVER, first, &mut |()| Ok::<(), ()>(())).is_ok());
            there.recv().unwrap();
            let began = Instant::now();
            let not = ask(&ROAD, 1, LONG, &|| began.elapsed() > ms(50), |_: &Desk<()>| (), &mut |()| Ok::<(), ()>(()));
            assert!(matches!(not, Err(Not::Cancelled)));
            drop(go);
            assert!(first.join().unwrap());
        });
        assert_eq!(left(&ROAD), 0);
    }

    /// Sound pictures are asked for all at once while none hangs. From the first that does on, no more are let in than may hang
    /// in all; and it is refused only when so many do.
    #[test]
    fn once_one_hangs_no_more_are_let_in_than_may() {
        static ROAD: Road = Road::new();
        // (All of them were at work before the first had its time.)
        let (nots, hang, begun) = all_at_once(&ROAD, 4, 12, ms(1500));
        assert!(nots.iter().all(|n| matches!(n, Not::TooLong)));
        assert_eq!((hang, begun), (12, 12));
        // With one there, of twelve more three are let in.
        let (go, goes) = channel::<()>();
        assert!(matches!(ask(&ROAD, 4, ms(20), NEVER, move |_: &Desk<()>| _ = goes.recv(), &mut |()| Ok::<(), ()>(())), Err(Not::TooLong)));
        let (nots, hang, begun) = all_at_once(&ROAD, 4, 12, ms(200));
        assert_eq!((nots.iter().filter(|n| matches!(n, Not::TooLong)).count(), hang, begun), (3, 4, 3));
        drop(go);
        until("it isn't back", || left(&ROAD) == 0);
    }

    /// A panic on either side is that side's own, and nothing is left of it.
    #[test]
    fn a_panic_is_an_answer() {
        static ROAD: Road = Road::new();
        let alive = Arc::new(AtomicUsize::new(0));
        let own = Own::new(&alive);
        let got = ask(
            &ROAD,
            1,
            LONG,
            NEVER,
            move |_: &Desk<()>| {
                let _own = own;
                panic!("on purpose")
            },
            &mut |()| Ok::<(), ()>(()),
        );
        let Err(Not::Panicked(why)) = got.map(|r: Result<(), ()>| r) else { panic!("no word of it") };
        assert!(crate::work::panic_error(why).reason.contains("on purpose"));
        assert_eq!((alive.load(Ordering::Acquire), left(&ROAD)), (0, 0));
        // The asker's: the thread is told.
        let own = Own::new(&alive);
        let asker = catch_unwind(AssertUnwindSafe(|| ask(&ROAD, 1, LONG, NEVER, move |desk| rows(desk, own, 3, ms(0)), &mut |_| -> Result<(), ()> { panic!("on purpose") }).is_ok()));
        assert!(asker.is_err());
        until("it wasn't told", || alive.load(Ordering::Acquire) == 0 && left(&ROAD) == 0);
        // And one that is late has nobody to tell.
        let (own, (go, goes)) = (Own::new(&alive), channel::<()>());
        let work = move |_: &Desk<()>| {
            let _own = own;
            let _ = goes.recv();
            panic!("on purpose")
        };
        assert!(matches!(ask(&ROAD, 1, ms(50), NEVER, work, &mut |()| Ok::<(), ()>(())).map(|r: Result<(), ()>| r), Err(Not::TooLong)));
        drop(go);
        until("it isn't back", || alive.load(Ordering::Acquire) == 0 && left(&ROAD) == 0);
    }

    /// An asker that doesn't want what it is shown goes, and says why.
    #[test]
    fn what_the_asker_refuses_ends_the_work() {
        static ROAD: Road = Road::new();
        let alive = Arc::new(AtomicUsize::new(0));
        let (own, mut n) = (Own::new(&alive), 0);
        let got = ask(&ROAD, 1, LONG, NEVER, move |desk| rows(desk, own, 9, ms(0)), &mut |_| {
            n += 1;
            if n == 3 { Err("no room") } else { Ok(()) }
        });
        assert!(matches!(got, Ok(Err("no room"))) && n == 3);
        until("it goes on", || alive.load(Ordering::Acquire) == 0 && left(&ROAD) == 0);
    }

    #[test]
    fn the_last_call_is_waited_for_a_while() {
        static ROAD: Road = Road::new();
        let done = Arc::new(AtomicBool::new(false));
        let own = Arc::clone(&done);
        assert!(last(&ROAD, LONG, LONG, move || own.store(true, Ordering::Release)) && done.load(Ordering::Acquire));
        let ((go, goes), began) = (channel::<()>(), Instant::now());
        assert!(last(&ROAD, ms(30), ms(40), move || _ = goes.recv()));
        assert!(began.elapsed() >= ms(30));
        until("it doesn't hang", || ROAD.hanging() == 1);
        drop(go);
        until("it isn't back", || left(&ROAD) == 0);
    }

    /// Asked again and again, few threads do it all; and what a call costs beside itself. (No mark: it is told.)
    #[test]
    fn threads_are_used_again() {
        static ROAD: Road = Road::new();
        let names = Arc::new(Mutex::new(std::collections::HashSet::new()));
        const N: u32 = 2000;
        let began = Instant::now();
        for _ in 0..N {
            let names = Arc::clone(&names);
            let one = move |_: &Desk<()>| _ = lock(&names).insert(std::thread::current().id());
            assert!(matches!(ask(&ROAD, 1, LONG, NEVER, one, &mut |()| Ok::<(), ()>(())), Ok(Ok(()))));
        }
        println!("{:?} a call, by {} threads", began.elapsed() / N, lock(&names).len());
        assert!(lock(&names).len() < N as usize / 4);
    }

    #[test]
    fn a_busy_computer_doesnt_stretch_the_time_and_a_night_is_none() {
        assert_eq!([ms(20), ms(98), ms(400), Duration::from_secs(30_000)].map(counted), [ms(20), ms(98), ms(400), SLEPT]);
    }

    #[test]
    fn how_long_is_far_more_than_a_picture_takes() {
        // The 110 megapixels in 9,000 tiles that took 64 s, 22 in tiles that took 10, a RAW of 45 in 60 MB; and file 169.
        let s = |px, bytes, damaged| patience(px, bytes, damaged).as_secs();
        assert_eq!([s(110_000_000, 9_000_000, false), s(22_000_000, 2_000_000, false), s(45_000_000, 60_000_000, false)], [589, 142, 315]);
        assert_eq!([s(65_536, 5_000, false), s(65_536, 5_000, true), s(24_000_000, 3_000_000, true)], [30, 10, 58]);
        assert!(!doubted() && doubting(true, || doubted() && !doubting(false, doubted) && doubted()) && !doubted());
    }
}
