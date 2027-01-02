//! Moving pictures play (P6-V14): an animated GIF, WebP, PNG, AVIF or JPEG XL
//! starts by itself when it is shown, as fast and as often as browsers play it, and Space stops it and
//! has it go on.
//!
//! The first picture comes as any still one does. When its load has ended and it
//! has stayed for `STAYS`, a thread opens the file again (`anim`) and reads one
//! frame ahead, never more. It hands the reader itself to the window and sleeps
//! until it comes back: the frame ahead is the reader's canvas, and there is one
//! picture as the window draws it (`Tool::frame`), the one that is shown. The
//! window's side is a clock: each frame is due when the one before has had its
//! time, counted from the start of the film, so that a frame shown late doesn't
//! make the film late. A frame whose time is over before it can be shown is left
//! out, what it changed is drawn with the next one.
//!
//! Stopped, minimised, through, beside another tool or while the next picture is
//! coming there is no timer, and the thread sleeps. When the picture goes the
//! thread is told and nobody waits for it.

use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use dfv_engine::anim::{self, Frames};
use dfv_engine::{drives, Budget, Error, ErrorKind, Kind, PAGE, RAM_SHARE};

use super::slot::{Desk, News, Showing, Shown, Took, Tool};
use crate::viewer::os::{Key, Mods, Msg, Win};
use crate::viewer::render::{self, BackBuffer, Rect};
use crate::viewer::ui::access::{self, Asked, Parts};
use crate::viewer::ui::Id;
use crate::viewer::{remote, steps};

/// Beside the line about the picture, or the viewer's hint.
pub const HINT: &str = "Space pauses and plays";
const NO_MEMORY: &str = "Not enough free memory to play this animation: a still picture is shown.";

const WENT: &str = "This animation's drive or network folder went away, so it can't play on.";

/// A picture has to stay so long before its film is begun: with an arrow key
/// held the next one comes sooner.
const STAYS: Duration = Duration::from_millis(50);
/// Up to this size a file is read into memory and closed. While it is mapped,
/// Windows refuses to put it in the recycle bin or to save over it. (One there
/// is no room for is mapped all the same.) From a drive that can go away a larger one
/// is read too, if there is room: then it plays on without the drive.
const READ: u64 = 64 << 20;
/// Being late is made up for by leaving frames out only when that takes no
/// longer than this: until then the picture stands still.
const CATCH_UP: Duration = Duration::from_millis(250);
/// Later than this it goes on where it was: the PC has slept.
const FORGET: Duration = Duration::from_secs(1);

/// Whether this picture is played.
pub fn plays(picture: &Showing) -> bool {
    let h = picture.header();
    // (One held reduced has no room for a film.)
    h.moves && h.top == 0
}

/// The player of a picture just shown, if it moves. It goes with the picture.
pub fn of(picture: &Showing) -> Option<Box<dyn Tool>> {
    if !plays(picture) {
        return None;
    }
    let h = picture.header();
    let (file, kind, size) = (h.file.clone(), h.kind, (h.width, h.height));
    let open = move |over: &AtomicI32| open(&file, kind, size, READ, Budget::now(), over);
    let mut player = Player::new(size, Box::new(open));
    player.half = half(kind);
    Some(Box::new(player))
}

/// What is added before a see-through pixel on the page is divided by 255, as
/// the still picture of that kind has it: half of it, or nothing.
fn half(kind: Kind) -> u32 {
    if matches!(kind, Kind::Gif | Kind::Webp) { 0 } else { 127 }
}

type Opened = Result<Option<Box<dyn Frames>>, Error>;

/// Open the film, on its thread. One of up to `most` bytes is read into memory.
fn open(file: &Path, kind: Kind, (w, h): (u32, u32), most: u64, mut budget: Budget, over: &AtomicI32) -> Opened {
    // What is held beside the reader: the frame that is shown.
    budget.ram = budget.ram.saturating_sub(w as u64 * h as u64 * 3);
    let size = std::fs::metadata(file).map_or(0, |m| m.len());
    if size > most && !drives::may_go_away(file) {
        return anim::open(file, kind, budget);
    }
    let read = read(file, size, (budget.ram as f64 * RAM_SHARE) as u64, over).and_then(|bytes| {
        let ram = budget.ram - bytes.len() as u64;
        anim::open_bytes(bytes, kind, Budget { ram, ..budget })
    });
    match read {
        // No room for the file and the canvas: the canvas alone may have it.
        Err(e) if no_room(&e) => anim::open(file, kind, budget),
        opened => opened,
    }
}

fn no_room(e: &Error) -> bool {
    matches!(e.kind, ErrorKind::Memory | ErrorKind::TooBig)
}

/// The whole file, if that is no more than `most`.
fn read(file: &Path, size: u64, most: u64, over: &AtomicI32) -> Result<Vec<u8>, Error> {
    let mut bytes = Vec::new();
    if size > most || bytes.try_reserve_exact(size as usize).is_err() {
        return Err(Error::memory(NO_MEMORY));
    }
    bytes.resize(size as usize, 0);
    let failed = |e: std::io::Error| if dfv_engine::sys::no_memory(&e) { Error::memory(NO_MEMORY) } else { Error::damaged(e.to_string()) };
    let mut from = File::open(file).map_err(failed)?;
    let mut at = 0;
    // (In parts: a slow drive isn't read to the end for a picture that has gone.)
    while over.load(Ordering::Relaxed) == 0 {
        let end = bytes.len().min(at + (1 << 20));
        match from.read(&mut bytes[at..end]).map_err(failed)? {
            0 => break,
            n => at += n,
        }
    }
    bytes.truncate(at);
    Ok(bytes)
}

// ---------------------------------------------------------------- the two sides

/// What the window and the thread have between them.
#[derive(Default)]
struct Link {
    /// Not 0: the picture has gone; stop where you are.
    over: AtomicI32,
    post: Mutex<Post>,
    bell: Condvar,
    /// A test's reader takes no time, however busy the PC is.
    #[cfg(test)]
    quick: bool,
}

#[derive(Default)]
struct Post {
    /// For the thread: the window has what it wants of the frame.
    back: Option<Film>,
    /// For the thread, when it is over: the window's pixels.
    rgb: Vec<u8>,
    /// For the thread, after the end: play it from the start.
    again: bool,
    /// For the window.
    ready: Option<Ready>,
    /// The window has looked and found nothing: a message is to tell it.
    asked: bool,
}

enum Ready {
    Frame(Frame),
    /// It has played as often as it is to.
    Through,
    /// There is no film, or no more of it; with something to say or not.
    None(Option<&'static str>),
}

/// The reader, and how its canvas lies in the picture: with the thread while it
/// reads, with the window while a frame is ready.
struct Film {
    frames: Box<dyn Frames>,
    way: Way,
}

impl Film {
    /// Part `r` of the picture as the window draws it: RGB over `PAGE`, the size
    /// and the way up of the still picture.
    fn put(&self, r: Rect, rgb: &mut [u8]) {
        self.way.put(self.frames.canvas(), r, rgb);
    }
}

struct Frame {
    /// It is on the canvas.
    film: Film,
    /// The first one, as the window draws it: room for the others.
    rgb: Option<Vec<u8>>,
    /// Where it differs from the one before.
    changed: Rect,
    /// How long it is shown.
    lasts: Duration,
    /// How long it took to read.
    took: Duration,
}

impl Link {
    fn post(&self) -> MutexGuard<'_, Post> {
        self.post.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn is_over(&self) -> bool {
        self.over.load(Ordering::Relaxed) != 0
    }

    /// The thread has something for the window.
    fn put(&self, ready: Ready, win: Win) {
        let mut post = self.post();
        post.ready = Some(ready);
        if std::mem::take(&mut post.asked) {
            win.post(Msg::Tool);
        }
    }

    /// The thread sleeps until `what` gives something; None: it is over.
    fn wait<T>(&self, mut what: impl FnMut(&mut Post) -> Option<T>) -> Option<T> {
        let mut post = self.post();
        loop {
            if self.is_over() {
                return None;
            }
            if let Some(t) = what(&mut post) {
                return Some(t);
            }
            post = self.bell.wait(post).unwrap_or_else(|p| p.into_inner());
        }
    }
}

/// The thread, from the opening to the end.
fn film(link: &Link, win: Win, (w, h): (u32, u32), half: u32, open: impl FnOnce(&AtomicI32) -> Opened) {
    // (Of a film that is damaged the still picture has said so.)
    let why = |e: &Error| match e.kind {
        ErrorKind::Os => Some(WENT),
        _ => no_room(e).then_some(NO_MEMORY),
    };
    let frames = match open(&link.over) {
        Ok(Some(f)) => f,
        Ok(None) => return link.put(Ready::None(None), win),
        Err(e) => return link.put(Ready::None(why(&e)), win),
    };
    let info = frames.info();
    let (loops, way) = (info.loops, Way { turn: info.turn, stored: (info.width, info.height), w, h, alpha: info.alpha, half });
    let up = way.upright(anim::Rect { x: 0, y: 0, w: info.width, h: info.height });
    if (up.w as u32, up.h as u32) != (w, h) {
        // (The canvas is never smaller than the still picture; if it were, that stays.)
        return link.put(Ready::None(None), win);
    }
    let mut film = Film { frames, way };
    let (mut first, mut whole, mut plays) = (true, 0u32, 1);
    let (mut began, mut last) = (Instant::now(), Duration::MAX);
    loop {
        match film.frames.next(&link.over) {
            _ if link.is_over() => return,
            Ok(Some(f)) => {
                let mut rgb = None;
                if std::mem::take(&mut first) {
                    let mut all = Vec::new();
                    if all.try_reserve_exact(w as usize * h as usize * 3).is_err() {
                        return link.put(Ready::None(Some(NO_MEMORY)), win);
                    }
                    all.resize(w as usize * h as usize * 3, 0);
                    film.put(up, &mut all);
                    rgb = Some(all);
                }
                whole += 1;
                let (changed, lasts) = (film.way.upright(f.changed), Duration::from_millis(f.play_ms() as u64));
                // (The shorter of two: a moment without the processor says nothing.)
                let took = began.elapsed();
                #[cfg(test)]
                let took = if link.quick { Duration::ZERO } else { took };
                link.put(Ready::Frame(Frame { film, rgb, changed, lasts, took: took.min(last) }), win);
                last = took;
                let Some(back) = link.wait(|p| p.back.take()) else { return };
                (film, began) = (back, Instant::now());
            }
            Err(e) if whole == 0 => return link.put(Ready::None(why(&e)), win),
            // One frame alone is a still picture.
            _ if whole < 2 => return link.put(Ready::None(None), win),
            // (A file that breaks off plays what it has, as in browsers.)
            _ if loops == 0 || plays < loops => {
                (whole, plays) = (0, plays + 1);
                film.frames.rewind();
            }
            _ => {
                link.put(Ready::Through, win);
                if link.wait(|p| std::mem::take(&mut p.again).then_some(())).is_none() {
                    return;
                }
                (whole, plays, began) = (0, 1, Instant::now());
                film.frames.rewind();
            }
        }
    }
}

/// From the reader's canvas to the picture's pixels.
struct Way {
    turn: u8,
    stored: (u32, u32),
    w: u32,
    h: u32,
    alpha: bool,
    half: u32,
}

impl Way {
    /// A part of the canvas as it lies in the picture, turned upright; what is
    /// beyond the still picture (`Info::width`) is left away.
    #[inline(never)]
    fn upright(&self, r: anim::Rect) -> Rect {
        let (right, below) = (self.stored.0 - r.x - r.w, self.stored.1 - r.y - r.h);
        let (x, y) = match self.turn {
            2 => (right, r.y),
            3 => (right, below),
            4 => (r.x, below),
            5 => (r.y, r.x),
            6 => (below, r.x),
            7 => (below, right),
            8 => (r.y, right),
            _ => (r.x, r.y),
        };
        let (w, h) = if self.turn >= 5 { (r.h, r.w) } else { (r.w, r.h) };
        let (w, h) = (w.min(self.w.saturating_sub(x)), h.min(self.h.saturating_sub(y)));
        if w == 0 || h == 0 {
            return Rect::default();
        }
        Rect { x: x as i32, y: y as i32, w: w as i32, h: h as i32 }
    }

    /// Part `r` of the picture anew, from the canvas.
    fn put(&self, canvas: &[u8], r: Rect, rgb: &mut [u8]) {
        let (px, (sw, sh)) = (canvas.as_chunks::<4>().0, (self.stored.0 as usize, self.stored.1 as usize));
        let (x, w) = (r.x as usize, r.w as usize);
        for y in r.y as usize..(r.y + r.h) as usize {
            let to = &mut rgb[(y * self.w as usize + x) * 3..][..w * 3].as_chunks_mut::<3>().0;
            if self.turn < 2 {
                // (`alpha` says no more than that there may be some, 6.2.)
                let from = &px[y * sw + x..][..w];
                if !self.alpha || from.iter().fold(255, |a, p| a & p[3]) == 255 {
                    render::opaque(from, to);
                    continue;
                }
            }
            // Where the row's first pixel is in the canvas, and the way to the next.
            let (first, step) = match self.turn {
                2 => (y * sw + sw - 1 - x, -1),
                3 => ((sh - 1 - y) * sw + sw - 1 - x, -1),
                4 => ((sh - 1 - y) * sw + x, 1),
                5 => (x * sw + y, sw as isize),
                6 => ((sh - 1 - x) * sw + y, -(sw as isize)),
                7 => ((sh - 1 - x) * sw + sw - 1 - y, -(sw as isize)),
                8 => (x * sw + sw - 1 - y, sw as isize),
                _ => (y * sw + x, 1),
            };
            for (i, t) in to.iter_mut().enumerate() {
                *t = over_page(px[first.wrapping_add_signed(i as isize * step)], self.half);
            }
        }
    }
}

/// A pixel over the page, as the still picture's are (`half`).
#[inline(always)]
fn over_page(p: [u8; 4], half: u32) -> [u8; 3] {
    let a = p[3] as u32;
    let over = |i: usize| ((p[i] as u32 * a + PAGE[i] as u32 * (255 - a) + half) / 255) as u8;
    if a == 255 {
        [p[0], p[1], p[2]]
    } else {
        [over(0), over(1), over(2)]
    }
}

/// The smallest that holds both; an empty one holds nothing.
#[inline(never)]
fn with(a: Rect, b: Rect) -> Rect {
    if a.w == 0 || b.w == 0 {
        return if a.w == 0 { b } else { a };
    }
    let (x, y) = (a.x.min(b.x), a.y.min(b.y));
    Rect { x, y, w: (a.x + a.w).max(b.x + b.w) - x, h: (a.y + a.h).max(b.y + b.h) - y }
}

// ------------------------------------------------------------------- the player

type Open = Box<dyn FnOnce(&AtomicI32) -> Opened + Send>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    /// The picture is still loading.
    Coming,
    /// It is there; the film is begun at `Player::next`.
    Soon,
    /// The frame on the screen has its time until `Player::next`.
    Plays,
    /// On its last frame.
    Through,
    /// It doesn't move after all.
    Still,
}

pub struct Player {
    size: (u32, u32),
    half: u32,
    open: Option<Open>,
    link: Option<Arc<Link>>,
    /// The pixels of the frame taken last; empty: none was, and the picture's
    /// own are shown.
    rgb: Vec<u8>,
    stage: Stage,
    paused: bool,
    /// Another tool is open: the first picture is shown, which is what is saved.
    beside: bool,
    /// When there is something to do, while it plays; None: it rests, and has
    /// `left` of that time to go.
    next: Option<Instant>,
    left: Duration,
    /// That time is over, and the thread hasn't got the frame yet.
    late: bool,
    /// Not before this, though the time is over (Remote Desktop).
    spare: Option<Instant>,
    /// What the frames left out have changed, and since when they are.
    behind: Rect,
    since: Option<Instant>,
}

impl Player {
    fn new(size: (u32, u32), open: Open) -> Player {
        Player {
            size,
            half: 0,
            open: Some(open),
            link: None,
            rgb: Vec::new(),
            stage: Stage::Coming,
            paused: false,
            beside: false,
            next: None,
            left: Duration::ZERO,
            late: false,
            spare: None,
            behind: Rect::default(),
            since: None,
        }
    }

    /// Whether it rests or runs, after anything that can change that. The time
    /// that was left when it came to rest is left when it goes on.
    fn settle(&mut self, desk: &mut Desk) {
        if self.stage == Stage::Coming {
            let ended = desk.picture.filter(|p| p.loaded).map(|p| p.store.status());
            if ended.is_some_and(|s| s.error().is_none() && !s.cancelled()) {
                (self.stage, self.left) = (Stage::Soon, STAYS);
            }
        }
        if self.beside != desk.tool_open {
            self.beside = desk.tool_open;
            if !self.rgb.is_empty() {
                desk.redraw_frame(self.whole());
            }
        }
        let plays = matches!(self.stage, Stage::Soon | Stage::Plays);
        // (Nobody tells when the window is minimised.)
        let runs = plays && !self.paused && !self.beside && !desk.opening && desk.win.client() != (0, 0);
        match (runs, self.next) {
            // (`late`: the thread may have told it meanwhile, and nobody heard.)
            (true, None) => (self.next, self.late) = (Some(desk.now + self.left), false),
            (false, Some(t)) => (self.next, self.left) = (None, t.saturating_duration_since(desk.now)),
            _ => {}
        }
    }

    /// When the frame on the screen may go.
    fn over_at(&self) -> Option<Instant> {
        self.next.map(|t| self.spare.map_or(t, |s| t.max(s)))
    }

    fn whole(&self) -> Rect {
        Rect { x: 0, y: 0, w: self.size.0 as i32, h: self.size.1 as i32 }
    }

    /// Have the thread begin.
    fn begin(&mut self, win: Win) {
        let Some(open) = self.open.take() else { return };
        #[cfg(not(test))]
        let link = Link::default();
        #[cfg(test)]
        let link = Link { quick: tests::QUICK.get(), ..Link::default() };
        let (link, size, half) = (Arc::new(link), self.size, self.half);
        let its = link.clone();
        let thread = std::thread::Builder::new().name("dfv-film".into()).spawn(move || {
            film(&its, win, size, half, open);
            if its.is_over() {
                // (What lies there is let go here, not on the window's thread.)
                let left = std::mem::take(&mut *its.post());
                drop(left);
            }
        });
        self.stage = Stage::Still;
        if thread.is_ok() {
            steps::spawned();
            (self.stage, self.link) = (Stage::Plays, Some(link));
        }
    }

    /// The frame on the screen has had its time: the next.
    fn go_on(&mut self, desk: &mut Desk) {
        while let (Some(link), Some(from)) = (self.link.clone(), self.next) {
            let mut post = link.post();
            let Some(ready) = post.ready.take() else {
                (post.asked, self.late) = (true, true);
                return;
            };
            drop(post);
            self.late = false;
            let f = match ready {
                Ready::Frame(f) => f,
                end => {
                    let behind = std::mem::take(&mut self.behind);
                    if behind.w > 0 {
                        desk.redraw_frame(behind);
                    }
                    self.stage = Stage::Through;
                    if let Ready::None(why) = end {
                        (self.stage, self.link) = (Stage::Still, None);
                        match why {
                            Some(why) => desk.say(Some(why.into())),
                            None => desk.retell(),
                        }
                    }
                    return self.settle(desk);
                }
            };
            let first = f.rgb.is_some();
            match f.rgb {
                Some(rgb) => self.rgb = rgb,
                None => f.film.put(f.changed, &mut self.rgb),
            }
            link.post().back = Some(f.film);
            link.bell.notify_one();
            let changed = with(self.behind, f.changed);
            // (The first frame has its time from now on, however long the opening took.)
            let until = if first { desk.now } else { from } + f.lasts;
            if until <= desk.now && self.catches_up(desk.now, until, f.lasts, f.took) {
                (self.next, self.behind) = (Some(until), changed);
                continue;
            }
            // (Too late to make up for: its time begins now.)
            self.next = Some(if until <= desk.now { desk.now + f.lasts } else { until });
            (self.behind, self.since) = (Rect::default(), None);
            self.spare = desk.remote.then(|| desk.now + sent_every(changed, &desk.shown));
            if changed.w > 0 {
                desk.redraw_frame(changed);
            }
            return;
        }
    }

    /// A frame whose time was over at `until` is left out: soon one will be in
    /// time again.
    fn catches_up(&mut self, now: Instant, until: Instant, lasts: Duration, took: Duration) -> bool {
        let since = *self.since.get_or_insert(now);
        // Each one left out brings `gain`, and costs what it takes to read.
        let gain = lasts.saturating_sub(took).as_secs_f64();
        let costs = (now - until).as_secs_f64() * took.as_secs_f64();
        gain > 0.0 && now - until < FORGET && costs <= gain * CATCH_UP.as_secs_f64() && now - since < CATCH_UP
    }
}

/// How often a film may send a part of the picture over the network: as often
/// as the screen there is composed, half as often when it is a large one.
fn sent_every(part: Rect, shown: &Shown) -> Duration {
    let side = |n: i32, most: i32| (n as f64 * shown.view.zoom).min(most as f64);
    let large = side(part.w, shown.canvas.w) * side(part.h, shown.canvas.h) > 1e6;
    Duration::from_secs_f64(remote::PRESENT_MS / 1e3 * if large { 2.0 } else { 1.0 })
}

impl Tool for Player {
    fn draws(&self) -> bool {
        false
    }

    fn draw(&mut self, _: &mut BackBuffer, _: Rect, _: &Shown) {}

    fn frame(&self) -> Option<&[u8]> {
        (!self.beside && !self.rgb.is_empty()).then_some(&self.rgb)
    }

    fn still(&self) -> bool {
        self.stage == Stage::Still
    }

    fn key(&mut self, key: Key, mods: Mods, repeat: bool, desk: &mut Desk) -> Took {
        if key != Key::Char(' ') || mods.ctrl || self.beside || self.stage == Stage::Still {
            return Took::No;
        }
        if !repeat {
            if let (Stage::Through, Some(link)) = (self.stage, &self.link) {
                link.post().again = true;
                link.bell.notify_one();
                (self.stage, self.left, self.paused) = (Stage::Plays, Duration::ZERO, false);
            } else {
                self.paused = !self.paused;
            }
            self.settle(desk);
        }
        Took::Yes
    }

    /// One button, which is Space.
    fn parts(&self, parts: &mut Parts) {
        if !self.beside && self.stage != Stage::Still {
            let rests = self.paused || self.stage == Stage::Through;
            parts.add(0, access::Kind::Button, if rests { "Play" } else { "Pause" }, Rect::default()).keys = "Space".into();
        }
    }

    fn asked(&mut self, _: Id, what: Asked, desk: &mut Desk) {
        if what == Asked::Press {
            self.key(Key::Char(' '), Mods::default(), false, desk);
        }
    }

    fn news(&mut self, _: News, desk: &mut Desk) {
        self.settle(desk);
    }

    fn tick(&mut self, desk: &mut Desk) {
        self.settle(desk);
        // (A timer may come a moment early.)
        if self.over_at().is_some_and(|t| t <= desk.now + Duration::from_millis(2)) {
            if self.stage == Stage::Soon {
                self.begin(desk.win);
            }
            self.go_on(desk);
        }
    }

    fn due(&self) -> Option<Instant> {
        // (`late`: the thread's message comes instead.)
        self.over_at().filter(|_| !self.late)
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let Some(link) = self.link.take() else { return };
        let mut post = link.post();
        link.over.store(1, Ordering::Relaxed);
        // (To let go of the pixels of a large picture takes 1 ms and more.)
        post.rgb = std::mem::take(&mut self.rgb);
        drop(post);
        link.bell.notify_one();
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::cell::Cell;
    use std::path::{Path, PathBuf};

    use dfv_engine::anim::Info;
    use dfv_engine::Store;

    use super::super::slot_tests::dummy;
    use super::*;
    use crate::viewer::app_events::{key, moved, pressed, sized, timer};
    use crate::viewer::app_start::{pictures, Viewer};
    use crate::viewer::colour::Screen;
    use crate::viewer::opener::Trigger;
    use crate::viewer::os::Answer;
    use crate::viewer::view::View;
    use crate::viewer::words::VIEW_HINT;
    use crate::viewer::{App, TOOL_TIMER};

    const NONE: Mods = Mods { shift: false, ctrl: false };
    const SPACE: Key = Key::Char(' ');

    thread_local! {
        /// `Link::quick` of the films begun on this thread.
        pub static QUICK: Cell<bool> = const { Cell::new(true) };
    }

    // ------------------------------------------------------------- the films

    /// A frame of a test's GIF: where, how long (1/100 s), what becomes of it
    /// after, and its colours by their numbers; 0 is see-through.
    pub struct Part {
        at: (u16, u16, u16, u16),
        time: u16,
        after: u8,
        px: Box<dyn Fn(u32, u32) -> u8>,
    }

    pub fn part(at: (u16, u16, u16, u16), time: u16, px: impl Fn(u32, u32) -> u8 + 'static) -> Part {
        Part { at, time, after: 1, px: Box::new(px) }
    }

    /// `plays`: how often; None: the file doesn't say (once).
    pub fn gif(w: u16, h: u16, plays: Option<u16>, parts: &[Part]) -> Vec<u8> {
        let mut g = b"GIF89a".to_vec();
        g.extend([w.to_le_bytes(), h.to_le_bytes()].concat());
        g.extend([0xF7, 0, 0]);
        g.extend((0..=255u8).flat_map(|i| [i, 255 - i, i.wrapping_mul(7)]));
        if let Some(n) = plays {
            g.extend(b"\x21\xFF\x0BNETSCAPE2.0\x03\x01");
            // (It says how often again.)
            g.extend(n.saturating_sub(1).to_le_bytes());
            g.push(0);
        }
        for p in parts {
            g.extend([0x21, 0xF9, 4, p.after << 2 | 1]);
            g.extend(p.time.to_le_bytes());
            g.extend([0, 0, 0x2C]);
            let (x, y, pw, ph) = p.at;
            g.extend([x, y, pw, ph].map(u16::to_le_bytes).concat());
            g.extend([0, 8]);
            // LZW that packs nothing: the table is thrown away before its codes grow.
            let (mut bits, mut n, mut out) = (0u32, 0, Vec::new());
            let mut code = |c: u32| {
                bits |= c << n;
                n += 9;
                while n >= 8 {
                    out.push(bits as u8);
                    bits >>= 8;
                    n -= 8;
                }
            };
            for i in 0..pw as u32 * ph as u32 {
                if i % 250 == 0 {
                    code(256);
                }
                code((p.px)(i % pw as u32, i / pw as u32) as u32);
            }
            code(257);
            code(0);
            for block in out.chunks(255) {
                g.push(block.len() as u8);
                g.extend(block);
            }
            g.push(0);
        }
        g.push(0x3B);
        g
    }

    /// Frames of one colour that take what is asked.
    struct Fake {
        info: Info,
        /// The colour, and its time in ms.
        of: Vec<(u8, u32)>,
        at: usize,
        canvas: Vec<u8>,
        slow: Duration,
        /// Instead of the frame of this number.
        breaks: Option<(usize, ErrorKind)>,
        /// It doesn't come to an end of this one before the number is 1, or it
        /// is told to stop.
        gate: Option<(usize, Arc<AtomicI32>)>,
    }

    fn fake(w: u32, h: u32, loops: u32, of: &[(u8, u32)]) -> Fake {
        let info = Info { width: w, height: h, frames: None, loops, alpha: false, turn: 1, icc: None };
        Fake { info, of: of.to_vec(), at: 0, canvas: Vec::new(), slow: Duration::ZERO, breaks: None, gate: None }
    }

    impl Frames for Fake {
        fn info(&self) -> &Info {
            &self.info
        }

        fn next(&mut self, cancel: &AtomicI32) -> Result<Option<anim::Shown>, Error> {
            // (Work, not a sleep: macOS lets a thread that gives way sleep up to 130 ms longer.)
            let start = Instant::now();
            while start.elapsed() < self.slow {
                std::hint::spin_loop();
            }
            while self.gate.as_ref().is_some_and(|g| g.0 == self.at && g.1.load(Ordering::Relaxed) == 0) {
                if cancel.load(Ordering::Relaxed) != 0 {
                    return Err(Error::internal("told to stop"));
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            if let Some((_, kind)) = self.breaks.filter(|b| b.0 == self.at) {
                return Err(if kind == ErrorKind::Memory { Error::memory("no room") } else { Error::damaged("broken") });
            }
            let Some(&(c, ms)) = self.of.get(self.at) else { return Ok(None) };
            self.at += 1;
            self.canvas = [c, c, c, 255].repeat((self.info.width * self.info.height) as usize);
            let all = anim::Rect { x: 0, y: 0, w: self.info.width, h: self.info.height };
            Ok(Some(anim::Shown { ms, changed: all }))
        }

        fn canvas(&self) -> &[u8] {
            &self.canvas
        }

        fn rewind(&mut self) {
            self.at = 0;
        }
    }

    // ------------------------------------------------- what is to be seen

    /// A frame as the still picture is made: over the page, upright.
    fn plain(f: &dyn Frames, (w, h): (u32, u32), half: u32) -> Vec<u8> {
        let info = f.info();
        let mut rgb = vec![0; w as usize * h as usize * 3];
        for sy in 0..info.height {
            for sx in 0..info.width {
                let (y, x) = dfv_engine::sink::upright_at(info.turn, sy, sx, info.width, info.height);
                if x < w && y < h {
                    let p = &f.canvas()[(sy * info.width + sx) as usize * 4..][..4];
                    let a = p[3] as u32;
                    for c in 0..3 {
                        rgb[(y * w + x) as usize * 3 + c] = ((p[c] as u32 * a + 255 * (255 - a) + half) / 255) as u8;
                    }
                }
            }
        }
        rgb
    }

    /// All frames of the file, and each one's time; none after a break.
    fn frames_of(path: &Path, size: (u32, u32)) -> Vec<(Vec<u8>, u32)> {
        let kind = match path.extension().unwrap().to_str().unwrap() {
            "gif" => Kind::Gif,
            "webp" => Kind::Webp,
            "png" => Kind::Png,
            "apng" => Kind::Apng,
            "avif" => Kind::Avif,
            _ => Kind::JpegXl,
        };
        let mut f = anim::open(path, kind, Budget::now()).unwrap().unwrap();
        let mut all = Vec::new();
        while let Ok(Some(s)) = f.next(&AtomicI32::new(0)) {
            all.push((plain(&*f, size, half(kind)), s.play_ms()));
        }
        all
    }

    /// The still picture's size and pixels.
    fn still(path: &Path) -> ((u32, u32), Vec<u8>) {
        let store = Store::open(path, Budget::now()).unwrap();
        let mut frame = store.load_frame().unwrap().0;
        ((store.header().width, store.header().height), frame.rows().to_vec())
    }

    // ------------------------------------------------- the thread by itself

    /// A window's side without a window: all that comes, `plays` times over.
    fn pulled(size: (u32, u32), open: impl FnOnce(&AtomicI32) -> Opened + Send + 'static, most: usize) -> (Vec<(Vec<u8>, Rect, u32)>, Option<&'static str>) {
        pulled_as(0, size, open, most)
    }

    fn pulled_as(half: u32, size: (u32, u32), open: impl FnOnce(&AtomicI32) -> Opened + Send + 'static, most: usize) -> (Vec<(Vec<u8>, Rect, u32)>, Option<&'static str>) {
        let link = Arc::new(Link::default());
        let its = link.clone();
        let thread = std::thread::spawn(move || film(&its, Win::default(), size, half, open));
        let (mut all, mut end, mut held) = (Vec::new(), None, Vec::new());
        while all.len() < most {
            let mut post = link.post();
            match post.ready.take() {
                Some(Ready::Frame(mut f)) => {
                    match f.rgb.take() {
                        Some(rgb) => held = rgb,
                        None => f.film.put(f.changed, &mut held),
                    }
                    all.push((held.clone(), f.changed, f.lasts.as_millis() as u32));
                    post.back = Some(f.film);
                }
                Some(Ready::Through) => {
                    end = Some("through");
                    break;
                }
                Some(Ready::None(why)) => {
                    end = Some(why.unwrap_or("none"));
                    break;
                }
                None => {
                    drop(post);
                    std::thread::yield_now();
                    continue;
                }
            }
            drop(post);
            link.bell.notify_one();
        }
        link.over.store(1, Ordering::Relaxed);
        drop(link.post());
        link.bell.notify_one();
        thread.join().unwrap();
        (all, end)
    }

    fn fixture(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../target/fixtures").join(name)
    }

    /// Of every film there is: each frame is the reader's over the page and
    /// upright, whatever the two before it changed; the first is the still
    /// picture; and what is said to have changed is all that has.
    #[test]
    fn the_frames_are_the_readers() {
        let dir = std::fs::read_dir(fixture("")).expect("run dfv_engine/tests/fixtures/make.py first");
        let mut films = 0;
        for path in dir.map(|e| e.unwrap().path()) {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if !name.starts_with("moving_") {
                continue;
            }
            let Ok(store) = Store::open(&path, Budget::now()) else { continue };
            let h = store.header().clone();
            if !h.moves {
                continue;
            }
            let (size, first) = still(&path);
            let want = frames_of(&path, size);
            let file = h.file.clone();
            let (got, _) = pulled_as(half(h.kind), size, move |over| open(&file, h.kind, size, READ, Budget::now(), over), want.len().min(60) + 1);
            if want.len() < 2 {
                assert!(got.len() < 2, "{name}: one picture");
                continue;
            }
            films += 1;
            // (An APNG's still picture may be no part of the film.)
            assert!(got[0].0 == first || name == "moving_default.png", "{name}: the film begins with another picture than the still one");
            for (i, (rgb, changed, ms)) in got.iter().enumerate() {
                let (w, t) = &want[i % want.len()];
                assert!(rgb == w && ms == t, "{name}: frame {i} of {}", want.len());
                let Some(before) = i.checked_sub(1).map(|b| &got[b].0) else { continue };
                for (k, _) in rgb.iter().zip(before).enumerate().filter(|(_, (a, b))| a != b) {
                    let (x, y) = ((k / 3) as i32 % size.0 as i32, (k / 3) as i32 / size.0 as i32);
                    assert!((changed.x..changed.x + changed.w).contains(&x) && (changed.y..changed.y + changed.h).contains(&y), "{name}: frame {i} at {x}, {y}");
                }
            }
        }
        assert!(films > 50, "{films}");
    }

    /// Each way up, in parts.
    #[test]
    fn parts_are_turned_as_the_whole_is() {
        let (sw, sh) = (7u32, 5u32);
        let canvas: Vec<u8> = (0..sw * sh).flat_map(|i| [i as u8 * 3, i as u8 * 5, 200 - i as u8, if i % 4 == 0 { i as u8 * 7 } else { 255 }]).collect();
        struct One(Info, Vec<u8>);
        impl Frames for One {
            fn info(&self) -> &Info {
                &self.0
            }
            fn next(&mut self, _: &AtomicI32) -> Result<Option<anim::Shown>, Error> {
                Ok(None)
            }
            fn canvas(&self) -> &[u8] {
                &self.1
            }
            fn rewind(&mut self) {}
        }
        for turn in 1..=8u8 {
            let (w, h) = dfv_engine::sink::upright_size(turn, sw, sh);
            let of = One(Info { width: sw, height: sh, frames: None, loops: 0, alpha: true, turn, icc: None }, canvas.clone());
            let half = u32::from(turn % 2) * 127;
            let want = plain(&of, (w, h), half);
            let way = Way { turn, stored: (sw, sh), w, h, alpha: true, half };
            for (x, y, rw, rh) in [(0, 0, sw, sh), (2, 1, 3, 2), (6, 4, 1, 1), (0, 3, 7, 1), (3, 0, 1, 5)] {
                let r = way.upright(anim::Rect { x, y, w: rw, h: rh });
                let mut got = vec![9; want.len()];
                way.put(&canvas, r, &mut got);
                let mut n = 0;
                for (i, (g, w_)) in got.chunks_exact(3).zip(want.chunks_exact(3)).enumerate() {
                    let (px, py) = (i as i32 % w as i32, i as i32 / w as i32);
                    let inside = (r.x..r.x + r.w).contains(&px) && (r.y..r.y + r.h).contains(&py);
                    n += inside as u32;
                    assert_eq!(g, if inside { w_ } else { &[9; 3] }, "turn {turn}, {r:?} at {px}, {py}");
                }
                assert_eq!(n, rw * rh, "turn {turn}");
            }
        }
    }

    /// A file that breaks off, a film of one frame, one with no room.
    #[test]
    fn what_does_not_go_well() {
        let film = |set: fn(&mut Fake)| {
            let mut f = fake(4, 3, 0, &[(1, 20), (2, 20), (3, 20)]);
            set(&mut f);
            pulled((4, 3), move |_| Ok(Some(Box::new(f) as Box<dyn Frames>)), 7)
        };
        let colours = |r: &(Vec<(Vec<u8>, Rect, u32)>, Option<&str>)| r.0.iter().map(|f| f.0[0]).collect::<Vec<_>>();
        assert_eq!(colours(&film(|_| ())), [1, 2, 3, 1, 2, 3, 1]);
        assert_eq!(colours(&film(|f| f.info.loops = 2)), [1, 2, 3, 1, 2, 3]);
        assert_eq!(colours(&film(|f| f.breaks = Some((2, ErrorKind::Damaged)))), [1, 2, 1, 2, 1, 2, 1]);
        let one = film(|f| f.breaks = Some((1, ErrorKind::Damaged)));
        assert_eq!((colours(&one), one.1), (vec![1], Some("none")));
        let none = film(|f| f.breaks = Some((0, ErrorKind::Damaged)));
        assert_eq!((none.0.len(), none.1), (0, Some("none")));
        let none = film(|f| f.breaks = Some((0, ErrorKind::Memory)));
        assert_eq!((none.0.len(), none.1), (0, Some(NO_MEMORY)));
        // (What is shown then may be a still picture that is none of the frames.)
        assert!(!NO_MEMORY.contains("first"));
        for (e, says) in [(Error::too_big("no"), NO_MEMORY), (Error::damaged("no"), "none")] {
            assert_eq!(pulled((4, 3), move |_| Err(e), 1).1, Some(says));
        }
        assert_eq!(pulled((4, 3), |_| Ok(None), 1).1, Some("none"));
        // The canvas must hold the still picture.
        assert_eq!(pulled((5, 3), |_| Ok(Some(Box::new(fake(4, 3, 0, &[(1, 20), (2, 20)])))), 1).1, Some("none"));
        // A file with no room for it isn't read, one that goes away meanwhile not to its end.
        let path = std::env::temp_dir().join(format!("dfv-film-{}", std::process::id()));
        std::fs::write(&path, vec![7; 3 << 20]).unwrap();
        let read = |size, most, over| read(&path, size, most, &AtomicI32::new(over)).map(|b| b.len()).map_err(|e| e.kind);
        assert_eq!(read(3 << 20, 3 << 20, 0), Ok(3 << 20));
        assert_eq!(read(3 << 20, 1 << 20, 0), Err(ErrorKind::Memory));
        assert_eq!(read(100, 1 << 20, 0), Ok(100), "it has grown");
        assert_eq!(read(4 << 20, 4 << 20, 0), Ok(3 << 20), "it has shrunk");
        assert_eq!(read(3 << 20, 3 << 20, 1), Ok(0));
        std::fs::remove_file(&path).unwrap();
        assert_eq!(read(100, 1 << 20, 0), Err(ErrorKind::Damaged));
    }

    // ------------------------------------------------- the film in the window

    /// A viewer with a film in it, and the time in the test's hand.
    struct Show {
        v: Viewer,
        dir: PathBuf,
        start: Instant,
        ms: u64,
        size: (u32, u32),
        frames: Vec<(Vec<u8>, u32)>,
    }

    /// The film's player, if the picture has one.
    fn player(a: &App) -> Option<&Player> {
        let open = a.tools.open.iter().find(|o| o.with_picture)?;
        // SAFETY: a GIF or a WebP has no other tool that comes with it.
        Some(unsafe { &*(&*open.tool as *const dyn Tool as *const Player) })
    }

    impl Show {
        /// The film on the screen, its thread not begun: that is at 50 ms.
        fn of(test: &str, client: (i32, i32), film: &[u8]) -> Show {
            let dir = pictures(test, &[("0.tif", 30, 20, [9, 9, 9])]);
            let v = Viewer::open(Some(dir.join("0.tif")), client);
            v.until_shown("0.tif");
            let name = if film.starts_with(b"GIF") { "1.gif" } else { "1.webp" };
            let path = dir.join(name);
            std::fs::write(&path, film).unwrap();
            let start = Instant::now();
            v.app(|a| {
                a.tools.clock = Some(start);
                a.open_path(path.clone(), Trigger::Open);
            });
            v.until_shown(name);
            let size = v.app(|a| a.picture.as_ref().map(|p| (p.store.header().width, p.store.header().height))).unwrap();
            let frames = frames_of(&path, size);
            Show { v, dir, start, ms: 0, size, frames }
        }

        /// In place of the one that came with the picture.
        fn with(self, f: Fake) -> Show {
            self.opens(|_| Ok(Some(Box::new(f))));
            self
        }

        fn opens(&self, open: impl FnOnce(&AtomicI32) -> Opened + Send + 'static) {
            self.v.app(|a| {
                a.drop_picture_tools();
                a.add_tool(Box::new(Player::new(self.size, Box::new(open))), true);
            });
        }

        fn player<T>(&self, f: impl FnOnce(&Player) -> T) -> T {
            self.v.app(|a| f(player(a).expect("it plays")))
        }

        /// Until everything is handled and the thread sleeps, a frame ahead.
        fn calm(&self) {
            self.v.until("a frame ahead", |a| {
                player(a).is_none_or(|p| match (&p.link, p.stage) {
                    (Some(l), Stage::Plays) => !(p.late && p.next.is_some()) && l.post().ready.is_some(),
                    _ => true,
                })
            });
            let win = self.v.win;
            assert!(win.run(Duration::from_secs(20), || win.seen(|s| s.posted.is_empty() && s.invalid.is_empty())));
        }

        /// It is `ms` after the picture was shown: what is due then happens.
        fn at(&mut self, ms: u64) {
            self.ms = ms;
            self.calm();
            let now = self.start + Duration::from_millis(ms);
            let due = self.v.app(|a| {
                a.tools.clock = Some(now);
                a.tools.armed.is_some_and(|t| t <= now)
            });
            if due {
                timer(self.v.win, TOOL_TIMER);
            }
            self.calm();
        }

        /// The picture as it is on the screen at 100%.
        fn seen(&self) -> Vec<u8> {
            let (w, h) = (self.size.0 as usize, self.size.1 as usize);
            let c = self.v.app(|a| {
                assert_eq!(a.view.zoom, 1.0);
                a.layout.canvas
            });
            let (x, y) = (c.x as usize + (c.w as usize - w) / 2, c.y as usize + (c.h as usize - h) / 2);
            self.v.win.seen(|s| {
                let (px, n) = (s.shown.as_ref().unwrap(), s.client.0 as usize * 4);
                (y..y + h).flat_map(|y| px[y * n + x * 4..][..w * 4].chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]])).collect()
            })
        }

        /// The number of the frame on the screen.
        fn frame(&self) -> usize {
            let seen = self.seen();
            self.frames.iter().position(|f| f.0 == seen).expect("no frame of the film")
        }

        fn timer(&self) -> bool {
            self.v.win.seen(|s| s.timers.iter().any(|t| t.0 == TOOL_TIMER))
        }

        fn end(self) {
            self.v.end(self.dir);
        }
    }

    /// Five frames of 50 x 40, times of all sorts, only parts of them new.
    fn small(plays: Option<u16>) -> Vec<u8> {
        let all = |c: u8| move |x: u32, y: u32| 1 + ((x * 3 + y * 5) as u8 ^ c) % 255;
        gif(50, 40, plays, &[
            part((0, 0, 50, 40), 4, all(0)),
            part((5, 6, 11, 7), 7, all(40)),
            part((30, 20, 20, 20), 0, |x, y| if (x + y) % 3 == 0 { 0 } else { 77 }),
            part((49, 0, 1, 40), 3, all(90)),
            part((0, 38, 50, 2), 20, all(120)),
        ])
    }

    /// When frame `n` of `small` is due, the first at 50 ms.
    fn due(n: usize) -> u64 {
        let times = [40, 70, 100, 30, 200];
        50 + (n / 5) as u64 * 440 + times[..n % 5].iter().sum::<u64>()
    }

    /// The right frame at the right time, three times over and to the end, where
    /// it rests; Space has it all again.
    #[test]
    fn each_frame_at_its_time() {
        let mut s = Show::of("film_times", (300, 200), &small(Some(3)));
        assert_eq!(s.frames.iter().map(|f| f.1).collect::<Vec<_>>(), [40, 70, 100, 30, 200]);
        assert!(s.player(|p| p.link.is_none()) && s.timer(), "a moment first");
        s.at(49 - 2);
        assert!(s.player(|p| p.link.is_none()));
        for from in [0, 1400] {
            for n in 0..15 {
                // (A timer may be 2 ms early.)
                for ms in [due(n), due(n) + 9, due(n + 1) - 3] {
                    s.at(from + ms);
                    assert_eq!(s.frame(), n % 5, "{ms} ms");
                    assert!(s.timer());
                }
            }
            s.at(from + due(15));
            assert_eq!((s.frame(), s.timer(), s.player(|p| p.stage)), (4, false, Stage::Through));
            s.at(from + 1400 + 50 - 50);
            assert_eq!(s.frame(), 4);
            // (`due` counts from 50 ms on.)
            s.at(from + 1450);
            assert!(key(s.v.win, SPACE, NONE, false));
            s.calm();
        }
        s.end();
    }

    #[test]
    fn it_goes_on_for_ever() {
        let mut s = Show::of("film_loops", (300, 200), &small(Some(0)));
        for n in 0..23 {
            s.at(due(n) + 1);
            assert_eq!(s.frame(), n % 5, "{n}");
        }
        s.end();
    }

    /// A timer that comes late now and then: the next frame is in time again, and
    /// what was left out is drawn with it.
    #[test]
    fn late_is_made_up_for() {
        let mut s = Show::of("film_late", (300, 200), &small(Some(0)));
        for (n, late) in [(0, 0), (1, 35), (3, 0), (4, 80), (9, 150), (10, 0), (13, 20), (17, 0), (29, 5)] {
            s.at(due(n) + late);
            let ahead = (n..).take_while(|&k| due(k) <= due(n) + late).last().unwrap();
            assert_eq!(s.frame(), ahead % 5, "frame {n}, {late} ms late");
        }
        // After standing still for long it goes on from where it was.
        s.at(60_000);
        assert_eq!(s.frame(), 0);
        s.at(60_039);
        assert_eq!(s.frame(), 0);
        s.at(60_040);
        assert_eq!(s.frame(), 1);
        s.end();
    }

    /// Space, being minimised, another picture on its way: nothing runs, and it
    /// goes on where it was.
    #[test]
    fn it_rests_and_goes_on() {
        let mut s = Show::of("film_rests", (300, 200), &small(Some(0)));
        let win = s.v.win;
        s.at(50);
        s.at(due(2) + 30);
        assert_eq!((s.frame(), s.timer()), (2, true));
        // Paused with 70 ms to go. A key held is one press.
        assert!(key(win, SPACE, NONE, false) && key(win, SPACE, NONE, true) && key(win, SPACE, NONE, true));
        assert!(!s.timer() && s.player(|p| p.paused));
        assert!(!key(win, SPACE, Mods { ctrl: true, ..NONE }, false));
        s.at(5_000);
        assert_eq!(s.frame(), 2);
        assert!(key(win, SPACE, NONE, false));
        s.at(5_067);
        assert_eq!((s.frame(), s.timer()), (2, true));
        s.at(5_070);
        assert_eq!(s.frame(), 3);
        // Minimised: the next tick sees it and is the last.
        win.seen(|s| s.client = (0, 0));
        s.at(5_100);
        assert!(!s.timer());
        win.seen(|s| s.client = (300, 200));
        s.at(9_000);
        sized(win);
        assert!(s.timer());
        s.at(9_001);
        assert_eq!(s.frame(), 4);
        // Another picture asked for that can't be had.
        std::fs::write(s.dir.join("bad.png"), b"\x89PNG\r\n\x1a\nnot a picture").unwrap();
        s.v.app(|a| a.open_path(s.dir.join("bad.png"), Trigger::Open));
        assert!(!s.timer());
        s.v.until("the answer", |a| a.pending_path.is_none());
        assert!(s.timer());
        s.at(9_198);
        assert_eq!(s.frame(), 4);
        s.at(9_201);
        assert_eq!(s.frame(), 0);
        s.end();
    }

    /// Beside another tool the first picture is shown, which is what is saved;
    /// Space is that tool's.
    #[test]
    fn beside_another_tool() {
        let mut s = Show::of("film_beside", (300, 200), &small(Some(0)));
        let win = s.v.win;
        s.at(50);
        s.at(due(4) + 50);
        assert_eq!(s.frame(), 4);
        let (tool, heard) = dummy(|d| d.draws = false);
        let id = s.v.app(|a| a.open_tool(tool));
        s.calm();
        assert_eq!((s.frame(), s.timer()), (0, false));
        assert_eq!(s.seen(), still(&s.dir.join("1.gif")).1);
        assert!(!key(win, SPACE, NONE, false) && heard.borrow().heard.iter().any(|h| h.starts_with("Char(' ')")));
        s.at(3_000);
        assert_eq!(s.frame(), 0);
        s.v.app(|a| a.close_tool(id));
        s.calm();
        assert_eq!((s.frame(), s.timer()), (4, true));
        s.at(3_149);
        assert_eq!(s.frame(), 4);
        s.at(3_150);
        assert_eq!(s.frame(), 0);
        s.end();
    }

    /// The crop tool stays in the window once it was used: the film stands while it is
    /// open, or a file is asked about, and goes on after.
    #[test]
    fn beside_the_crop_tool() {
        let mut s = Show::of("film_crop", (900, 700), &small(Some(0)));
        let win = s.v.win;
        s.at(50);
        s.at(due(4) + 50);
        let line = |s: &Show| s.v.app(|a| a.chrome.texts.msg.clone());
        assert!(s.frame() == 4 && line(&s).contains(HINT));
        for k in 0..2 {
            assert!(key(win, Key::Char('c'), NONE, false));
            s.calm();
            assert_eq!((s.frame(), s.timer(), line(&s)), (0, false, VIEW_HINT.into()), "{k}");
            assert_eq!(s.v.app(|a| a.buf.as_ref().unwrap().copy_rect(a.layout.canvas)), {
                s.v.app(|a| a.redraw());
                s.v.app(|a| a.buf.as_ref().unwrap().copy_rect(a.layout.canvas))
            });
            assert!(key(win, Key::Char('c'), NONE, false));
            s.calm();
            assert!(s.frame() == 4 && s.timer() && line(&s).contains(HINT), "{k}");
        }
        // "Save as", given up at the question, and saved: it plays on after.
        for name in [None, Some("x.png")] {
            let answer = name.map(|n| Answer::File { path: s.dir.join(n), filter: 0 });
            win.seen(|w| (w.asked.clear(), w.answers.extend(answer)));
            assert!(key(win, Key::Char('s'), Mods { shift: false, ctrl: true }, false));
            assert_eq!((s.v.app(|a| a.tools.beside), s.player(|p| p.beside)), (true, true));
            s.v.until("its end", |a| !a.tools.beside);
            s.calm();
            assert_eq!((s.frame(), s.timer(), win.seen(|w| w.asked.len())), (4, true, 1));
            assert!(name.is_none_or(|n| std::fs::remove_file(s.dir.join(n)).is_ok()));
        }
        assert!(key(win, SPACE, NONE, false));
        s.end();
    }

    /// Only what changed is drawn and presented, at every zoom, and nothing old
    /// is left: the canvas is as one drawn anew, and so is the screen.
    #[test]
    fn only_the_changed_part_is_drawn() {
        let px = |c: u8| move |x: u32, y: u32| 1 + (((x * 7) ^ (y * 5)) as u8).wrapping_add(c) % 255;
        let film = gif(403, 301, Some(0), &[
            part((0, 0, 403, 301), 4, px(0)),
            part((100, 50, 33, 21), 4, px(99)),
            part((0, 0, 1, 1), 4, px(7)),
            part((390, 280, 13, 21), 4, |x, y| if (x ^ y) & 1 == 0 { 0 } else { 200 }),
            Part { after: 3, ..part((201, 150, 60, 3), 4, px(50)) },
            Part { after: 2, ..part((7, 9, 80, 80), 4, px(150)) },
        ]);
        let mut s = Show::of("film_parts", (420, 330), &film);
        let win = s.v.win;
        let screen = screen();
        let mut n = 0;
        s.at(50);
        let mut views = vec![None];
        views.extend([0.11, 0.3, 0.5, 0.66, 0.97, 1.0, 1.4, 2.0, 2.9, 3.0, 5.5, 40.0].map(Some));
        for zoom in views {
            for (cx, cy) in [(201.5, 150.5), (110.3, 63.7), (402.0, 300.0)] {
                s.v.app(|a| {
                    a.change_view(|v, g| match zoom {
                        Some(z) => *v = View { zoom: z, cx, cy, fitted: false },
                        None => *v = View::fitted(g),
                    });
                    a.colour_override = (n % 2 == 1).then(|| Some(screen.clone()));
                    a.redraw();
                });
                win.update();
                s.calm();
                for _ in 0..3 {
                    n += 1;
                    // (Not painted yet: what is to be is written down.)
                    let now = s.start + Duration::from_millis(50 + n * 40);
                    let (parts, kept) = s.v.app(|a| {
                        a.tools.clock = Some(now);
                        a.tools_tick(true);
                        (win.seen(|s| s.invalid.clone()), a.buf.as_ref().unwrap().copy_rect(a.layout.canvas))
                    });
                    win.update();
                    let shown = win.seen(|s| s.shown.clone());
                    let (anew, c, z) = s.v.app(|a| {
                        a.redraw();
                        (a.buf.as_ref().unwrap().copy_rect(a.layout.canvas), a.layout.canvas, a.view.zoom)
                    });
                    assert!(kept == anew, "frame {n} at {zoom:?} around {cx}, {cy}");
                    win.update();
                    assert!(shown == win.seen(|s| s.shown.clone()), "frame {n} at {zoom:?} around {cx}, {cy}: the screen");
                    if n % 6 == 1 {
                        // Frame 1 is 33 x 21: with three pixels around it for the scaler, and one of the screen's.
                        let area: i32 = parts.iter().map(|r| r.map_or(i32::MAX, |r| r.w * r.h)).sum();
                        let side = |n: f64| n * z + if z > 1.0 { 6.0 } else { 2.0 } * z.max(1.0) + 4.0 + 2.0;
                        let most = (side(33.0) * side(21.0)).min((c.w * c.h) as f64);
                        assert!(area as f64 <= most, "{area} px presented, not {most}, at {zoom:?}");
                    }
                    s.calm();
                }
            }
        }
        // In full screen.
        assert!(key(win, Key::F11, NONE, false));
        n += 1;
        s.at(50 + n * 40);
        let a = win.seen(|s| s.shown.clone());
        s.v.app(|a| a.redraw());
        win.update();
        assert!(a.is_some() && a == win.seen(|s| s.shown.clone()));
        s.end();
    }

    /// The switch for smoothing holds for all frames: with it off each frame's own colours
    /// are there as squares, and nothing else.
    #[test]
    fn squares_in_every_frame() {
        let mut s = Show::of("film_squares", (420, 330), &small(Some(0)));
        let win = s.v.win;
        s.v.app(|a| a.change_view(|v, _| *v = View { zoom: 6.0, cx: 25.0, cy: 20.0, fitted: false }));
        s.at(50);
        let squares = |s: &Show, n: usize| {
            s.v.app(|a| {
                let c = a.layout.canvas;
                let (px, (x0, y0)) = (a.buf.as_ref().unwrap().copy_rect(c), (c.w / 2 - 150, c.h / 2 - 120));
                (0..240).flat_map(|y| (0..300).map(move |x| (x, y))).all(|(x, y)| {
                    let at = (((y0 + y) * c.w + x0 + x) * 4) as usize;
                    let of = ((y / 6 * 50 + x / 6) * 3) as usize;
                    px[at..at + 3].iter().rev().eq(&s.frames[n].0[of..of + 3])
                })
            })
        };
        assert!(!squares(&s, 0) && key(win, Key::Char('s'), NONE, false));
        for n in 0..8 {
            s.at(due(n) + 1);
            assert!(squares(&s, n % 5), "frame {n}");
        }
        assert!(key(win, Key::Char('s'), NONE, false));
        s.calm();
        assert!((0..5).all(|n| !squares(&s, n)));
        s.end();
    }

    /// What takes a picture's colours to the screen: a real profile's.
    fn screen() -> Arc<Screen> {
        let store = Store::open(&fixture("webp_icc.webp"), Budget::now()).expect("run make.py first");
        Screen::for_header(store.header()).unwrap().expect("it has a profile of its own")
    }

    /// At 100% each pixel is the frame's, through the picture's colour profile.
    #[test]
    fn the_colours_are_the_screens() {
        let mut s = Show::of("film_colours", (300, 200), &small(Some(0)));
        let screen = screen();
        s.v.app(|a| a.colour_override = Some(Some(screen.clone())));
        s.at(50);
        for n in 1..7 {
            s.at(due(n));
            let own = &s.frames[n % 5].0;
            let want: Vec<u8> = own.chunks_exact(3).flat_map(|p| screen.pixel([p[0], p[1], p[2]])).collect();
            assert!(s.seen() == want && want != *own, "{n}");
        }
        s.end();
    }

    /// The label tells the colour of the frame on the screen, also when the
    /// pointer lies still; and a film goes on while the picture is dragged, when
    /// the system has no time for timers.
    #[test]
    fn with_the_pointer() {
        let all = |c: u8| move |_: u32, _: u32| c;
        let film = gif(50, 40, Some(0), &[part((0, 0, 50, 40), 4, all(10)), part((0, 0, 50, 40), 4, all(20)), part((0, 0, 3, 3), 4, all(30))]);
        let mut s = Show::of("film_pointer", (300, 200), &film);
        let win = s.v.win;
        let c = s.v.app(|a| a.layout.canvas);
        let (x, y) = (c.x + c.w / 2, c.y + c.h / 2);
        let label = |s: &Show| s.v.app(|a| a.chrome.texts.pixel.clone());
        s.at(50);
        moved(win, x, y, false, NONE);
        assert!(label(&s).contains("10"), "{}", label(&s));
        s.at(90);
        assert!(label(&s).contains("20") && label(&s).contains("235"), "{}", label(&s));
        // (Frame 2 leaves that pixel as it was: not looked at again.)
        let before = s.v.app(|a| a.hovers);
        s.at(130);
        assert_eq!(before, s.v.app(|a| a.hovers));
        pressed(win, x, y, true, NONE);
        s.calm();
        s.v.app(|a| a.tools.clock = Some(s.start + Duration::from_millis(170)));
        moved(win, x + 1, y, true, NONE);
        assert_eq!(s.player(|p| p.rgb[0]), 30, "not at once: the timer has its chance");
        s.v.app(|a| a.tools.clock = Some(s.start + Duration::from_millis(188)));
        moved(win, x + 2, y, true, NONE);
        assert_eq!(s.player(|p| p.rgb[0]), 10);
        s.end();
    }

    /// The line says how it is stopped, the file's own line before it.
    #[test]
    fn the_line() {
        let s = Show::of("film_line", (300, 200), &small(None));
        let line = s.v.app(|a| a.chrome.texts.msg.clone());
        assert!(line.starts_with("Loaded 50 \u{d7} 40 px") && line.ends_with(HINT), "{line}");
        s.end();
    }

    /// A screen reader has a button for Space.
    #[test]
    fn a_reader_pauses_it() {
        let mut s = Show::of("film_read", (300, 200), &small(Some(0)));
        s.at(60);
        let button = || {
            let p = crate::viewer::app_events::parts().unwrap();
            crate::viewer::ui::access::tests::check(&p, "a film");
            let b = p.list.iter().find(|p| p.key.of != 0).expect("a button").clone();
            assert_eq!((b.kind, &b.keys[..], b.place), (access::Kind::Button, "Space", s.v.app(|a| a.layout.canvas)));
            (b.name, b.key)
        };
        for (says, paused) in [("Pause", true), ("Play", false), ("Pause", true)] {
            let (name, key) = button();
            assert_eq!(name, says);
            crate::viewer::app_events::asked(s.v.win, key, Asked::Press);
            assert_eq!(s.player(|p| p.paused), paused);
        }
        s.end();
    }

    /// A still picture of the same kinds: no tool, no timer, no thread; nor for a
    /// film that is left before it has stayed for a moment.
    #[test]
    fn a_still_picture_starts_nothing() {
        let one = gif(50, 40, Some(0), &[part((0, 0, 50, 40), 4, |_, _| 5)]);
        let webp = std::fs::read(fixture("webp_lossy_alpha.webp")).expect("run make.py first");
        for film in [one, webp] {
            let dir = pictures("film_none", &[]);
            let path = dir.join(if film[0] == b'G' { "1.gif" } else { "1.webp" });
            std::fs::write(&path, &film).unwrap();
            let v = Viewer::open(Some(path.clone()), (300, 200));
            v.until_shown(&path.file_name().unwrap().to_string_lossy());
            assert!(v.app(|a| !a.tools.any() && a.tools.armed.is_none() && !a.chrome.texts.msg.contains(HINT)));
            assert!(v.win.seen(|s| s.timers.iter().all(|t| t.0 != TOOL_TIMER)));
            v.end(dir);
        }
        let s = Show::of("film_left", (300, 200), &small(Some(0)));
        std::fs::write(s.dir.join("2.gif"), small(Some(0))).unwrap();
        s.v.app(|a| a.tools.clock = Some(s.start + Duration::from_millis(30)));
        for (name, films) in [("2.gif", 1), ("0.tif", 0)] {
            s.v.app(|a| a.open_path(s.dir.join(name), Trigger::Open));
            assert!(!s.timer(), "from the moment it is asked for");
            s.v.until_shown(name);
            assert_eq!(s.v.app(|a| a.tools.open.len()), films);
            assert_eq!(s.timer(), films == 1);
            assert!(s.v.app(|a| player(a).is_none_or(|p| p.link.is_none())));
        }
        s.end();
    }

    /// The thread is told, not waited for, and lets everything go by itself.
    #[test]
    fn leaving_it_waits_for_nothing() {
        crate::tries::within("left", Duration::from_millis(5), 1, || Some(leaving_it()));
    }

    /// How long that took.
    fn leaving_it() -> Duration {
        let mut s = Show::of("film_leave", (300, 200), &small(Some(0)));
        let mut f = fake(50, 40, 0, &[(1, 40), (2, 40), (3, 40)]);
        f.gate = Some((2, Arc::default()));
        s = s.with(f);
        s.at(0);
        s.v.app(|a| a.tools.clock = Some(s.start + Duration::from_millis(50)));
        timer(s.v.win, TOOL_TIMER);
        s.v.until("the first frame", |a| player(a).is_some_and(|p| !p.rgb.is_empty()));
        s.v.app(|a| a.tools.clock = Some(s.start + Duration::from_millis(95)));
        s.v.until("the second", |a| player(a).is_some_and(|p| p.rgb.first() == Some(&2)));
        // It is at the third now, and never done with it.
        let link = Arc::downgrade(&s.player(|p| p.link.clone()).unwrap());
        let t = Instant::now();
        s.v.app(|a| a.drop_picture_tools());
        let took = t.elapsed();
        let end = Instant::now() + Duration::from_secs(10);
        while link.strong_count() > 0 {
            assert!(Instant::now() < end, "the thread lives on");
            std::thread::sleep(Duration::from_millis(1));
        }
        s.end();
        took
    }

    /// The file is the user's while its film plays: overwritten, renamed,
    /// deleted. (Its picture was read long ago.)
    #[test]
    fn the_file_is_free() {
        let mut s = Show::of("film_file", (300, 200), &small(Some(0)));
        s.at(50);
        s.at(due(1));
        let (path, other) = (s.dir.join("1.gif"), s.dir.join("other.gif"));
        std::fs::write(&path, b"short").expect("overwritten");
        std::fs::rename(&path, &other).expect("renamed");
        std::fs::remove_file(&other).expect("deleted");
        assert!(!other.exists());
        for n in 2..12 {
            s.at(due(n));
            assert_eq!(s.frame(), n % 5);
        }
        s.end();
    }

    /// No room: the first picture stays, and the line says why.
    #[test]
    fn no_memory_for_it() {
        let mut s = Show::of("film_room", (300, 200), &small(Some(0)));
        s.opens(|_| Err(Error::too_big("canvas")));
        s.at(0);
        for ms in [50, 60, 500] {
            s.at(ms);
        }
        assert_eq!((s.frame(), s.timer()), (0, false));
        assert_eq!(s.v.app(|a| a.chrome.texts.msg.clone()), NO_MEMORY);
        assert!(s.v.win.seen(|s| s.asked.is_empty()) && !key(s.v.win, SPACE, NONE, false));
        // Nor does the line speak of Space again when a tool with a hint of its own is closed.
        let (tool, _) = dummy(|d| d.hint = Some("Drag".into()));
        let id = s.v.app(|a| a.open_tool(tool));
        s.v.app(|a| a.close_tool(id));
        assert_eq!(s.v.app(|a| a.chrome.texts.msg.clone()), VIEW_HINT);
        s.end();
    }

    /// A film of up to `READ` is read into memory and its file is free. One that
    /// is larger, or that finds no room there, is mapped, and Windows keeps the
    /// file; on a drive that can go away it is only when there is no room.
    #[test]
    fn where_the_file_is_kept() {
        drives::pretend();
        let (w, h) = (100, 80);
        let film = gif(w, h, Some(0), &(0..7u8).map(|c| part((0, 0, w, h), 4, move |x, y| 1 + (x * y) as u8 % 200 + c)).collect::<Vec<_>>());
        // Free for the file, but with that in it not for the canvas; for the canvas (and a frame's numbers) alone.
        let (size, canvas) = (film.len() as u64, 100 * 80 * 5 + 6_000);
        let of = |n: u64| 100 * 80 * 3 + (n as f64 / RAM_SHARE) as u64 + 100;
        let (plenty, tight, little) = (1 << 30, of(size), of(canvas));
        assert!(canvas < size && (of(size) - of(0)) - size < canvas, "{size}");
        let mut s = Show::of("film_kept", (300, 260), &film);
        let (disk, stick) = (s.dir.join("1.gif"), s.dir.join("stick").join("1.gif"));
        std::fs::create_dir(stick.parent().unwrap()).unwrap();
        for (large, path, ram, want) in [
            (false, &disk, plenty, "read"),
            (true, &disk, plenty, "mapped"),
            (false, &disk, tight, "mapped"),
            (false, &disk, little, "mapped"),
            (true, &disk, little, "mapped"),
            (false, &disk, 6_000, "none"),
            (true, &disk, 6_000, "none"),
            (false, &stick, plenty, "read"),
            (true, &stick, plenty, "read"),
            (false, &stick, tight, "mapped"),
            (true, &stick, little, "mapped"),
            (true, &stick, 6_000, "none"),
        ] {
            let what = format!("large {large}, {}, {ram} bytes free", path.display());
            std::fs::write(path, &film).unwrap();
            let (file, most) = (path.clone(), if large { size - 1 } else { size });
            s.opens(move |over| open(&file, Kind::Gif, (100, 80), most, Budget { ram, workers: 1 }, over));
            for n in 0..3 {
                s.at(s.ms + if n == 0 { 50 } else { 40 });
                assert_eq!(s.frame(), if want == "none" { 0 } else { n }, "{what}");
            }
            assert_eq!(s.player(|p| p.stage), if want == "none" { Stage::Still } else { Stage::Plays }, "{what}");
            assert_eq!(s.v.app(|a| a.chrome.texts.msg == NO_MEMORY), want == "none", "{what}");
            // (Shorter than it is: that is what Windows refuses.)
            let over = std::fs::write(path, b"short");
            assert_eq!(over.is_err(), cfg!(windows) && want == "mapped", "{what}: {over:?}");
            s.v.app(|a| {
                a.drop_picture_tools();
                a.settle(String::new());
                a.redraw();
            });
            s.v.until("the file let go", |_| std::fs::write(path, b"short").is_ok());
        }
        s.end();
    }

    /// The drive goes under a film that is mapped: it stands still on a frame it had, the
    /// line says why, and the viewer goes on.
    #[cfg(windows)]
    #[test]
    fn a_film_whose_drive_goes() {
        drives::pretend();
        let (w, h) = (200, 160);
        let film = gif(w, h, Some(0), &(0..8u8).map(|c| part((0, 0, w, h), 4, move |x, y| (x * 7 ^ y * (c as u32 + 3)) as u8 % 200 + c)).collect::<Vec<_>>());
        let half = film.len() as u64 / 8192 * 4096;
        /// A film that gives two frames, and from then on none.
        struct Goes(Box<dyn Frames>, usize);
        impl Frames for Goes {
            fn info(&self) -> &anim::Info {
                self.0.info()
            }
            fn next(&mut self, cancel: &AtomicI32) -> Result<Option<anim::Shown>, Error> {
                self.1 += 1;
                if self.1 > 2 { Err(Error::new(ErrorKind::Os, "its drive")) } else { self.0.next(cancel) }
            }
            fn canvas(&self) -> &[u8] {
                self.0.canvas()
            }
            fn rewind(&mut self) {
                self.0.rewind();
            }
        }
        let mut s = Show::of("film_lost", (300, 260), &film);
        let lost = s.dir.join(format!("lost{half}")).join("1.gif");
        std::fs::create_dir(lost.parent().unwrap()).unwrap();
        std::fs::write(&lost, &film).unwrap();
        let budget = Budget { ram: 1 << 30, workers: 1 };
        let bytes = film.clone();
        // (A GIF is looked through at its opening: there it is found at once.)
        for shows in [false, true] {
            let (lost, bytes) = (lost.clone(), bytes.clone());
            s.opens(move |over| match shows {
                false => open(&lost, Kind::Gif, (200, 160), 1, budget, over),
                true => Ok(anim::open_bytes(bytes, Kind::Gif, budget)?.map(|f| Box::new(Goes(f, 0)) as Box<dyn Frames>)),
            });
            for n in 0..12 {
                s.at(s.ms + if n == 0 { 50 } else { 40 });
            }
            assert_eq!((s.player(|p| p.stage), s.timer()), (Stage::Still, false));
            assert_eq!(s.player(|p| !p.rgb.is_empty()), shows, "the frames it had stay");
            assert_eq!(s.v.app(|a| a.chrome.texts.msg.clone()), WENT);
        }
        s.end();
    }

    /// A film that breaks off in its second frame is a still picture: the line
    /// no longer says how to stop it.
    #[test]
    fn a_film_of_one_whole_frame() {
        let film = std::fs::read(fixture("moving_bad_code.gif")).expect("run make.py first");
        let mut s = Show::of("film_one", (300, 200), &film);
        let line = |s: &Show| s.v.app(|a| a.chrome.texts.msg.clone());
        assert!(line(&s).ends_with(HINT));
        s.at(50);
        s.at(60);
        s.at(200);
        assert_eq!((s.player(|p| p.stage), s.timer()), (Stage::Still, false));
        assert!(line(&s).starts_with("Loaded 61 \u{d7} 45 px") && !line(&s).contains(HINT), "{}", line(&s));
        assert!(!key(s.v.win, SPACE, NONE, false));
        s.end();
    }

    /// Over Remote Desktop no more often than its screen is composed, and still
    /// in time.
    #[test]
    fn over_the_network() {
        let s = Show::of("film_remote", (300, 200), &small(Some(0)));
        s.v.app(|a| a.remote.on = true);
        let mut s = s.with(fake(50, 40, 0, &(1..=100).map(|c| (c, 20)).collect::<Vec<_>>()));
        s.at(0);
        let (mut last, mut shown) = (0, Vec::new());
        for ms in (50..1050).step_by(5) {
            s.at(ms);
            let c = s.player(|p| p.rgb.first().copied().unwrap_or(0)) as u64;
            if c != last {
                last = c;
                shown.push(ms);
                assert!((ms - 50) / 20 + 1 == c, "frame {c} at {ms} ms");
            }
        }
        assert!(shown.windows(2).all(|w| w[1] - w[0] >= 33) && shown.len() > 20, "{shown:?}");
        let (canvas, part) = (Rect { x: 0, y: 0, w: 1900, h: 1000 }, |w, h| Rect { x: 0, y: 0, w, h });
        let of = |zoom, w, h| sent_every(part(w, h), &Shown { canvas, view: View { zoom, ..View::default() }, ..Shown::default() }).as_millis();
        assert_eq!([of(1.0, 1200, 800), of(1.0, 1300, 800), of(2.0, 700, 500), of(0.1, 5000, 3000), of(9.0, 100, 100)], [33, 66, 66, 33, 33]);
        s.end();
    }

    /// One frame takes the reader long: the picture stands still meanwhile, no
    /// timer runs, and then the film is where it would have been.
    #[test]
    fn a_frame_that_takes_long() {
        let s = Show::of("film_long", (300, 200), &small(Some(0)));
        let mut f = fake(50, 40, 0, &(1..=100).map(|c| (c, 20)).collect::<Vec<_>>());
        let gate = Arc::new(AtomicI32::new(0));
        f.gate = Some((5, gate.clone()));
        let mut s = s.with(f);
        s.at(0);
        for (ms, c) in [(50, 1), (70, 2), (90, 3), (110, 4)] {
            s.at(ms);
            assert_eq!(s.player(|p| p.rgb[0]), c);
        }
        let tick = |s: &Show, ms: u64| {
            s.v.app(|a| a.tools.clock = Some(s.start + Duration::from_millis(ms)));
            timer(s.v.win, TOOL_TIMER);
        };
        s.v.app(|a| a.tools.clock = Some(s.start + Duration::from_millis(130)));
        s.v.until("the last one before it", |a| player(a).is_some_and(|p| p.link.as_ref().unwrap().post().ready.is_some()) || {
            a.tools_tick(true);
            false
        });
        tick(&s, 130);
        assert_eq!(s.player(|p| p.rgb[0]), 5);
        tick(&s, 150);
        assert!(!s.timer() && s.player(|p| (p.late, p.rgb[0])) == (true, 5));
        s.v.app(|a| a.tools.clock = Some(s.start + Duration::from_millis(275)));
        gate.store(1, Ordering::Relaxed);
        // (The thread's own message brings it.)
        s.v.until("in time again", |a| player(a).is_some_and(|p| p.rgb[0] > 5 && !p.late));
        assert_eq!(s.player(|p| p.rgb[0]), 12);
        s.at(290);
        assert_eq!(s.player(|p| p.rgb[0]), 13);
        s.end();
    }

    /// When the reading can't keep up the film is slower, evenly: every frame is
    /// shown, none waits behind another, and the window has time for input.
    #[test]
    fn a_slow_reader() {
        crate::tries::tried("a frame every 40 ms", 2, || {
            let gaps = a_slow_readers_gaps();
            if gaps.len() > 7 && gaps[gaps.len() / 2] < 70 { Ok(()) } else { Err(format!("{gaps:?} ms")) }
        });
    }

    /// The times between its frames in 1.5 s, in ms, the shortest first.
    fn a_slow_readers_gaps() -> Vec<u128> {
        let s = Show::of("film_slow", (300, 200), &small(Some(0)));
        let mut f = fake(50, 40, 0, &(1..=200).map(|c| (c, 20)).collect::<Vec<_>>());
        f.slow = Duration::from_millis(40);
        QUICK.set(false);
        let s = s.with(f);
        s.v.app(|a| {
            a.tools.clock = None;
            a.tools_tick(false);
        });
        let (mut seen, mut at) = (Vec::new(), Vec::new());
        let end = Instant::now() + Duration::from_millis(1500);
        s.v.win.run(Duration::from_secs(3), || {
            let c = with_player(|p| p.rgb.first().copied()).flatten();
            if let Some(c) = c.filter(|c| seen.last() != Some(c)) {
                seen.push(c);
                at.push(Instant::now());
            }
            Instant::now() > end
        });
        assert!(seen.windows(2).all(|w| w[1] == w[0] + 1), "{seen:?}");
        let mut gaps: Vec<u128> = at.windows(2).map(|w| (w[1] - w[0]).as_millis()).collect();
        gaps.sort();
        s.end();
        gaps
    }

    /// What a film takes of the processor, without what Windows does to present
    /// it. Whoever starts this program looks at its processor time when it says
    /// "go" and "stop". DFV_FILM the file, DFV_CLIENT the client area,
    /// DFV_ZOOM a zoom instead of the fitted view, DFV_REST how it rests.
    #[test]
    #[ignore = "a measurement"]
    fn by_the_clock() {
        let var = |name: &str| std::env::var(name).unwrap_or_default();
        let Some((w, h)) = var("DFV_CLIENT").split_once('x').map(|(w, h)| (w.parse().unwrap(), h.parse().unwrap())) else { return };
        QUICK.set(false);
        let v = Viewer::open(Some(PathBuf::from(var("DFV_FILM"))), (w, h));
        v.until("the picture", |a| a.loaded.is_some() && a.complete && a.after_first_done);
        v.win.seen(|s| s.blind = true);
        let play = |ms: u64| v.win.run(Duration::from_millis(ms), || false);
        if let Ok(zoom) = var("DFV_ZOOM").parse::<f64>() {
            v.app(|a| a.change_view(|v, g| v.set_zoom(zoom, None, g)));
        }
        play(1000);
        let rest = var("DFV_REST");
        match &rest[..] {
            "paused" => assert!(key(v.win, SPACE, NONE, false)),
            "hidden" => v.win.seen(|s| s.client = (0, 0)),
            _ => {}
        }
        play(300);
        let paints = v.win.seen(|s| s.paints);
        println!("go");
        if rest.is_empty() {
            play(5000);
        } else {
            // (Windows calls when there is something; this window's loop looks.)
            let timers = v.win.seen(|s| (s.timers.len(), s.posted.len()));
            std::thread::sleep(Duration::from_secs(5));
            assert_eq!((timers, v.win.seen(|s| s.posted.len())), ((0, 0), 0));
        }
        println!("stop");
        let zoom = v.app(|a| a.view.zoom);
        println!("{} paints at {zoom:.3}", v.win.seen(|s| s.paints) - paints);
        std::thread::sleep(Duration::from_millis(300));
    }

    fn with_player<T>(f: impl FnOnce(&Player) -> T) -> Option<T> {
        crate::viewer::with_app(|a| player(a).map(f)).flatten()
    }

    /// A GIF whose still picture is smaller than its canvas (an old screen's
    /// size, PHASE6_DESIGN 6.2) plays in the still picture's size.
    #[test]
    fn in_the_still_pictures_size() {
        let all = |c: u8| move |x: u32, _: u32| c + x as u8 % 9;
        let film = gif(640, 480, Some(0), &[part((0, 0, 60, 50), 4, all(1)), part((30, 20, 300, 200), 4, all(50))]);
        let mut s = Show::of("film_size", (300, 200), &film);
        assert_eq!(s.size, (60, 50));
        for n in 0..4 {
            s.at(50 + n * 40);
            assert_eq!(s.frame() as u64, n % 2);
        }
        s.end();
    }
}
