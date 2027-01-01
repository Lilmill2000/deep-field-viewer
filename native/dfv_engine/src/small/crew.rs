//! Threads that may be left behind in a call into Windows' HEVC decoder.
//!
//! Refused memory in the middle of a picture, that decoder can wait for ever: the
//! thread that called `ProcessOutput` waits for an event which a thread of the decoder's
//! own should set, and that one waits for work (HEVCDECODER_STORE.dll, seen on the
//! stacks of a load that hung, P6-W5d's review). No call ends that wait, and memory that comes
//! back doesn't either. So whoever calls it has a [`Seat`], and [`run`] looks after them:
//! one that is away in a call for too long is left there, and the picture is refused for
//! want of memory. Should its call ever return, the thread lets go of what it has, touches
//! nothing of the caller's, and ends.
//!
//! Between two calls nobody is left: there a thread may use what is its caller's.
//!
//! To begin with COM and Media Foundation and to end with them are calls of this kind too
//! (`wic::in_apartment`; P6-H1): ending waits for the decoder's own threads. When the work
//! is done nobody has to wait for that ([`Seat::last`]).

use std::mem::ManuallyDrop;
use std::ops::Deref;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use super::heif::Failed;
use super::hevc_decoder::Crew;
use crate::sys::{kept, spare};

/// How often somebody looks after them.
pub(super) const LOOK: Duration = Duration::from_millis(20);
/// For how long a call may last, by whether memory was short meanwhile; and for each
/// megapixel of a coded picture as much more as `EACH`, which the slowest PC needs.
pub(super) const SHORT: Duration = Duration::from_secs(3);
const LONG: Duration = Duration::from_secs(30);
/// The same when a RAW was at work beside it. What memory there is is held for that (`sys::kept`),
/// so the decoder may be the only one to be refused some, for a moment that nobody sees. (Not
/// `SHORT`: as a rule there is enough, and a slow PC has much to do then.)
const BESIDE: Duration = Duration::from_secs(10);
const EACH: Duration = Duration::from_secs(1);
/// With less than this to be had memory is short, whatever a decoder takes.
const LITTLE: u64 = 96 << 20;

const HERE: u32 = 0;
const AWAY: u32 = 1;
const LEFT: u32 = 2;

/// How many threads were left in a call, and how many decoders were made; for tests.
pub(super) static THREADS_LEFT: AtomicUsize = AtomicUsize::new(0);
pub(super) static DECODERS: AtomicUsize = AtomicUsize::new(0);

/// Where a thread is.
#[derive(Default)]
pub(crate) struct Seat {
    is: AtomicU32,
    /// Its calls so far.
    calls: AtomicU32,
    /// What it was there for is done.
    done: AtomicBool,
}

impl Seat {
    /// `call`, which may never return, and so uses nothing but what is this thread's own.
    /// An error: the thread was left; whoever gets it returns at once.
    pub fn call<T>(&self, call: impl FnOnce() -> T) -> Result<T, Failed> {
        // (Only this thread goes away and comes back.)
        match self.is.load(Ordering::Acquire) {
            AWAY => return Ok(call()),
            LEFT => return Err(Failed::Memory),
            _ => {}
        }
        self.calls.fetch_add(1, Ordering::Relaxed);
        self.is.store(AWAY, Ordering::Release);
        let got = call();
        match self.is.compare_exchange(AWAY, HERE, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => Ok(got),
            Err(_) => Err(Failed::Memory),
        }
    }

    /// `call`, when what this thread was there for is done: whoever waits for it does so for
    /// `SHORT` at most, and then nothing went wrong. An error: as `call`'s.
    pub fn last(&self, call: impl FnOnce()) -> Result<(), Failed> {
        self.done.store(true, Ordering::Release);
        self.call(call)
    }

    pub fn left(&self) -> bool {
        self.is.load(Ordering::Acquire) == LEFT
    }

    /// Whether it was left, for one that has ended (in a call, if that panicked).
    fn ended_left(&self) -> bool {
        let _ = self.is.compare_exchange(AWAY, HERE, Ordering::AcqRel, Ordering::Acquire);
        self.left()
    }
}

/// Something of the decoder's: to let go of it is a call as well.
pub(super) struct Held<T>(ManuallyDrop<T>, Arc<Seat>);

impl<T> Held<T> {
    pub fn new(of: T, seat: &Arc<Seat>) -> Held<T> {
        Held(ManuallyDrop::new(of), Arc::clone(seat))
    }
}

#[cfg(test)]
impl<T> Held<T> {
    /// (For what every call must be one of the seat's: `mf::Decoder`.)
    fn in_a_call(&self) {
        assert_ne!(self.1.is.load(Ordering::Acquire), HERE, "a call into the decoder that nobody can be left in");
    }
}

impl<T> Held<T> {
    /// It, for a call.
    pub fn called(&self) -> &T {
        #[cfg(test)]
        self.in_a_call();
        &self.0
    }
}

impl<T> Deref for Held<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T> Drop for Held<T> {
    #[inline(never)]
    fn drop(&mut self) {
        // SAFETY: once, here.
        let mut go = || unsafe { ManuallyDrop::drop(&mut self.0) };
        if self.1.left() { go() } else { drop(self.1.call(go)) }
    }
}

/// What there is of memory while a crew works.
struct Watch {
    /// What one of them takes.
    each: u64,
    times: usize,
    /// Of `FEW` and `RAW` what was so at any time since it began.
    saw: AtomicU32,
}

/// Memory was short.
const FEW: u32 = 1;
/// A RAW was promised some.
const RAW: u32 = 2;

impl Watch {
    #[inline(never)]
    fn look(&self) -> u32 {
        let few = spare::times() != self.times || crate::sys::left().is_some_and(|left| left < self.each.max(LITTLE));
        let now = few as u32 * FEW | kept::any() as u32 * RAW;
        self.saw.fetch_or(now, Ordering::AcqRel) | now
    }

    /// Whether memory was short at any time since it began, or is now.
    fn short(&self) -> bool {
        self.look() & FEW != 0
    }

    /// For how long a call may last by now.
    fn most(&self) -> Duration {
        match self.look() {
            0 => LONG,
            RAW => BESIDE,
            _ => SHORT,
        }
    }
}

struct Shared {
    /// How many have ended, and what went wrong first.
    ended: Mutex<(usize, Option<Failed>)>,
    told: Condvar,
    watch: Watch,
}

/// `work` on threads of their own, and whether memory was short meanwhile. What went
/// wrong then went wrong for that, whatever the decoder called it: E_UNEXPECTED as a rule.
/// `pin` is called before one is left.
pub(super) fn run(crew: &Crew, pin: &dyn Fn(), work: &(dyn Fn(&Arc<Seat>) -> Result<(), Failed> + Sync)) -> Result<bool, Failed> {
    type Work<'a> = dyn Fn(&Arc<Seat>) -> Result<(), Failed> + Sync + 'a;
    type Stop<'a> = dyn Fn() + Sync + 'a;
    // SAFETY: this returns only when each thread has ended with it or was left in a call:
    // then it uses it no more (`Seat::call`).
    let (work, stop) = unsafe { (std::mem::transmute::<&Work<'_>, &'static Work<'static>>(work), std::mem::transmute::<&Stop<'_>, &'static Stop<'static>>(crew.stop)) };
    let watch = Watch { each: crew.each, times: spare::times(), saw: AtomicU32::new(kept::any() as u32 * RAW) };
    let shared = Arc::new(Shared { ended: Mutex::default(), told: Condvar::new(), watch });
    let looking = crate::how::looking();
    let start = || -> Option<Arc<Seat>> {
        let seat = Arc::new(Seat::default());
        let (shared, own, looking) = (Arc::clone(&shared), Arc::clone(&seat), looking.clone());
        let sits = move || {
            let ran = catch_unwind(AssertUnwindSafe(|| crate::how::go_on(looking, || work(&own))));
            if own.ended_left() {
                return;
            }
            let went = ran.unwrap_or_else(|_| Err(Failed::NoCom("the decoder's thread panicked".to_string())));
            let wrong = went.err().map(|f| if !matches!(f, Failed::Memory) && shared.watch.short() { Failed::Memory } else { f });
            if wrong.is_some() {
                stop();
            }
            let mut ended = shared.ended.lock().unwrap_or_else(|p| p.into_inner());
            ended.0 += 1;
            ended.1 = ended.1.take().or(wrong);
            shared.told.notify_all();
        };
        std::thread::Builder::new().spawn(sits).ok().map(|_| seat)
    };
    let lease = if crew.apart || crew.n < 2 { None } else { dfv_core::api::pool_if(0) };
    // The threads; the call each was last seen in, and for how long.
    let mut seats: Vec<(Arc<Seat>, u32, Duration)> = Vec::new();
    seats.push((start().ok_or(Failed::Memory)?, 0, Duration::ZERO));
    let more = |seats: &mut Vec<_>| {
        let want = crew.n - seats.len();
        let get = if crew.apart { want } else { lease.as_ref().map_or(0, |l| l.more(want)) };
        for _ in 0..get {
            // (Without another thread the others do it all.)
            let Some(seat) = dfv_core::api::room_for_a_helper().and_then(|()| start().ok_or(std::io::ErrorKind::OutOfMemory.into())).ok() else { break };
            seats.push((seat, 0, Duration::ZERO));
        }
    };
    more(&mut seats);
    // (Those left before they were done, and all that were left.)
    let (mut lost, mut left, mut before) = (0, 0, Instant::now());
    let mut ended = shared.ended.lock().unwrap_or_else(|p| p.into_inner());
    while ended.0 + left < seats.len() {
        ended = shared.told.wait_timeout(ended, LOOK).unwrap_or_else(|p| p.into_inner()).0;
        // (A PC that slept, or gave this thread no time, gave the decoder none.)
        let gone = before.elapsed().min(LOOK * 2);
        before = Instant::now();
        let some = ended.0 == 0;
        drop(ended);
        let most = shared.watch.most() + EACH * (crew.pixels >> 20) as u32;
        for (seat, call, long) in &mut seats {
            let now = seat.calls.load(Ordering::Relaxed);
            *long = if seat.is.load(Ordering::Acquire) == AWAY && now == *call { *long + gone } else { Duration::ZERO };
            *call = now;
            let done = seat.done.load(Ordering::Acquire);
            if *long > if done { SHORT } else { most } {
                pin();
                if seat.is.compare_exchange(AWAY, LEFT, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                    left += 1;
                    THREADS_LEFT.fetch_add(1, Ordering::Relaxed);
                    if !done {
                        lost += 1;
                        stop();
                    }
                }
            }
        }
        // (Threads that others have given back meanwhile.)
        if some && !crew.apart && seats.len() < crew.n {
            more(&mut seats);
        }
        ended = shared.ended.lock().unwrap_or_else(|p| p.into_inner());
    }
    match ended.1.take() {
        _ if lost > 0 => Err(Failed::Memory),
        Some(f) => Err(f),
        None => Ok(shared.watch.short()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    static NOT: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

    fn crew(n: usize, stop: &(dyn Fn() + Sync)) -> Crew<'_> {
        Crew { n, apart: true, each: u64::MAX, pixels: 0, stop, cancel: &NOT }
    }

    /// (`each` says that memory is short.) One waits for ever, one works: the caller
    /// goes on, and what the first has is let go when its call does return.
    #[test]
    fn one_that_never_returns_is_left() {
        let (stopped, next, pinned) = (AtomicBool::new(false), AtomicU32::new(0), AtomicBool::new(false));
        let (go, goes) = std::sync::mpsc::channel::<()>();
        let (goes, own) = (Arc::new(Mutex::new(goes)), Arc::new(()));
        let start = Instant::now();
        let ran = run(&crew(2, &|| stopped.store(true, Ordering::Release)), &|| pinned.store(true, Ordering::Release), &|seat| {
            let held = Held::new(Arc::clone(&own), seat);
            if next.fetch_add(1, Ordering::AcqRel) == 0 {
                let goes = Arc::clone(&goes);
                seat.call(move || goes.lock().unwrap().recv().unwrap_or(()))?;
                unreachable!("it was left");
            }
            seat.call(|| std::thread::sleep(Duration::from_millis(5)))?;
            drop(held);
            Ok(())
        });
        assert!(matches!(ran, Err(Failed::Memory)) && stopped.into_inner() && pinned.into_inner());
        assert!(start.elapsed() >= SHORT && start.elapsed() < SHORT * 4, "{:?}", start.elapsed());
        assert_eq!(Arc::strong_count(&own), 2);
        drop(go);
        while Arc::strong_count(&own) > 1 {
            assert!(start.elapsed() < SHORT * 8, "it keeps what it has");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// What comes after the work may last as long as it likes: the work stands (P6-H1).
    #[test]
    fn the_last_call_is_not_waited_for() {
        let (go, goes) = std::sync::mpsc::channel::<()>();
        let (goes, stopped, start) = (Mutex::new(Some(goes)), AtomicBool::new(false), Instant::now());
        // (`each`: memory isn't short, and another call would be waited for `LONG`.)
        let stop = || stopped.store(true, Ordering::Release);
        let plenty = Crew { each: 0, ..crew(1, &stop) };
        let ran = run(&plenty, &|| (), &|seat| {
            let goes = goes.lock().unwrap().take().unwrap();
            seat.last(move || _ = goes.recv())
        });
        assert!(ran.is_ok() && !stopped.into_inner());
        assert!(start.elapsed() >= SHORT && start.elapsed() < SHORT * 4, "{:?}", start.elapsed());
        drop(go);
    }

    /// A RAW beside it that is refused some gets it after all (`sys::kept`): what the decoder
    /// was refused in that moment it waits for all the same (P6-H2's review: for `LONG`). And
    /// when nobody was refused any that is known of, it isn't waited for as long as without the RAW.
    #[test]
    fn a_raw_beside_it_makes_the_wait_shorter() {
        crate::room::by_itself("small::crew::tests::beside_a_raw");
    }

    #[test]
    #[ignore = "promises for the whole process: a_raw_beside_it_makes_the_wait_shorter runs it"]
    fn beside_a_raw() {
        // (`each`: there is plenty whenever somebody looks.)
        let plenty = Crew { each: 0, ..crew(1, &|| ()) };
        for (refused, most) in [(true, SHORT), (false, BESIDE)] {
            let (go, goes) = std::sync::mpsc::channel::<()>();
            let (goes, start) = (Arc::new(Mutex::new(goes)), Instant::now());
            let raw = Mutex::new(Some(kept::keep(100 << 20).unwrap()));
            let ran = run(&plenty, &|| (), &|seat| {
                assert!(!refused || !kept::instead(&std::ptr::dangling_mut).is_null(), "it had none to give");
                let goes = Arc::clone(&goes);
                // (It is done long before.)
                drop(raw.lock().unwrap().take());
                seat.call(move || goes.lock().unwrap().recv().unwrap_or(()))
            });
            assert!(matches!(ran, Err(Failed::Memory)));
            assert!(start.elapsed() >= most && start.elapsed() < most + SHORT * 2, "{refused}: {:?}", start.elapsed());
            drop(go);
        }
    }

    #[test]
    fn what_went_wrong_for_want_of_memory_is_called_so() {
        let e_unexpected = || Err(Failed::Hresult("ProcessMessage", 0x8000FFFFu32 as i32));
        assert!(matches!(run(&crew(3, &|| ()), &|| (), &|_| e_unexpected()), Err(Failed::Memory)));
        let plenty = Crew { each: 0, ..crew(3, &|| ()) };
        assert!(matches!(run(&plenty, &|| (), &|_| e_unexpected()), Err(Failed::Hresult(..))));
        assert!(matches!(run(&plenty, &|| (), &|_| Ok(())), Ok(false)));
        assert!(matches!(run(&plenty, &|| (), &|_| panic!("on purpose")), Err(Failed::NoCom(_))));
    }
}
