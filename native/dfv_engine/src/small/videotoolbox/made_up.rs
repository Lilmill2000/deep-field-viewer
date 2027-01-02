//! `videotoolbox.rs` on Windows: Apple's functions, made up around Windows' decoder. They
//! count what is held and let go, find fault with what is used after its end, and do on
//! demand what the real ones may do on a bad day.

use super::*;
use crate::small::hevc_decoder::{mac_decoder_counts, mac_decoder_fails, roads, with_session, Crew, Road};
use crate::small::{heic_strips, heif};
use std::cell::Cell;
use std::sync::mpsc::{channel, Sender};
use std::sync::OnceLock;

thread_local!(static ALONE: Cell<bool> = const { Cell::new(false) });

/// Whether pictures read on this thread are for the decoder made up here, and no other.
pub fn alone() -> bool {
    ALONE.get()
}

/// What the made-up functions do.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Bad {
    /// The function that refuses, with which status, and after how many times that went well.
    fails: Option<(&'static str, i32, usize)>,
    /// A picture is given while `decode` still runs.
    early: bool,
    /// Every picture is given twice.
    twice: bool,
    /// No picture is given until told.
    never: bool,
    /// No picture though all is well; a picture was dropped; another layout, size, or number of planes than asked for.
    none: bool,
    dropped: bool,
    layout: bool,
    size: bool,
    planes: bool,
    /// Both planes have rows of the same length.
    even: bool,
    /// There is no decoder for pictures so wide.
    wide: u32,
    /// The function that isn't back until told.
    hangs: Option<&'static str>,
}

static BAD: Mutex<(Bad, usize)> = Mutex::new((Bad { fails: None, early: false, twice: false, never: false, none: false, dropped: false, layout: false, size: false, planes: false, even: false, wide: 0, hangs: None }, 0));
static FAULTS: Mutex<Vec<String>> = Mutex::new(Vec::new());
static LIVE: AtomicUsize = AtomicUsize::new(0);
static LOCKED: AtomicUsize = AtomicUsize::new(0);
static POOLS: AtomicUsize = AtomicUsize::new(0);

fn bad() -> Bad {
    lock(&BAD).0
}

/// How many stand in the function that isn't back, and who is told when it may be.
static HANG: (Mutex<usize>, Condvar) = (Mutex::new(0), Condvar::new());

/// The function `name` begins.
fn enters(name: &str) {
    let mut n = lock(&HANG.0);
    if bad().hangs == Some(name) {
        *n += 1;
        n = HANG.1.wait_while(n, |_| bad().hangs == Some(name)).unwrap();
        *n -= 1;
    }
}

fn fault(what: impl Into<String>) {
    lock(&FAULTS).push(what.into());
}

/// The status of the function `name` this time.
fn status(name: &str) -> i32 {
    let mut bad = lock(&BAD);
    match bad.0.fails {
        Some((which, status, after)) if which == name => {
            bad.1 += 1;
            if bad.1 > after { status } else { 0 }
        }
        _ => 0,
    }
}

enum Thing {
    Number(u32),
    Form(Vec<Vec<u8>>),
    Block(Box<[u8]>),
    Sample(Ref, Ref),
    Session(Work),
    Picture { layout: u32, size: (usize, usize), planes: [Plane; 2] },
    Gone,
}

struct Plane {
    /// (Of two bytes each, as samples of 10 bits are read as such.)
    data: Vec<u16>,
    stride: usize,
    rows: usize,
}

struct Object {
    owners: AtomicUsize,
    thing: Mutex<Thing>,
}

/// Something new with one owner. (What is let go loses its contents, but stays, so that
/// whoever uses it later is found out.)
fn made(thing: Thing) -> Ref {
    LIVE.fetch_add(1, Ordering::AcqRel);
    std::ptr::from_ref::<Object>(Box::leak(Box::new(Object { owners: AtomicUsize::new(1), thing: Mutex::new(thing) }))).cast()
}

fn object(of: Ref) -> &'static Object {
    // SAFETY: made by `made`, and never freed.
    unsafe { &*of.cast::<Object>() }
}

struct Frame {
    head: Vec<u8>,
    nals: Vec<Vec<u8>>,
    layout: u32,
    id: usize,
}

/// A session's thread, what it was asked for, and the pictures in work.
struct Work {
    to: Option<Sender<Frame>>,
    form: Ref,
    layout: u32,
    busy: Arc<(Mutex<usize>, Condvar)>,
}

unsafe extern "C" fn release(of: Ref) {
    let object = object(of);
    match object.owners.fetch_sub(1, Ordering::AcqRel) {
        1 => {
            LIVE.fetch_sub(1, Ordering::AcqRel);
            let thing = std::mem::replace(&mut *lock(&object.thing), Thing::Gone);
            match thing {
                Thing::Sample(a, b) => unsafe {
                    release(a);
                    release(b);
                },
                Thing::Session(w) => {
                    if w.to.is_some() {
                        fault("a session was let go that wasn't ended");
                    }
                    unsafe { release(w.form) };
                }
                _ => {}
            }
        }
        0 => fault("let go once too often"),
        _ => {}
    }
}

unsafe extern "C" fn retain(of: Ref) -> Ref {
    if object(of).owners.fetch_add(1, Ordering::AcqRel) == 0 {
        fault("held after its end");
    }
    of
}

unsafe extern "C" fn number(_: Ref, kind: isize, at: *const c_void) -> Ref {
    if kind != INT_32 {
        fault("a number of another kind");
    }
    if status("number") != 0 { null() } else { made(Thing::Number(unsafe { *at.cast() })) }
}

unsafe extern "C" fn dictionary(_: Ref, keys: *const Ref, values: *const Ref, n: isize, a: *const c_void, b: *const c_void) -> Ref {
    if n != 1 || a != KEYS.cast() || b != VALUES.cast() || unsafe { *keys } != 77 as Ref {
        fault("a dictionary of something else");
    }
    if status("dictionary") != 0 {
        return null();
    }
    let Thing::Number(n) = *lock(&object(unsafe { *values }).thing) else { return null() };
    made(Thing::Number(n))
}

const KEYS: *const u8 = 1 as _;
const VALUES: *const u8 = 2 as _;
static PIXEL_FORMAT: usize = 77;

unsafe extern "C" fn describe(_: Ref, n: usize, at: *const *const u8, long: *const usize, header: c_int, more: Ref, to: *mut Ref) -> i32 {
    if header != 4 || !more.is_null() {
        fault("a description of another kind");
    }
    let sets: Vec<Vec<u8>> = (0..n).map(|i| unsafe { std::slice::from_raw_parts(*at.add(i), *long.add(i)) }.to_vec()).collect();
    let s = status("describe");
    if s == 0 {
        unsafe { *to = made(Thing::Form(sets)) };
    }
    s
}

unsafe extern "C" fn block(_: Ref, memory: *mut c_void, size: usize, _: Ref, _: *const c_void, from: usize, len: usize, flags: u32, to: *mut Ref) -> i32 {
    if !memory.is_null() || from != 0 || len != size || flags != MEMORY_NOW {
        fault("a block of another kind");
    }
    let s = status("block");
    if s == 0 {
        unsafe { *to = made(Thing::Block(vec![0; size].into())) };
    }
    s
}

unsafe extern "C" fn inside(block: Ref, from: usize, there: *mut usize, _: *mut usize, to: *mut *mut u8) -> i32 {
    let s = status("inside");
    if let (0, Thing::Block(b)) = (s, &mut *lock(&object(block).thing)) {
        unsafe { (*there, *to) = (b.len() - from, b.as_mut_ptr().add(from)) };
    }
    s
}

unsafe extern "C" fn sample(_: Ref, block: Ref, form: Ref, n: isize, timed: isize, _: *const c_void, sized: isize, size: *const usize, to: *mut Ref) -> i32 {
    match &*lock(&object(block).thing) {
        Thing::Block(b) if (n, timed, sized) == (1, 0, 1) && unsafe { *size } == b.len() => {}
        _ => fault("a sample of another kind"),
    }
    let s = status("sample");
    if s == 0 {
        unsafe { *to = made(Thing::Sample(retain(block), retain(form))) };
    }
    s
}

unsafe extern "C" fn create(_: Ref, form: Ref, _: Ref, asked: Ref, tell: *const Tell, to: *mut Ref) -> i32 {
    enters("create");
    let s = status("create");
    if s != 0 {
        return s;
    }
    if let Thing::Form(sets) = &*lock(&object(form).thing) {
        if sets.iter().find_map(|n| hevc::sps(n)).is_some_and(|sps| sps.width == bad().wide) {
            return NO_DECODER;
        }
    }
    let Thing::Number(layout) = *lock(&object(asked).thing) else {
        fault("no layout was asked for");
        return -12902;
    };
    let call = unsafe { (*tell).call };
    let (send, get) = channel::<Frame>();
    let busy: Arc<(Mutex<usize>, Condvar)> = Arc::default();
    let done = Arc::clone(&busy);
    std::thread::spawn(move || {
        // (Now and then two change places.)
        let mut later: Option<Frame> = None;
        let mut k = 0;
        while let Some(f) = later.take().or_else(|| get.recv().ok()) {
            k += 1;
            let f = match get.recv_timeout(Duration::from_millis(if k % 3 == 0 { 3 } else { 0 })) {
                Ok(next) if k % 3 == 0 => {
                    later = Some(f);
                    next
                }
                Ok(next) => {
                    later = Some(next);
                    f
                }
                Err(_) => f,
            };
            give(call, f);
            *lock(&done.0) -= 1;
            done.1.notify_all();
        }
    });
    unsafe { *to = made(Thing::Session(Work { to: Some(send), form: retain(form), layout, busy })) };
    0
}

static LATE: Mutex<Vec<(Told, Frame)>> = Mutex::new(Vec::new());

/// What VideoToolbox does when it has decoded a picture.
fn give(call: Told, f: Frame) {
    let bad = bad();
    if bad.never {
        lock(&LATE).push((call, f));
        return;
    }
    let time = Time { value: 0, scale: 0, flags: 0, epoch: 0 };
    let (status, image) = match by_windows(&f) {
        Ok(thing) => (0, made(thing)),
        Err(_) => (-12909, null()),
    };
    let shown = if bad.none { null() } else { image };
    for _ in 0..1 + usize::from(bad.twice) {
        unsafe { call(null_mut(), f.id as *mut c_void, status, 1 | if bad.dropped { DROPPED } else { 0 }, shown, time, time) };
    }
    if !image.is_null() {
        unsafe { release(image) };
    }
}

fn by_windows(f: &Frame) -> Result<Thing, Failed> {
    let bad = bad();
    let sps = f.nals_of_head().iter().find_map(|n| hevc::sps(n)).unwrap();
    let format = Format { chroma: 1, bits: sps.bit_depth_luma as u8 };
    let wide = usize::from(bit(format));
    if layout(format, sps.full_range) != f.layout {
        fault("the samples would have been worked over");
    }
    // As VideoToolbox: the part that the stream shows.
    let (w, h) = ((sps.width - sps.left - sps.right) as usize, (sps.height - sps.top - sps.bottom) as usize);
    let picture = Mutex::new(None);
    let crew = Crew { n: 1, apart: true, each: 1 << 20, pixels: w as u64 * h as u64, stop: &|| {}, cancel: &AtomicI32::new(0) };
    with_session(Road::Windows, &crew, &|session| {
        let nals: Vec<&[u8]> = f.nals.iter().map(Vec::as_slice).collect();
        let mut take = |_: usize, px: Coded| {
            let (Coded::Nv12(px) | Coded::P010(px)) = px else { unreachable!() };
            let plane = |from: &[u8], row: usize, rows: usize, pad: usize| {
                let stride = row + pad;
                let mut data = vec![0x5A5Au16; (stride * rows).div_ceil(2)];
                // SAFETY: bytes of it.
                let bytes = unsafe { std::slice::from_raw_parts_mut(data.as_mut_ptr().cast::<u8>(), stride * rows) };
                for (to, from) in bytes.chunks_mut(stride).zip(from.chunks(px.stride)) {
                    to[..row].copy_from_slice(&from[..row]);
                }
                Plane { data, stride, rows }
            };
            let y = plane(px.y, w.next_multiple_of(2) * wide, h, 64);
            let uv = plane(px.uv, w.next_multiple_of(2) * wide, h.div_ceil(2), if bad.even { 64 } else { 192 });
            *lock(&picture) = Some([y, uv]);
            Ok(())
        };
        // SAFETY: on the session's thread.
        unsafe {
            let mut d = session.decoder((w as u32, h as u32), format, 1)?;
            d.give(&f.head, &nals, &mut take)?;
            d.finish(&mut take)
        }
    })?;
    let planes = picture.into_inner().unwrap().ok_or(Failed::Memory)?;
    let layout = if bad.layout { u32::from_be_bytes(*b"BGRA") } else { f.layout };
    Ok(Thing::Picture { layout, size: if bad.size { (w - 2, h) } else { (w, h) }, planes })
}

impl Frame {
    fn nals_of_head(&self) -> Vec<&[u8]> {
        hevc::parameter_sets(&self.head)
    }
}

unsafe extern "C" fn decode(session: Ref, sample: Ref, flags: u32, id: *mut c_void, _: *mut u32) -> i32 {
    if flags != MAY_COME_LATER {
        fault("other flags");
    }
    enters("decode");
    let s = if STALE_ONCE.swap(false, Ordering::AcqRel) { -12903 } else { status("decode") };
    if s != 0 {
        return s;
    }
    let Thing::Sample(block, form) = *lock(&object(sample).thing) else {
        fault("no sample");
        return -12902;
    };
    let Thing::Form(ref sets) = *lock(&object(form).thing) else { return -12902 };
    let Thing::Block(ref data) = *lock(&object(block).thing) else { return -12902 };
    let head = sets.iter().flat_map(|n| [&[0, 0, 0, 1][..], n].concat()).collect();
    let (mut nals, mut rest) = (Vec::new(), &data[..]);
    while !rest.is_empty() {
        let n = u32::from_be_bytes(rest[..4].try_into().unwrap()) as usize;
        nals.push(rest[4..4 + n].to_vec());
        rest = &rest[4 + n..];
    }
    let work = lock(&object(session).thing);
    let Thing::Session(Work { to: Some(to), layout, busy, .. }) = &*work else {
        fault("a picture for a session that has ended");
        return -12903;
    };
    let frame = Frame { head, nals, layout: *layout, id: id as usize };
    if bad().early {
        give(told, frame);
    } else {
        *lock(&busy.0) += 1;
        to.send(frame).unwrap();
    }
    0
}

unsafe extern "C" fn wait(session: Ref) -> i32 {
    enters("wait");
    let busy = match &*lock(&object(session).thing) {
        Thing::Session(w) => Arc::clone(&w.busy),
        _ => {
            fault("waited for a session that is gone");
            return -12903;
        }
    };
    if !lock(&LATE).is_empty() {
        fault("waited for a decoder that doesn't answer");
        return 0;
    }
    let mut n = lock(&busy.0);
    while *n > 0 {
        n = busy.1.wait(n).unwrap();
    }
    0
}

unsafe extern "C" fn invalidate(session: Ref) {
    enters("invalidate");
    match &mut *lock(&object(session).thing) {
        Thing::Session(w) if w.to.is_some() => w.to = None,
        _ => fault("ended twice"),
    }
}

fn picture<T>(of: Ref, what: impl FnOnce(u32, (usize, usize), &[Plane; 2]) -> T) -> T {
    match &*lock(&object(of).thing) {
        Thing::Picture { layout, size, planes } => what(*layout, *size, planes),
        _ => std::process::abort(),
    }
}

unsafe extern "C" fn format_of(of: Ref) -> u32 {
    picture(of, |l, _, _| l)
}

unsafe extern "C" fn width_of(of: Ref) -> usize {
    picture(of, |_, s, _| s.0)
}

unsafe extern "C" fn height_of(of: Ref) -> usize {
    picture(of, |_, s, _| s.1)
}

unsafe extern "C" fn planes_of(_: Ref) -> usize {
    if bad().planes { 0 } else { 2 }
}

unsafe extern "C" fn rows_of(of: Ref, k: usize) -> usize {
    picture(of, |_, _, p| p[k].rows)
}

unsafe extern "C" fn stride_of(of: Ref, k: usize) -> usize {
    picture(of, |_, _, p| p[k].stride)
}

unsafe extern "C" fn plane_of(of: Ref, k: usize) -> *const u8 {
    if LOCKED.load(Ordering::Acquire) == 0 {
        fault("read while it isn't locked");
    }
    picture(of, |_, _, p| p[k].data.as_ptr().cast())
}

unsafe extern "C" fn hold(_: Ref, flags: u64) -> i32 {
    let s = status("lock");
    if s == 0 && flags == ONLY_READ {
        LOCKED.fetch_add(1, Ordering::AcqRel);
    }
    s
}

unsafe extern "C" fn unhold(_: Ref, flags: u64) -> i32 {
    if flags == ONLY_READ {
        LOCKED.fetch_sub(1, Ordering::AcqRel);
    }
    0
}

unsafe extern "C" fn push() -> *mut c_void {
    POOLS.fetch_add(1, Ordering::AcqRel);
    9 as _
}

unsafe extern "C" fn pop(_: *mut c_void) {
    POOLS.fetch_sub(1, Ordering::AcqRel);
}

pub(super) fn calls() -> Result<&'static Calls, &'static str> {
    static CALLS: OnceLock<Calls> = OnceLock::new();
    Ok(CALLS.get_or_init(|| Calls {
        release,
        retain,
        number,
        dictionary,
        of_keys: KEYS.cast(),
        of_values: VALUES.cast(),
        describe,
        block,
        inside,
        sample,
        pixel_format: (&raw const PIXEL_FORMAT).cast(),
        format_of,
        width_of,
        height_of,
        planes_of,
        rows_of,
        stride_of,
        plane_of,
        lock: hold,
        unlock: unhold,
        create,
        decode,
        wait,
        invalidate,
        push,
        pop,
    }))
}

// ---------------------------------------------------------------------------

/// One test at a time has the functions; at its end nothing may be left of what they gave.
struct Turn(#[allow(dead_code)] MutexGuard<'static, ()>);

fn turn(bad: Bad) -> Option<Turn> {
    static TURN: Mutex<()> = Mutex::new(());
    let turn = Turn(lock(&TURN));
    if roads(&[Format::PLAIN]).first() != Some(&Road::Windows) {
        println!("no decoder of Windows': skipped");
        return None;
    }
    mac_decoder_fails(0);
    set(bad);
    lock(&FAULTS).clear();
    ALONE.set(true);
    Some(turn)
}

fn set(bad: Bad) {
    *lock(&BAD) = (bad, 0);
    drop(lock(&HANG.0));
    HANG.1.notify_all();
}

impl Turn {
    /// `open`: sessions that may never be let go.
    fn over(self, open: usize) {
        ALONE.set(false);
        set(Bad::default());
        mac_decoder_fails(0);
        // (A session that still had pictures in work may be ended by a thread of its own. So is
        // the one of `look_for_a_decoder`, which isn't counted.)
        let began = Instant::now();
        let all_gone = || mac_decoder_counts().open == 0 && LIVE.load(Ordering::Acquire) <= 2 * open && POOLS.load(Ordering::Acquire) == 0;
        while !all_gone() && began.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(5));
        }
        let counts = mac_decoder_counts();
        assert_eq!(*lock(&FAULTS), Vec::<String>::new());
        assert_eq!((counts.open, counts.held, lock(&FLYING).len()), (0, 0, 0), "{counts:?}");
        // (Each has its description, for itself and for us.)
        assert_eq!(LIVE.swap(0, Ordering::AcqRel), 2 * open, "objects left");
        assert_eq!((LOCKED.load(Ordering::Acquire), POOLS.load(Ordering::Acquire)), (0, 0));
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        ALONE.set(false);
    }
}

fn file(name: &str) -> Vec<u8> {
    std::fs::read(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/heic_streams").join(name)).unwrap()
}

/// The files, and whether only `heic_any.rs` reads them.
const FILES: [(&str, bool); 5] = [("plain.heic", false), ("tiles.heic", false), ("wide.heic", false), ("deep.heic", true), ("wide_deep.heic", true)];

type Got = Result<(usize, usize, Vec<u8>), String>;

fn read(data: &[u8], workers: usize, any: bool) -> Got {
    heif::heic_own(data, workers, any).expect("this engine's to read")
}

fn by_windows_decoder(data: &[u8], any: bool) -> Got {
    let was = ALONE.replace(false);
    let got = read(data, 4, any);
    ALONE.set(was);
    got
}

#[test]
fn it_gives_the_pixels_of_windows_decoder() {
    for bad in [Bad::default(), Bad { early: true, ..Bad::default() }, Bad { twice: true, even: true, ..Bad::default() }] {
        let Some(turn) = turn(bad) else { return };
        for (name, any) in FILES {
            let data = file(name);
            let want = by_windows_decoder(&data, any).unwrap();
            let before = mac_decoder_counts();
            for workers in [1, 8] {
                assert!(read(&data, workers, any).unwrap() == want, "{name}, {workers} threads, {bad:?}");
            }
            // (The same by the reader that takes everything.)
            assert_eq!(read(&data, 2, true).is_ok(), true, "{name}");
            let after = mac_decoder_counts();
            assert!(after.pictures > before.pictures, "{name}: by another");
            println!("{name}: {} pictures, {} sessions", after.pictures - before.pictures, after.sessions - before.sessions);
        }
        turn.over(0);
    }
}

#[test]
fn a_session_is_kept_for_the_next_picture_and_the_next_rows() {
    let Some(turn) = turn(Bad::default()) else { return };
    let data = file("tiles.heic");
    let want = by_windows_decoder(&data, false).unwrap();
    let before = mac_decoder_counts().sessions;
    for step in [8, 100, 1000] {
        assert!(heic_strips::heic_rows(&data, 4, 0, step).unwrap().unwrap() == want, "{step} rows at a time");
        assert!(read(&data, 4, false).unwrap() == want);
    }
    assert_eq!(mac_decoder_counts().sessions - before, 1);
    // One that is stale by the next picture is replaced without a word.
    set(Bad { fails: Some(("decode", -12903, 0)), ..Bad::default() });
    assert!(read(&data, 1, false).is_err(), "it never takes one");
    set(Bad::default());
    assert!(read(&data, 1, false).is_ok());
    // (The next one is refused, all after it are taken.)
    let made = mac_decoder_counts().sessions;
    STALE_ONCE.store(true, Ordering::Release);
    assert!(read(&data, 1, false).unwrap() == want);
    assert_eq!(mac_decoder_counts().sessions - made, 1);
    turn.over(0);
}

static STALE_ONCE: AtomicBool = AtomicBool::new(false);

#[test]
fn every_refusal_is_an_error_and_leaves_nothing_behind() {
    let steps = ["describe", "number", "dictionary", "create", "block", "inside", "sample", "decode", "lock"];
    let all = steps.map(|s| Bad { fails: Some((s, -12910, 0)), ..Bad::default() });
    let later = ["block", "decode", "lock"].map(|s| Bad { fails: Some((s, -12909, 2)), ..Bad::default() });
    let odd = [Bad { none: true, ..Bad::default() }, Bad { dropped: true, ..Bad::default() }, Bad { layout: true, ..Bad::default() }, Bad { size: true, ..Bad::default() }, Bad { planes: true, ..Bad::default() }];
    let (tiles, deep) = (file("tiles.heic"), file("deep.heic"));
    for bad in all.into_iter().chain(later).chain(odd) {
        let Some(turn) = turn(bad) else { return };
        for (workers, data, any) in [(1, &tiles, false), (8, &tiles, false), (1, &deep, true)] {
            // (One picture is too few for those that fail later.)
            if any && bad.fails.is_some_and(|f| f.2 > 0) {
                continue;
            }
            set(bad);
            let e = read(data, workers, any).expect_err(&format!("{bad:?}"));
            assert!(e.contains("macOS' HEVC decoder"), "{bad:?}: {e}");
        }
        println!("{bad:?}: {}", read(&tiles, 1, false).err().unwrap_or_default());
        turn.over(0);
    }
}

#[test]
fn a_decoder_that_is_missing_is_not_asked_again_and_the_systems_codec_reads_on() {
    let Some(turn) = turn(Bad { fails: Some(("create", NO_DECODER, 0)), ..Bad::default() }) else { return };
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/heic_streams/tiles.heic");
    let load = || {
        let (header, plan) = heif::plan(crate::store::Header::new(&path, crate::sniff::Kind::Heif), crate::budget::Budget { ram: 1 << 33, workers: 4 }).unwrap();
        let crate::store::Plan::Whole { decode, .. } = plan else { panic!("decoded at open") };
        let mut out = vec![0; header.width as usize * header.height as usize * 3];
        decode.decode(&mut out, &AtomicI32::new(0), 4).unwrap();
        (header.how, decode.how(), out)
    };
    assert_eq!(roads(&[Format::PLAIN]), [Road::Mac]);
    let (how, by, first) = load();
    // (What was planned at open, and who it was then.)
    assert!(how == "HEIC" && by.as_ref().is_some_and(|by| by.starts_with("HEIC via ")), "{how}, {by:?}");
    // 8 bits are missing; 10 may not be.
    assert_eq!(roads(&[Format::PLAIN]), []);
    assert_eq!(roads(&[Format { chroma: 1, bits: 10 }]), [Road::Mac]);
    let (how, by, second) = load();
    assert!(how.contains(" via ") && by.is_none(), "{how}, {by:?}");
    assert!(first == second);
    // As it is again, and for a picture that it fails on alone.
    for (bad, by_system) in [(Bad::default(), false), (Bad { fails: Some(("decode", -12909, 0)), ..Bad::default() }, true), (Bad::default(), false)] {
        mac_decoder_fails(0);
        set(bad);
        let (how, by, px) = load();
        assert!(how == "HEIC" && by.is_some() == by_system && (by_system || px == by_windows_decoder(&file("tiles.heic"), false).unwrap().2), "{bad:?}: {how}, {by:?}");
        assert_eq!(roads(&[Format::PLAIN]), [Road::Mac]);
    }
    turn.over(0);
}

/// "No decoder" for one odd picture is no word about all others, whichever comes first.
#[test]
fn an_odd_picture_without_a_decoder_costs_the_others_nothing() {
    let (odd, sound) = (file("tiles.heic"), file("wide.heic"));
    let deep = file("wide_deep.heic");
    let of = |d: &[u8]| hevc::sps(hevc::parameter_sets(&hevc_head(d)).iter().find(|n| n[0] >> 1 == 33).unwrap()).unwrap().width;
    for odd_first in [true, false] {
        let Some(turn) = turn(Bad { wide: of(&odd), ..Bad::default() }) else { return };
        if !odd_first {
            assert!(read(&sound, 2, false).is_ok());
        }
        for _ in 0..3 {
            let e = read(&odd, 2, false).unwrap_err();
            assert!(e.contains("is not there for a picture like this one (error -12906)"), "{e}");
            assert_eq!(roads(&[Format::PLAIN]), [Road::Mac], "odd first: {odd_first}");
        }
        assert!(read(&sound, 2, false).unwrap() == by_windows_decoder(&sound, false).unwrap());
        assert!(read(&deep, 2, true).is_ok());
        turn.over(0);
    }
}

/// The parameter sets in the first `hvcC` of a file, each after a start code.
fn hevc_head(data: &[u8]) -> Vec<u8> {
    let at = data.windows(4).position(|w| w == b"hvcC").unwrap() + 4 + 22;
    let (mut head, mut p) = (Vec::new(), at + 1);
    for _ in 0..data[at] {
        let n = u16::from_be_bytes([data[p + 1], data[p + 2]]);
        p += 3;
        for _ in 0..n {
            let len = usize::from(u16::from_be_bytes([data[p], data[p + 1]]));
            head.extend([&[0, 0, 0, 1][..], &data[p + 2..p + 2 + len]].concat());
            p += 2 + len;
        }
    }
    head
}

#[test]
fn the_plain_pictures_asked_for_are_those_of_the_files() {
    for (known, (name, bits)) in KNOWN.iter().zip([("wide.heic", 8), ("wide_deep.heic", 10)]) {
        let head: Vec<u8> = known.iter().flat_map(|n| [&[0, 0, 0, 1][..], n].concat()).collect();
        assert_eq!(described(&head).unwrap(), known.to_vec());
        let head = hevc_head(&file(name));
        let of_file: Vec<&[u8]> = described(&head).unwrap().into_iter().filter(|n| matches!(n[0] >> 1, 32..=34)).collect();
        assert_eq!(of_file, known.to_vec(), "{name}");
        assert_eq!(hevc::sps(known[1]).map(|s| (s.chroma_format, s.bit_depth_luma)), Some((1, bits)));
    }
}

#[test]
fn a_decoder_that_never_answers_is_given_up() {
    let Some(turn) = turn(Bad { never: true, ..Bad::default() }) else { return };
    let began = Instant::now();
    let e = read(&file("tiles.heic"), 3, false).unwrap_err();
    let long = patience(128 * 96);
    assert!(e.contains("doesn't answer") && began.elapsed() < 4 * long, "{e}, {:?}", began.elapsed());
    // Nobody waits for it a second time; for 10 bits it wasn't asked yet.
    assert_eq!((roads(&[Format::PLAIN]), roads(&[Format { chroma: 1, bits: 10 }])), (vec![], vec![Road::Mac]));
    let began = Instant::now();
    assert!(read(&file("plain.heic"), 3, false).is_err() && began.elapsed() < long / 2);
    // Its pictures come when nobody waits for them.
    set(Bad::default());
    std::thread::sleep(Duration::from_millis(50));
    let late = std::mem::take(&mut *lock(&LATE));
    assert!(!late.is_empty());
    for (call, frame) in late {
        give(call, frame);
    }
    turn.over(1);
}

/// Cancelled while it waits for one that doesn't answer it stops at once; and that nothing came is found out behind
/// its back, so that the next picture needn't wait.
#[test]
fn a_cancel_is_heard_while_nothing_answers() {
    let Some(turn) = turn(Bad { never: true, ..Bad::default() }) else { return };
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/heic_streams/tiles.heic");
    let (header, plan) = heif::plan(crate::store::Header::new(&path, crate::sniff::Kind::Heif), crate::budget::Budget { ram: 1 << 33, workers: 4 }).unwrap();
    let crate::store::Plan::Whole { decode, .. } = plan else { panic!("decoded at open") };
    let (mut out, cancel) = (vec![0; header.width as usize * header.height as usize * 3], AtomicI32::new(0));
    let took = std::thread::scope(|s| {
        let asked = s.spawn(|| {
            std::thread::sleep(Duration::from_millis(300));
            cancel.store(1, Ordering::Release);
            Instant::now()
        });
        let e = decode.decode(&mut out, &cancel, 4).unwrap_err();
        assert_eq!(e.kind, crate::ErrorKind::Cancelled);
        asked.join().unwrap().elapsed()
    });
    assert!(took < patience(0) / 2, "{took:?}");
    assert_eq!(roads(&[Format::PLAIN]), [Road::Mac]);
    let began = Instant::now();
    while !roads(&[Format::PLAIN]).is_empty() {
        assert!(began.elapsed() < 4 * patience(0), "it is still asked");
        std::thread::sleep(Duration::from_millis(20));
    }
    set(Bad::default());
    for (call, frame) in std::mem::take(&mut *lock(&LATE)) {
        give(call, frame);
    }
    turn.over(1);
}

/// Not the picture, but a call itself never comes back (P6-N3h): whoever asked is told in words when its time is over, however many
/// threads the picture has, and nobody asks again. When it does come back, all goes that it had.
#[test]
fn a_call_that_never_comes_back_is_left() {
    let data = file("tiles.heic");
    for hangs in ["create", "decode", "wait", "invalidate"] {
        let Some(turn) = turn(Bad { hangs: Some(hangs), ..Bad::default() }) else { return };
        let (began, long) = (Instant::now(), patience(128 * 96));
        let got = read(&data, 4, false);
        let took = began.elapsed();
        if matches!(hangs, "create" | "decode") {
            let e = got.unwrap_err();
            assert!(e.contains("doesn't answer") && took >= patience(0) && took < 2 * long, "{hangs}: {e}, {took:?}");
            assert_eq!((roads(&[Format::PLAIN]), roads(&[Format { chroma: 1, bits: 10 }])), (vec![], vec![Road::Mac]), "{hangs}");
        } else {
            // (The picture is done; its session is kept, and ends when it is let go.)
            assert!(got.unwrap() == by_windows_decoder(&data, false).unwrap(), "{hangs}");
            let began = Instant::now();
            drop(std::mem::take(&mut *lock(&IDLE)));
            assert!(began.elapsed() >= SOON && began.elapsed() < long, "{hangs}: {:?}", began.elapsed());
            assert_eq!((*lock(&HANG.0), mac_decoder_counts().open), (1, 1), "{hangs}");
        }
        println!("{hangs}: {took:?}");
        // (A picture that hangs in `decode` is one of a session that is never let go: `stuck`.)
        set(Bad::default());
        let began = Instant::now();
        while *lock(&HANG.0) > 0 || POOLS.load(Ordering::Acquire) > 0 || !lock(&FLYING).is_empty() {
            assert!(began.elapsed() < Duration::from_secs(10), "{hangs}: it isn't back");
            std::thread::sleep(Duration::from_millis(5));
        }
        turn.over(usize::from(hangs == "decode"));
    }
}

/// A cancel is heard while a call hangs; the decoder isn't given up for it.
#[test]
fn a_cancel_is_heard_in_a_call_that_never_comes_back() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/heic_streams/tiles.heic");
    for hangs in ["create", "decode"] {
        let Some(turn) = turn(Bad { hangs: Some(hangs), ..Bad::default() }) else { return };
        let (header, plan) = heif::plan(crate::store::Header::new(&path, crate::sniff::Kind::Heif), crate::budget::Budget { ram: 1 << 33, workers: 4 }).unwrap();
        let crate::store::Plan::Whole { decode, .. } = plan else { panic!("decoded at open") };
        let (mut out, cancel) = (vec![0; header.width as usize * header.height as usize * 3], AtomicI32::new(0));
        let took = std::thread::scope(|s| {
            let asked = s.spawn(|| {
                while *lock(&HANG.0) == 0 {
                    std::thread::sleep(Duration::from_millis(2));
                }
                cancel.store(1, Ordering::Release);
                Instant::now()
            });
            assert_eq!(decode.decode(&mut out, &cancel, 4).unwrap_err().kind, crate::ErrorKind::Cancelled);
            asked.join().unwrap().elapsed()
        });
        assert!(took < patience(0) / 2, "{hangs}: {took:?}");
        assert_eq!(roads(&[Format::PLAIN]), [Road::Mac]);
        set(Bad::default());
        // (It comes back, and all that was begun ends.)
        cancel.store(0, Ordering::Release);
        assert_eq!(decode.decode(&mut out, &cancel, 4).unwrap(), None);
        assert!(out == by_windows_decoder(&file("tiles.heic"), false).unwrap().2, "{hangs}");
        turn.over(0);
    }
}

#[test]
fn a_cancel_leaves_nothing_in_work() {
    let Some(turn) = turn(Bad::default()) else { return };
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/heic_streams/tiles.heic");
    struct Stop<'a>(&'a std::sync::atomic::AtomicI32);
    impl crate::store::RowsDone for Stop<'_> {
        fn rows_done(&self, _: u32) {
            self.0.store(1, Ordering::Release);
        }
        fn again(&self) {}
    }
    let mut stopped = 0;
    for workers in [1, 1, 2, 4, 8] {
        let (header, plan) = heif::plan(crate::store::Header::new(&path, crate::sniff::Kind::Heif), crate::budget::Budget { ram: 1 << 33, workers }).unwrap();
        let crate::store::Plan::Whole { decode, .. } = plan else { panic!("decoded at open") };
        let mut out = vec![0; header.width as usize * header.height as usize * 3];
        let cancel = std::sync::atomic::AtomicI32::new(0);
        stopped += usize::from(decode.decode_marking(&mut out, &cancel, workers, &Stop(&cancel)).is_err_and(|e| e.kind == crate::ErrorKind::Cancelled));
        assert_eq!(mac_decoder_counts().held, 0);
    }
    assert!(stopped > 0, "it never stopped before the end");
    turn.over(0);
}

#[test]
fn many_pictures_at_once_and_one_after_the_other() {
    let Some(turn) = turn(Bad::default()) else { return };
    let want: Vec<_> = FILES.iter().map(|&(name, any)| (file(name), any)).map(|(d, any)| (by_windows_decoder(&d, any).unwrap(), d, any)).collect();
    std::thread::scope(|s| {
        for k in 0..4 {
            let want = &want;
            s.spawn(move || {
                ALONE.set(true);
                for i in 0..5 {
                    let (want, data, any) = &want[(i + k) % want.len()];
                    assert!(read(data, 2, *any).unwrap() == *want, "{i}");
                }
            });
        }
    });
    assert!(lock(&IDLE).len() <= KEPT);
    turn.over(0);
}

// ---------------------------------------------------------------------------

#[test]
fn a_description_is_of_all_three_parameter_sets_and_nothing_strange() {
    let set = |kind: u8| [&[0, 0, 0, 1][..], &[kind << 1, 1, 7, 7]].concat();
    let kinds = |sets: &[u8]| described(&sets.iter().flat_map(|&k| set(k)).collect::<Vec<u8>>()).map(|s| s.iter().map(|n| n[0] >> 1).collect::<Vec<u8>>());
    assert_eq!(kinds(&[32, 33, 34]), Some(vec![32, 33, 34]));
    assert_eq!(kinds(&[39, 32, 33, 34, 34, 35, 62, 40]), Some(vec![39, 32, 33, 34, 34, 40]));
    for one_less in [&[33, 34][..], &[32, 34], &[32, 33], &[]] {
        assert_eq!(kinds(one_less), None);
    }
}

#[test]
fn the_layout_is_the_streams_own() {
    let of = |bits, full| layout(Format { chroma: 1, bits }, full).to_be_bytes();
    assert_eq!([of(8, None), of(8, Some(false)), of(8, Some(true))], [*b"420v", *b"420v", *b"420f"]);
    assert_eq!([of(10, None), of(10, Some(false)), of(10, Some(true))], [*b"x420", *b"x420", *b"xf20"]);
}

#[test]
fn a_picture_s_nal_units_go_behind_their_lengths() {
    let mut to = [9; 13];
    with_lengths(&[&[1, 2, 3], &[4, 5]], &mut to);
    assert_eq!(to, [0, 0, 0, 3, 1, 2, 3, 0, 0, 0, 2, 4, 5]);
}

#[test]
fn planes_of_different_strides_get_one() {
    let y: Vec<u8> = (0..7 * 5).collect();
    let uv: Vec<u8> = (100..100 + 9 * 3).collect();
    let mut to = Vec::new();
    // 5 x 5 pixels: 3 pairs, 3 rows of them; the last row ends with its last pair.
    let px = joined(Rows(&y, 7), Rows(&uv[..9 * 2 + 6], 9), (5, 5), 1, &mut to).ok().unwrap();
    assert_eq!((px.y.len(), px.stride), (35, 7));
    for r in 0..3 {
        assert_eq!(px.uv[7 * r..][..6], uv[9 * r..][..6]);
    }
    let same = joined(Rows(&y, 7), Rows(&uv, 7), (5, 5), 1, &mut to).ok().unwrap();
    assert!(std::ptr::eq(same.uv, &uv[..]), "copied for nothing");
    let refused = |y: Rows, uv: Rows, size, wide| joined(y, uv, size, wide, &mut Vec::new()).is_err();
    assert!(refused(Rows(&y, 7), Rows(&uv[..23], 9), (5, 5), 1), "a pair too few");
    assert!(refused(Rows(&y[..32], 7), Rows(&uv, 9), (5, 5), 1), "a pixel too few");
    assert!(refused(Rows(&y, 5), Rows(&uv, 9), (5, 5), 1), "no room for the last pair");
    assert!(refused(Rows(&y, 7), Rows(&uv, 9), (5, 5), 2), "rows too short");
    assert!(refused(Rows(&[], 0), Rows(&[], 0), (5, 5), 1));
}

#[test]
fn few_large_pictures_are_in_work_and_more_small_ones() {
    let deep = Format { chroma: 1, bits: 10 };
    assert_eq!([ahead(512 * 512, Format::PLAIN), ahead(4 << 20, Format::PLAIN), ahead(4 << 20, deep), ahead(48_000_000, Format::PLAIN), ahead(0, deep), ahead(u64::MAX, deep)], [4, 4, 2, 1, 4, 1]);
    assert!(holds(512 * 512, Format::PLAIN, 8) < 24 << 20);
    assert!(holds(48_000_000, deep, 1) < 800 << 20);
    assert_eq!(takes(Format { chroma: 0, bits: 8 }) || takes(Format { chroma: 2, bits: 8 }) || takes(Format { chroma: 3, bits: 10 }) || takes(Format { chroma: 1, bits: 12 }), false);
}
