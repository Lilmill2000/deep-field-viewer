//! Saving as a user goes through it, on the null window: the smallest tool
//! around a `Saver` (`Small`), which V12 can look at for its own. The table
//! `../tables/save.txt` is what 1.1.0 asks, offers and has saved.

use std::cell::{Cell, RefCell};
use std::ffi::OsString;

use dfv_engine::export::extra;
use dfv_engine::export::formats::{save, SAVE};
use dfv_engine::export::colour_plan::srgb_profile_bytes;
use dfv_engine::Budget;

use super::super::close;
use super::super::options::id;
use super::super::slot::{Section, Showing, Shown, Tool, Want};
use super::*;
use crate::tries;
use crate::viewer::app_events::{closing, dropped, key, message};
use crate::viewer::app_start::Viewer;
use crate::viewer::os::null::{Started, STARTED};
use crate::viewer::os::{Event, Key, Mods, Pointer};
use crate::viewer::render::{BackBuffer, Rect};
use crate::viewer::ui::boxfont::BoxFont;
use crate::viewer::ui::style::Style;
use crate::viewer::ui::Id;

const NONE: Mods = Mods { shift: false, ctrl: false };
const CTRL: Mods = Mods { shift: false, ctrl: true };

fn boxes(tree: Tree) -> Host {
    Host::with(tree, Style::dark(96), |s| Box::new(BoxFont::new(s)))
}

pub(super) fn format(key: &str) -> &'static SaveFormat {
    save(key).unwrap()
}

// -------------------------------------------------------------------- pictures

/// A folder that goes with it.
pub(super) struct Folder(PathBuf);

impl Folder {
    fn new(test: &str) -> Folder {
        let dir = std::env::temp_dir().join(format!("dfv-save-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Folder(dir)
    }

    fn names(&self) -> Vec<String> {
        let mut all: Vec<String> = std::fs::read_dir(&self.0).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        all.sort();
        all
    }

    /// These are all the files there are: no `.part`, nothing half made.
    fn has(&self, names: &[&str]) {
        let mut names = names.to_vec();
        names.sort();
        assert_eq!(self.names(), names);
    }
}

impl Drop for Folder {
    /// (A thread of the viewer that is just ending may hold a picture for a moment: or
    /// for much longer when more goes on than the PC has CPUs for, as what builds a
    /// picture's levels is to have only what the others leave.)
    fn drop(&mut self) {
        let limit = Instant::now() + Duration::from_secs(60);
        while self.0.exists() && std::fs::remove_dir_all(&self.0).is_err() {
            if Instant::now() > limit {
                assert!(std::thread::panicking(), "something still has {} open", self.0.display());
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// A TIFF file as the engine reads it itself: not compressed, with 8 or 16 bits a
/// channel and maybe a profile.
pub fn tiff(w: u32, h: u32, bits: u16, profile: Option<&[u8]>, pixel: impl Fn(u32, u32) -> [u8; 3]) -> Vec<u8> {
    let deep = bits as u32 / 8;
    let icc = profile.unwrap_or_default();
    let tags = 9 + profile.is_some() as u16;
    let bits_at = 8 + 2 + tags as u32 * 12 + 4;
    let icc_at = bits_at + 6;
    let pixels_at = (icc_at + icc.len() as u32).next_multiple_of(16);
    let mut t = b"II*\0\x08\0\0\0".to_vec();
    t.extend(tags.to_le_bytes());
    let mut tag = |id: u16, kind: u16, n: u32, v: u32| {
        t.extend([id.to_le_bytes(), kind.to_le_bytes()].concat());
        t.extend([n.to_le_bytes(), v.to_le_bytes()].concat());
    };
    tag(256, 4, 1, w);
    tag(257, 4, 1, h);
    tag(258, 3, 3, bits_at);
    tag(259, 3, 1, 1);
    tag(262, 3, 1, 2);
    tag(273, 4, 1, pixels_at);
    tag(277, 3, 1, 3);
    tag(278, 4, 1, h);
    tag(279, 4, 1, w * h * 3 * deep);
    if profile.is_some() {
        tag(34675, 7, icc.len() as u32, icc_at);
    }
    t.extend([0; 4]);
    (0..3).for_each(|_| t.extend(bits.to_le_bytes()));
    t.extend(icc);
    t.resize(pixels_at as usize, 0);
    for y in 0..h {
        for x in 0..w {
            for v in pixel(x, y) {
                t.extend(std::iter::repeat_n(v, deep as usize));
            }
        }
    }
    t
}

/// Lines, curves and a little grain, as a photo has them.
pub fn photo(x: u32, y: u32) -> [u8; 3] {
    let grain = (x.wrapping_mul(2_654_435_761) ^ y.wrapping_mul(40_503).rotate_left(11)) >> 29;
    let ring = (x * x + y * y) / 4096;
    [(x / 5 + grain) as u8, (y / 4 + ring % 40) as u8, ((x ^ y) / 3) as u8 / 2 + grain as u8]
}

/// Another profile than sRGB, which print labs know: red and green the other way
/// round, by the name of Adobe RGB.
pub fn adobe() -> Vec<u8> {
    let mut icc = srgb_profile_bytes().to_vec();
    let (red, green) = (0xB4, 0xCC);
    assert_eq!((&icc[red..red + 4], &icc[green..green + 4]), (&b"rXYZ"[..], &b"gXYZ"[..]));
    (icc[red], icc[green]) = (b'g', b'r');
    let name: Vec<u8> = "Adobe RGB ".encode_utf16().flat_map(u16::to_be_bytes).collect();
    let at = icc.windows(8).position(|w| w == b"\0s\0R\0G\0B").unwrap();
    icc[at..at + name.len()].copy_from_slice(&name);
    icc
}

// ------------------------------------------------------------- the smallest tool

/// What a tool with a `Saver` has to do for it. `then` is the test's: done at the
/// next message, with all at hand.
pub(super) struct Small {
    pub(super) saver: Saver,
    pub(super) model: Model,
    crop: Option<CropBox>,
    /// What the status bar's own bar was given, and what the panel could have shown.
    bar: Vec<Progress>,
    states: Vec<State>,
    /// The longest that one of its calls took.
    longest: Duration,
}

struct Hand(Rc<RefCell<Small>>);

impl Hand {
    fn call<R>(&self, desk: &mut Desk, f: impl FnOnce(&mut Small, &mut Desk) -> R) -> R {
        let began = Instant::now();
        let mut s = self.0.borrow_mut();
        let out = f(&mut s, desk);
        s.longest = s.longest.max(began.elapsed());
        s.bar.extend(desk.wants.iter().filter_map(|w| if let Want::Progress(p) = w { Some(*p) } else { None }));
        let state = s.saver.state();
        if s.states.last() != Some(&state) {
            s.states.push(state);
        }
        out
    }
}

impl Tool for Hand {
    fn draws(&self) -> bool {
        false
    }

    fn draw(&mut self, _: &mut BackBuffer, _: Rect, _: &Shown) {}

    fn hint(&self) -> Option<&str> {
        // SAFETY: the test changes nothing of it while the viewer asks.
        unsafe { &*self.0.as_ptr() }.saver.hint()
    }

    fn key(&mut self, key: Key, mods: Mods, repeat: bool, desk: &mut Desk) -> Took {
        self.call(desk, |s, desk| {
            match key {
                _ if repeat => return Took::No,
                Key::Char('s') if mods.ctrl => s.saver.save_as(&s.model, desk),
                Key::Char('e') if mods.ctrl => s.saver.export(&s.model, s.crop.as_ref(), desk),
                Key::Char('c') if mods.ctrl => s.saver.cancel(desk),
                Key::Char('r') if mods.ctrl => s.saver.open_result(desk),
                Key::Char('f') if mods.ctrl => s.saver.show_in_folder(desk),
                _ => return Took::No,
            }
            Took::Yes
        })
    }

    fn escape(&mut self, desk: &mut Desk) -> Took {
        self.call(desk, |s, desk| s.saver.escape(desk))
    }

    fn news(&mut self, news: News, desk: &mut Desk) {
        self.call(desk, |s, desk| s.saver.news(news, &s.model, s.crop.as_ref(), desk));
    }

    fn tick(&mut self, desk: &mut Desk) {
        self.call(desk, |s, desk| s.saver.tick(&mut s.model, desk));
    }

    fn told(&mut self, told: Told, desk: &mut Desk) {
        self.call(desk, |s, desk| s.saver.told(told, &mut s.model, desk));
    }

    fn busy(&self) -> bool {
        self.0.borrow().saver.busy()
    }

    fn closing(&mut self, desk: &mut Desk) -> bool {
        self.call(desk, |s, desk| s.saver.closing(desk))
    }

    fn settings(&self) -> Vec<Section> {
        Vec::new()
    }
}

/// The viewer with `a.tif` on the screen, the tool in it, and a hand on that.
pub(super) struct Program {
    v: Option<Viewer>,
    pub(super) s: Rc<RefCell<Small>>,
    dir: Folder,
}

pub(super) fn program_with(test: &str, a: Vec<u8>) -> Program {
    let dir = Folder::new(test);
    std::fs::write(dir.0.join("a.tif"), a).unwrap();
    std::fs::write(dir.0.join("b.tif"), tiff(300, 200, 8, None, |_, _| [20, 180, 60])).unwrap();
    let v = Viewer::open(Some(dir.0.join("a.tif")), (900, 641));
    v.until_shown("a.tif");
    let mut saver = Saver::new(boxes);
    saver.room = |_| None;
    v.win.seen(|s| s.box_runs = true);
    let small = Small { saver, model: Model::default(), crop: None, bar: vec![], states: vec![], longest: Duration::ZERO };
    let s = Rc::new(RefCell::new(small));
    v.app(|a| a.open_tool(Box::new(Hand(s.clone()))));
    let p = Program { v: Some(v), s, dir };
    p.quiet();
    p
}

fn program(test: &str) -> Program {
    program_with(test, tiff(1200, 800, 8, None, photo))
}

/// One whose saves take a while: a PNG of this is a second and more.
fn slow(test: &str) -> Program {
    program_with(test, tiff(6000, 4000, 8, None, photo))
}

impl Program {
    pub(super) fn v(&self) -> &Viewer {
        self.v.as_ref().unwrap()
    }

    pub(super) fn win(&self) -> Win {
        self.v().win
    }

    pub(super) fn path(&self, name: &str) -> PathBuf {
        self.dir.0.join(name)
    }

    /// Until nothing waits.
    pub(super) fn quiet(&self) {
        let win = self.win();
        let still = |w: Win| w.seen(|s| s.closed || s.posted.is_empty() && s.invalid.is_empty());
        let boxes = || self.dialog().is_none_or(|d| d.borrow().window() == Win::default() || still(d.borrow().window()));
        assert!(win.run(Duration::from_secs(20), || win.seen(|s| s.closed) || still(win) && boxes()));
    }

    pub(super) fn until(&self, what: &str, mut done: impl FnMut(&mut Small) -> bool) {
        let ok = self.win().run(Duration::from_secs(60), || done(&mut self.s.borrow_mut()));
        assert!(ok || done(&mut self.s.borrow_mut()), "never came: {what}; the status line: {}", self.line());
    }

    pub(super) fn key(&self, c: char) {
        assert!(key(self.win(), Key::Char(c), CTRL, false), "{c}");
        self.quiet();
    }

    pub(super) fn escape(&self) -> bool {
        key(self.win(), Key::Escape, NONE, false)
    }

    /// The next question's answer.
    pub(super) fn answer(&self, a: Answer) {
        self.win().seen(|s| s.answers.push_back(a));
    }

    /// The file `name` in the pictures' folder, with format `key` picked in the list.
    pub(super) fn file(&self, name: &str, key: &str) -> Answer {
        let filter = offered().iter().position(|f| f.key == key).unwrap();
        Answer::File { path: self.path(name), filter }
    }

    fn asked(&self) -> Vec<Ask> {
        self.win().seen(|s| std::mem::take(&mut s.asked))
    }

    /// The boxes that came up since last asked: what they say.
    fn boxes(&self) -> Vec<String> {
        let text = |a| if let Ask::Message { text, .. } = a { Some(text) } else { None };
        self.asked().into_iter().filter_map(text).collect()
    }

    pub(super) fn line(&self) -> String {
        if self.win().seen(|s| s.closed) {
            return "closed".into();
        }
        self.v().app(|a| a.chrome.texts.msg.clone())
    }

    pub(super) fn saving(&self) -> bool {
        matches!(self.s.borrow().saver.step, Step::Saves(..))
    }

    pub(super) fn state(&self) -> State {
        self.s.borrow().saver.state()
    }

    /// The box of options, or the question at the close.
    pub(super) fn dialog(&self) -> Option<Rc<RefCell<Dialog>>> {
        self.s.borrow().saver.dialog()
    }

    /// What the question at the close says.
    fn question(&self) -> [String; 2] {
        let d = self.dialog().expect("it asks");
        let d = d.borrow();
        [0, 1].map(|id| d.tree().node(id).unwrap().words.trim_end().to_string())
    }

    /// Click `button` in it.
    fn click(&self, button: Id) {
        let d = self.dialog().expect("a box is open");
        let (win, r) = (d.borrow().window(), d.borrow().tree().node(button).unwrap().rect);
        for what in [Pointer::Press, Pointer::Release] {
            win.hear(Event::Pointer { what, x: r.x + 6, y: r.y + r.h / 2, mods: NONE });
        }
        self.quiet();
    }

    /// Export whole pictures in format `key` to `name`: it is under way after this.
    pub(super) fn export(&self, name: &str, key: &str) {
        self.s.borrow_mut().model.format = format(key);
        self.answer(Answer::File { path: self.path(name), filter: 0 });
        self.key('e');
    }

    pub(super) fn wait(&self) {
        self.until("the save's end", |s| !s.saver.busy());
        self.quiet();
    }

    /// With pictures read ahead. (The tests' viewers have none otherwise.)
    fn with_cache(&self) -> &'static Cache {
        self.v().app(|a| {
            a.cache = Box::leak(Box::new(Cache::new(a.opener, true)));
            a.cache
        })
    }

    pub(super) fn end(mut self) {
        // (The jobs that were kept hold the picture's file.)
        BEGUN.take();
        HELD.take();
        drop(self.v.take());
    }

    /// No percent is lower than the one before it, and it ends with its end.
    fn bar_only_rises(&self) {
        let bar = std::mem::take(&mut self.s.borrow_mut().bar);
        let percents: Vec<u32> = bar.iter().filter_map(|p| if let Progress::Percent(n) = p { Some(*n) } else { None }).collect();
        assert!(percents.is_sorted() && percents.last().is_none_or(|p| *p <= 100), "{bar:?}");
        assert_eq!(bar.last(), Some(&Progress::Over), "{bar:?}");
    }
}

/// For the tests of the whole tool (../crop) too.
impl Saver {
    fn dialog(&self) -> Option<Rc<RefCell<Dialog>>> {
        match (&self.question, &self.step) {
            (Some(q), _) => Some(q.clone()),
            (None, Step::Options(_, d)) => Some(d.clone()),
            _ => None,
        }
    }

    /// Its box that is open.
    pub fn window(&self) -> Option<Win> {
        self.dialog().map(|d| d.borrow().window()).filter(|w| *w != Win::default())
    }

    /// What it says.
    pub fn box_words(&self) -> Vec<String> {
        let d = self.dialog().expect("a box is open");
        let d = d.borrow();
        d.tree().nodes.iter().filter(|n| n.shown).map(|n| n.words.to_string()).collect()
    }

    /// All that decides whether the window closes, for a test that finds it open.
    pub fn stands(&self) -> String {
        let step = match self.step {
            Step::None => "none",
            Step::Saves(..) => "saves",
            Step::NoRoom(_) => "no room",
            _ => "asks or waits",
        };
        let question = self.question.as_ref().map(|q| (q.borrow().pressed(), q.borrow().ended()));
        format!("step {step}, then {:?}, question {question:?}, asked {}", self.then, self.asked.len())
    }

    /// That box is the question whether to close the window.
    pub fn asks_to_close(&self) -> bool {
        self.question.is_some()
    }

    /// Where `button` is in it.
    pub fn button_at(&self, button: Id) -> (i32, i32) {
        let d = self.dialog().expect("a box is open");
        let r = d.borrow().tree().node(button).unwrap().rect;
        (r.x + 6, r.y + r.h / 2)
    }

    /// Each save from now on is going on until `let_go`, and saves nothing; or begins
    /// as it does.
    pub fn hold(&mut self, on: bool) {
        self.begin = if on { held_saving } else { Saving::start };
    }

    /// One of those has ended, as given up.
    pub fn let_go() {
        ends(End::Refused(Refusal::Cancelled));
    }
}

// ------------------------------------------------------------- as 1.1.0 does it

thread_local! {
    static BEGUN: RefCell<Vec<Job>> = const { RefCell::new(Vec::new()) };
    static ENDS: Cell<Option<End>> = const { Cell::new(None) };
    static HELD: RefCell<Option<(Win, Arc<Shared>)>> = const { RefCell::new(None) };
}

/// In place of `Saving::start`: it goes on until the test ends it (`ends`).
fn held_saving(win: Win, _: Job, _: Option<Room>) -> Option<Saving> {
    let shared = Arc::new(Shared::default());
    HELD.set(Some((win, shared.clone())));
    Some(Saving { shared, thread: None, _ahead: Ahead::new() })
}

fn ends(end: End) {
    let (win, shared) = HELD.take().expect("it saves");
    *lock(&shared.end) = Some(end);
    win.post(Msg::Tool);
}

/// (28: no space left on device.)
fn full_disk() -> End {
    End::Refused(Refusal::Words(Error::from_errno(28)))
}

/// In place of `Saving::start`: it has ended, as the test wants it to.
fn no_saving(win: Win, job: Job, _: Option<Room>) -> Option<Saving> {
    BEGUN.with_borrow_mut(|b| b.push(job));
    let end = ENDS.take().unwrap_or(End::Refused(Refusal::Cancelled));
    win.post(Msg::Tool);
    Some(Saving { shared: Arc::new(Shared { end: Mutex::new(Some(end)), ..Shared::default() }), thread: None, _ahead: Ahead::new() })
}

/// A saver, a window for its questions, and no viewer: what a tool is told and
/// what it wants goes to and fro here.
struct Bench {
    saver: Saver,
    model: Model,
    crop: Option<CropBox>,
    picture: Option<(Arc<Store>, Arc<Frame>)>,
    stand_in: StandIn,
    opening: bool,
    win: Win,
    said: Vec<String>,
    /// The picture itself was asked for.
    real: bool,
}

impl Bench {
    fn new() -> Bench {
        let mut saver = Saver::new(boxes);
        saver.begin = no_saving;
        Bench {
            saver,
            model: Model::default(),
            crop: None,
            picture: None,
            stand_in: StandIn::No,
            opening: false,
            win: Win::open((900, 640), 96),
            said: vec![],
            real: false,
        }
    }

    fn open(&mut self, path: &Path) {
        let store = Arc::new(Store::open(path, Budget::now()).unwrap());
        let frame = Arc::new(store.frame().unwrap());
        self.picture = Some((store, frame));
    }

    fn asked(&self) -> Vec<Ask> {
        self.win.seen(|s| std::mem::take(&mut s.asked))
    }

    fn call(&mut self, f: impl FnOnce(&mut Saver, &mut Model, Option<&CropBox>, &mut Desk)) {
        let mut f = Some(f);
        self.once(&mut |s, m, c, d| f.take().unwrap()(s, m, c, d));
    }

    fn once(&mut self, f: &mut dyn FnMut(&mut Saver, &mut Model, Option<&CropBox>, &mut Desk)) {
        let Bench { saver, model, crop, picture, stand_in, win, opening, .. } = self;
        let mut desk = Desk { win: *win, opening: *opening, ..Desk::of_test(Shown::default()) };
        desk.picture = picture.as_ref().map(|(store, frame)| Showing { store, frame, colour: None, loaded: true, stand_in: *stand_in });
        f(saver, model, crop.as_ref(), &mut desk);
        let wants = desk.wants;
        for want in wants {
            match want {
                Want::Outside(job) => {
                    let mut told = Some(job(self.win));
                    self.once(&mut |s, m, _, d| s.told(told.take().unwrap(), m, d));
                }
                Want::Say(Some(line)) => self.said.push(line),
                Want::RealPicture => self.real = true,
                _ => {}
            }
        }
    }
}

fn number(v: f64) -> String {
    v.to_string()
}

/// What 1.1.0 offers.
fn as_there() -> Vec<&'static SaveFormat> {
    SAVE.iter().collect()
}

/// Every line of the table: what is asked, with which words, names, folder and
/// formats, what is refused, and what is saved with which settings.
#[test]
fn it_asks_and_saves_as_python_does() {
    let dir = Folder::new("table");
    let mut b = Bench::new();
    b.saver.formats = as_there;
    let (mut lines, mut saves, mut endings, mut cases, mut deeper) = (0, 0, 0, 0, 0);
    // (1.1.0's PDFs had one page.)
    let table = include_str!("../tables/save.txt").replace("PDF (one page)", "PDF");
    let table = table.replace("A single page at the size and PPI chosen.", "At the size and PPI chosen.");
    for (n, line) in table.lines().enumerate() {
        let mut parts = line.split('\t');
        let done = parts.next().unwrap();
        let mut want: Vec<String> = parts.map(String::from).collect();
        let (what, how) = done.split_once(' ').unwrap();
        let word: Vec<&str> = how.splitn(4, ' ').collect();
        let number_at = |i: usize| word[i].parse::<f64>().unwrap();
        let size = b.picture.as_ref().map_or((0, 0), |(s, _)| (s.header().width, s.header().height));
        let mut shape = false;
        match what {
            "open" => {
                let (w, h, bits, name) = (number_at(0) as u32, number_at(1) as u32, number_at(2) as u16, word[3]);
                if !dir.0.join(name).exists() {
                    let file = tiff(w, h, if bits > 8 { 16 } else { 8 }, None, |_, _| [9; 3]);
                    std::fs::write(dir.0.join(name), file).unwrap();
                }
                b.open(&dir.0.join(name));
                b.crop = b.model.new_box((w, h));
            }
            "crop" if b.model.cropping != (how == "1") => {
                b.model.cropping = how == "1";
                b.crop = b.model.new_box(size);
            }
            "crop" => {}
            "mode" => {
                let modes = [("screen", Mode::Screen), ("print", Mode::Print), ("free", Mode::Free)];
                b.model.mode = modes.into_iter().find(|m| m.0 == how).unwrap().1;
                shape = true;
            }
            "format" => b.model.format = format(how),
            "quality" => b.model.keep_quality(b.model.format, number_at(0) as u8, word[1] == "1"),
            "srgb" => b.model.srgb = how == "1",
            "linear" => b.model.linear = how == "1",
            "ppi" => b.model.ppi = how.into(),
            "scale" => b.model.scale = number_at(0),
            "screen" | "print" => {
                let (w, h) = how.split_once('|').unwrap();
                let typed = [w.into(), h.into()];
                if what == "screen" {
                    b.model.screen = typed;
                    b.model.screen_typed();
                } else {
                    b.model.print = typed;
                    b.model.size_typed();
                }
                shape = true;
            }
            "put" => {
                let c = b.crop.as_mut().unwrap();
                (c.cx, c.cy, c.w, c.h, c.angle) = (c.sw / 2.0, c.sh / 2.0, number_at(0), number_at(1), number_at(2));
                c.aspect = c.w / c.h;
            }
            "export" | "save_as" => {
                cases += 1;
                let picture = b.picture.as_ref().unwrap().0.header().path.clone();
                let own = picture.file_name().unwrap().to_string_lossy().into_owned();
                let (name, filter, answer) = match how.split('|').collect::<Vec<_>>()[..] {
                    [name, filter, answer] => (name, filter, answer),
                    _ => (how, "", ""),
                };
                let formats: Vec<&SaveFormat> = if what == "export" { vec![b.model.format] } else { as_there() };
                // What the file dialog is told, and what it answers.
                let start = want.first().filter(|w| w.starts_with("ask ")).map(|w| w.split('|').nth(2).unwrap().to_string());
                let typed = if name == "=" { start.clone().unwrap_or_default() } else { name.into() };
                let path = dir.0.join(&typed);
                b.win.seen(|s| {
                    s.answers.clear();
                    let filter = formats.iter().position(|f| f.key == filter).unwrap_or(0);
                    s.answers.push_back(if name.is_empty() { Answer::Cancelled } else { Answer::File { path, filter } });
                });
                let before = b.model.clone();
                if what == "export" {
                    b.call(|s, m, c, d| s.export(m, c, d));
                } else {
                    b.call(|s, m, _, d| s.save_as(m, d));
                }
                let mut got = Vec::new();
                for asked in b.asked() {
                    got.push(match asked {
                        Ask::Save { title, start, filters, chosen } => {
                            assert_eq!(start.parent(), Some(&*dir.0));
                            let labels = filters.iter().enumerate().map(|(i, f)| {
                                assert!(f.label.ends_with(&format!("({})", f.patterns[0])));
                                format!("{}{}", if i == chosen && what == "save_as" { "*" } else { "" }, f.label)
                            });
                            let name = start.file_name().unwrap().to_string_lossy().into_owned();
                            [format!("ask {title}"), "=".into(), name].into_iter().chain(labels).collect::<Vec<_>>().join("|")
                        }
                        Ask::Message { title, text, buttons, error } => {
                            assert_eq!((title.as_str(), buttons, error), (APP_NAME, Buttons::Ok, true));
                            format!("box {}", text.replace('\n', "\\n"))
                        }
                        other => panic!("{other:?}"),
                    });
                }
                // The options: read, then answered.
                let dialog = if let Step::Options(_, d) = &b.saver.step { Some(d.clone()) } else { None };
                if let Some(d) = dialog {
                    let (win, tree) = (d.borrow().window(), d.borrow().tree().clone());
                    let node = |id: Id| tree.node(id).unwrap();
                    let (quality, lossless) = options::chosen(&tree);
                    // (1.1.0 had no PDF without loss.)
                    let offers = node(id::LOSSLESS).shown && !win.title_now().ends_with("PDF");
                    let lossless = if offers { (lossless as u8).to_string() } else { "-".into() };
                    let summary = node(id::SUMMARY).words.replace('\n', "\\n");
                    got.push(format!("options {}|{summary}|{quality}|{lossless}|{}", win.title_now(), node(id::NOTE).words));
                    let press = |key: Key| win.hear(Event::Key { key, mods: NONE, repeat: false });
                    match answer {
                        "=" => {}
                        "no" => press(Key::Escape),
                        both => {
                            let (quality, wanted) = both.split_once(' ').unwrap();
                            if lossless == "1" {
                                press(Key::Char(' '));
                                press(Key::Tab);
                                press(Key::Tab);
                                press(Key::Tab);
                            }
                            press(Key::Tab);
                            quality.chars().for_each(|c| press(Key::Char(c)));
                            press(Key::Tab);
                            if lossless != "-" && wanted == "1" {
                                press(Key::Char(' '));
                            }
                        }
                    }
                    if answer != "no" {
                        press(Key::Enter);
                    }
                    assert!(b.win.run(Duration::from_secs(5), || d.borrow().ended().is_some()), "{done}");
                    b.call(|s, m, _, d| s.tick(m, d));
                    for asked in b.asked() {
                        let Ask::Message { text, .. } = asked else { panic!("{asked:?}") };
                        got.push(format!("box {text}"));
                    }
                }
                // What is saved.
                for job in BEGUN.take() {
                    saves += 1;
                    assert_eq!(job.out.parent(), Some(&*dir.0));
                    let r = &job.req;
                    let mode = match (what, &b.crop, b.model.mode) {
                        ("save_as", ..) => "save",
                        (_, None, _) => "whole",
                        (_, _, Mode::Print) => "print",
                        (_, _, Mode::Free) => "free",
                        _ => "screen",
                    };
                    let quality = r.quality.unwrap_or(r.fmt.quality);
                    assert_ne!(r.quality, Some(r.fmt.quality), "as the format has it: no wish");
                    got.push(format!(
                        "save {}|{}|{mode}|{}|{}|{}|{}|{}|{}|{}|{}",
                        name_of(&job.out),
                        r.fmt.key,
                        // (1.1.0 says 90 where there is none.)
                        if quality == 0 { 90 } else { quality },
                        r.lossless as u8,
                        if r.colour == Colour::Srgb { "srgb" } else { "auto" },
                        r.linear as u8,
                        r.box_.map_or("-".into(), |b| b.map(number).join(" ")),
                        r.out_size.map_or("-".into(), |(w, h)| format!("{w} {h}")),
                        number(r.angle),
                        r.ppi.map_or("-".into(), number),
                    ));
                }
                b.call(|s, m, _, d| s.tick(m, d));
                assert!(!b.saver.busy(), "line {}: {done}", n + 1);

                // Not 1.1.0's, on purpose. It wrote 8 bits whatever the format holds: now it is said
                // what is lost, if anything is.
                const EIGHT: &str = "\\nThe 16-bit original is saved with 8 bits per channel.";
                if let Some(options) = want.iter_mut().find(|w| w.starts_with("options ") && w.contains(EIGHT)) {
                    let keeps = got.iter().find_map(|g| g.strip_prefix("options Save as ")).and_then(|g| g.split('|').next());
                    match keeps {
                        Some("JPEG XL" | "JPEG 2000" | "JPEG XR") => *options = options.replace(EIGHT, ""),
                        Some("AVIF") => *options = options.replace("8 bits", "10 bits"),
                        _ => {}
                    }
                    deeper += (!options.contains("8 bits")) as u32;
                }
                // A PDF can be without loss, which has no limit: that is known
                // only after the options.
                if want.last().is_some_and(|w| w.starts_with("box PDF can't hold")) {
                    got.retain(|g| !g.starts_with("options "));
                }
                // Another format's ending in Export gets the right one behind it.
                let format = b.model.format;
                let answered = what == "export" && want[0].starts_with("ask ");
                if answered && format_for_path(Path::new(&typed)).is_none_or(|f| f.key != format.key) && !name.is_empty() {
                    endings += 1;
                    let there = dir.0.join(format!("{typed}{}", format.ext)).exists();
                    let ends = want.pop().unwrap();
                    assert!(!there && (ends.starts_with("box ") || ends.starts_with("save ")), "{done}");
                    assert!(got.last().unwrap().starts_with(&format!("save {typed}{}|", format.ext)), "{done}: {got:?}");
                    got.pop();
                }
                // (Off Windows and macOS a name in other letters is another file's.)
                let other_file = cfg!(not(any(windows, target_os = "macos"))) && typed != own && typed.to_lowercase() == own.to_lowercase();
                match other_file && got != want {
                    true => b.model = before,
                    false => assert_eq!(got, want, "line {}: {done}", n + 1),
                }
            }
            _ => panic!("{done}"),
        }
        if let Some(c) = b.crop.as_mut().filter(|_| shape) {
            c.set_aspect(b.model.aspect());
        }
        lines += 1;
    }
    println!("{lines} lines, {cases} saves asked for, {saves} begun, {endings} with another ending, {deeper} keep more than 8 bits");
    assert!(lines == 900 && cases >= 500 && saves >= 300 && (1..40).contains(&endings) && deeper > 0);
}

// ---------------------------------------------------------- the same as `convert`

/// What `dfv_app convert <from> <out> <options>` writes: the file's bytes.
pub fn converted(from: &Path, name: &str, options: &str) -> Vec<u8> {
    let out = from.with_file_name(format!("convert-{name}"));
    let mut args: Vec<OsString> = vec!["convert".into(), from.into(), out.clone().into()];
    args.extend(options.split_whitespace().map(OsString::from));
    let crate::args::Command::Convert(c) = crate::args::parse(args).unwrap_or_else(|e| panic!("{options}: {}", e.text())) else { panic!() };
    let done = crate::cmd_convert::convert(&c, Budget::now(), None, None, None, &mut crate::trace::Trace::unread());
    assert_eq!(done.exit, 0, "{options}: {}", done.said);
    let bytes = std::fs::read(&out).unwrap();
    std::fs::remove_file(&out).unwrap();
    bytes
}

/// One export: what is set in the panel for it, and what `convert` is told.
struct Case {
    key: &'static str,
    /// In place of the format's own.
    quality: Option<u8>,
    lossless: bool,
    srgb: bool,
    linear: bool,
    crop: Option<Crop>,
}

enum Crop {
    /// The largest box of that shape, turned, saved with so many pixels.
    Screen(u32, u32, f64),
    /// Inches and PPI.
    Print(&'static str, &'static str, &'static str, f64),
    /// Any box: its middle, size and angle, and how much of its pixels, in percent.
    Free([f64; 4], f64, f64),
}

const WHOLE: Case = Case { key: "png", quality: None, lossless: false, srgb: false, linear: false, crop: None };

fn cases() -> Vec<Case> {
    let offered = offered();
    let mut all: Vec<Case> = offered.iter().map(|f| Case { key: f.key, ..WHOLE }).collect();
    let mut more = |c: Case| all.push(c);
    let screen = |w, h, angle| Some(Crop::Screen(w, h, angle));
    for key in ["jpeg", "png", "tiff", "webp", "jxl", "avif", "gif", "ico", "pdf", "fits"] {
        more(Case { key, crop: screen(480, 270, 0.0), ..WHOLE });
    }
    for (key, quality, linear) in [("jpeg", 40, true), ("webp", 71, false), ("jxl", 55, true), ("avif", 63, false), ("pdf", 80, true)] {
        more(Case { key, quality: Some(quality), linear, srgb: true, crop: screen(320, 200, 12.5), ..WHOLE });
    }
    for key in ["webp", "jxl", "avif"] {
        more(Case { key, lossless: true, crop: Some(Crop::Free([610.5, 390.25, 501.0, 333.0], 0.0, 100.0)), ..WHOLE });
    }
    for key in ["jpeg", "png", "tiff"] {
        more(Case { key, crop: Some(Crop::Print("4", "3", "100", -90.0)), ..WHOLE });
        more(Case { key, srgb: true, crop: Some(Crop::Print("8", "10", "native", 0.0)), ..WHOLE });
        more(Case { key, linear: true, crop: Some(Crop::Free([600.0, 400.0, 300.0, 250.0], 33.0, 50.0)), ..WHOLE });
        more(Case { key, crop: Some(Crop::Free([600.0, 400.0, 300.0, 250.0], -7.0, 180.0)), ..WHOLE });
    }
    all.retain(|c| offered.iter().any(|f| f.key == c.key));
    all
}

/// A file saved from the window is the one `dfv_app convert` writes with the same
/// settings, byte for byte: in every format, whole and cropped, turned, made
/// smaller and larger, in other colours and qualities; of a picture with a profile
/// and 16 bits.
#[test]
fn it_saves_what_convert_does() {
    let p = program_with("convert", tiff(1200, 800, 16, Some(&adobe()), photo));
    let (cases, mut crops) = (cases(), 0);
    let mut sizes = std::collections::BTreeSet::new();
    for (n, case) in cases.iter().enumerate() {
        let f = format(case.key);
        let mut options = format!("--format {}", case.key);
        {
            let s = &mut *p.s.borrow_mut();
            s.model = Model::default();
            (s.model.srgb, s.model.linear, s.model.format, s.model.cropping) = (case.srgb, case.linear, f, case.crop.is_some());
            if case.quality.is_some() || case.lossless {
                s.model.keep_quality(f, case.quality.unwrap_or(f.quality), case.lossless);
            }
            let mut turn = 0.0;
            match case.crop {
                None => {}
                Some(Crop::Screen(w, h, angle)) => {
                    s.model.screen = [w.to_string(), h.to_string()];
                    s.model.screen_typed();
                    turn = angle;
                }
                Some(Crop::Print(w, h, ppi, angle)) => {
                    (s.model.mode, s.model.print, s.model.ppi) = (Mode::Print, [w.into(), h.into()], ppi.into());
                    s.model.size_typed();
                    turn = angle;
                }
                Some(Crop::Free(_, angle, scale)) => {
                    (s.model.mode, s.model.scale, turn) = (Mode::Free, scale, angle);
                }
            }
            s.crop = s.model.new_box((1200, 800));
            if let Some(c) = &mut s.crop {
                c.set_angle(turn, None);
                if let Some(Crop::Free([cx, cy, w, h], ..)) = case.crop {
                    (c.cx, c.cy, c.w, c.h) = (cx, cy, w, h);
                }
                let out = s.model.export(Some(c), (1200, 800)).unwrap();
                options += &format!(" --box {},{},{},{} --size {}x{} --angle {}", c.cx, c.cy, c.w, c.h, out.width, out.height, c.angle);
                // (`convert` refuses it where the file has no place for it.)
                let ppi = out.ppi.filter(|_| extra::of(case.key).unwrap().keeps.ppi);
                options += &ppi.map_or(String::new(), |ppi| format!(" --ppi {ppi}"));
                options += if case.linear && s.model.shrinks(s.crop.as_ref()) { " --linear" } else { "" };
                crops += 1;
            }
        }
        options += &case.quality.map_or(String::new(), |q| format!(" --quality {q}"));
        options += if case.lossless { " --lossless" } else { "" };
        options += if case.srgb { " --colour srgb" } else { "" };
        let name = format!("{n}{}", f.ext);
        p.answer(Answer::File { path: p.path(&name), filter: 0 });
        p.key('e');
        p.wait();
        assert_eq!(p.boxes(), [""; 0], "{options}");
        let made = std::fs::read(p.path(&name)).unwrap_or_else(|e| panic!("{options}: {e}, {}", p.line()));
        assert!(made == converted(&p.path("a.tif"), &name, &options), "{options}: other bytes");
        assert!(p.line().starts_with(&format!("Saved {name}  \u{b7}  ")), "{}", p.line());
        assert_eq!(p.state(), State { busy: false, progress: Progress::Percent(100), result: true });
        p.bar_only_rises();
        sizes.insert(made.len());
        std::fs::remove_file(p.path(&name)).unwrap();
    }
    println!("{} saves equal to convert's, {crops} of them cropped", cases.len());
    assert!(cases.len() >= 35 && sizes.len() + 2 >= cases.len(), "{} sizes", sizes.len());

    // "Save as": the whole picture in every format, with the options its box says.
    for (i, f) in offered().into_iter().enumerate() {
        {
            // (The panel's colour is not for it.)
            let model = &mut p.s.borrow_mut().model;
            (*model, model.srgb, model.linear) = (Model::default(), true, true);
        }
        let name = format!("as{i}{}", f.ext);
        p.answer(p.file(&name, "png"));
        p.key('s');
        let mut options = format!("--format {}", f.key);
        if f.quality != 0 {
            if i % 2 == 0 {
                p.click(if f.lossless { id::LOSSLESS } else { id::NUMBER });
            }
            let (quality, lossless) = options::chosen(p.dialog().unwrap().borrow().tree());
            options += &format!(" --quality {quality}{}", if lossless { " --lossless" } else { "" });
            p.click(id::SAVE);
        }
        p.wait();
        let made = std::fs::read(p.path(&name)).unwrap_or_else(|e| panic!("{options}: {e}, {}", p.line()));
        assert!(made == converted(&p.path("a.tif"), &name, &options), "{options}: other bytes");
        assert_eq!(p.s.borrow().model.save_as.key, f.key);
        std::fs::remove_file(p.path(&name)).unwrap();
    }
    p.dir.has(&["a.tif", "b.tif"]);
    p.end();
}

/// A JPEG goes into a PDF as it is while the quality is the format's own; with
/// another it is written anew.
#[test]
fn a_jpeg_stays_as_it_is_in_a_pdf() {
    let p = program("pdf");
    p.export("j.jpg", "jpeg");
    p.wait();
    let jpeg = std::fs::read(p.path("j.jpg")).unwrap();
    p.v().app(|a| a.open_path(p.path("j.jpg"), crate::viewer::opener::Trigger::Open));
    p.v().until_shown("j.jpg");
    let holds = |name: &str| std::fs::read(p.path(name)).unwrap().windows(4096).step_by(1).any(|w| w == &jpeg[jpeg.len() - 4096..]);
    p.export("1.pdf", "pdf");
    p.wait();
    assert!(holds("1.pdf"));
    p.s.borrow_mut().model.keep_quality(format("pdf"), 50, false);
    p.export("2.pdf", "pdf");
    p.wait();
    assert!(!holds("2.pdf"));
    p.end();
}

/// The picture's file is another one by now, of the same size too: what is saved is
/// the one that is shown.
#[test]
fn what_is_shown_is_saved_though_its_file_is_another() {
    let p = program("another");
    p.export("j.jpg", "jpeg");
    p.wait();
    p.v().app(|a| a.open_path(p.path("j.jpg"), crate::viewer::opener::Trigger::Open));
    p.v().until_shown("j.jpg");
    let pdf = |name: &str| {
        p.export(name, "pdf");
        p.wait();
        assert!(p.state().result && p.boxes().is_empty(), "{}", p.line());
        std::fs::read(p.path(name)).unwrap()
    };
    std::fs::rename(p.path("j.jpg"), p.path("before.jpg")).unwrap();
    let shown = pdf("1.pdf");
    std::thread::sleep(Duration::from_millis(40));
    let (w, h) = (1200usize, 800usize);
    let grey = vec![90; w * h * 3];
    let v = export::geometry::View { data: &grey, stride: w * 3, w: w as u32, h: h as u32 };
    let never = std::sync::atomic::AtomicI32::new(0);
    export::jpeg::write(&p.path("j.jpg"), &v, 90, (2, 2), None, 300.0, 2, &never).unwrap();
    assert!(pdf("2.pdf") == shown, "a picture that isn't the one on the screen");
    p.end();
}

// --------------------------------------------- over a picture that is read ahead

/// Where the viewer may have the file `b.tif` when another picture is saved over it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Has {
    /// The next one, read ahead and shown straight from its file.
    Next,
    /// It is being read.
    Reading,
    /// It was shown just before.
    Before,
}

/// A save over the next picture, or the one before, which the viewer itself has open:
/// it isn't "open in another program". Afterwards the new one is read ahead.
#[test]
fn over_a_picture_that_is_read_ahead() {
    let mut done = vec![];
    for has in [Has::Next, Has::Reading, Has::Before] {
        // (On a weak PC none is kept of those shown before.)
        if has == Has::Before && crate::viewer::cache::weak_pc() {
            continue;
        }
        let p = program(&format!("ahead-{has:?}"));
        let cache = p.with_cache();
        let ready = || cache.report().entries.iter().any(|e| e.0.ends_with("b.tif") && e.2.is_some());
        let read_ahead = || {
            p.v().app(|a| {
                a.page_key = Some(1);
                a.start_prefetch();
            });
        };
        match has {
            Has::Next => {
                read_ahead();
                p.until("b.tif read ahead", |_| ready());
            }
            Has::Reading => {
                cache.set_delay(500);
                read_ahead();
                p.until("b.tif being read", |_| cache.report().inflight.is_some_and(|f| f.0.ends_with("b.tif")));
            }
            Has::Before => {
                for name in ["b.tif", "a.tif"] {
                    assert!(key(p.win(), if name == "b.tif" { Key::PageDown } else { Key::PageUp }, NONE, false));
                    p.v().until_shown(name);
                    p.until("the other read ahead", |_| cache.report().entries.iter().any(|e| !e.0.ends_with(name) && e.2.is_some()));
                }
                assert!(ready() && cache.report().stats.hits >= 1);
            }
        }
        // (It can't be replaced under the viewer: else there is nothing to see here.)
        if cfg!(windows) && has != Has::Reading {
            assert!(std::fs::rename(p.path("b.tif"), p.path("b.tif")).is_err() || std::fs::remove_file(p.path("b.tif")).is_err());
        }
        let before = std::fs::read(p.path("b.tif")).unwrap();
        let made = cache.report().stats.made;
        p.export("b.tif", "tiff");
        cache.set_delay(0);
        p.wait();
        assert_eq!(p.boxes(), [""; 0], "{has:?}");
        assert!(p.line().starts_with("Saved b.tif") && std::fs::read(p.path("b.tif")).unwrap() != before, "{has:?}: {}", p.line());
        p.until("the new one read ahead", |_| ready());
        assert!(cache.report().stats.made > made, "{has:?}");
        assert!(key(p.win(), Key::PageDown, NONE, false));
        p.v().until_shown("b.tif");
        let shown = p.v().app(|a| a.picture.as_ref().map(|p| (p.store.header().width, p.store.header().height)));
        assert_eq!(shown, Some((1200, 800)), "{has:?}: what was there before");
        p.dir.has(&["a.tif", "b.tif"]);
        p.end();
        done.push(has);
    }
    println!("over a picture that was {done:?}");
}

/// Given up while the viewer's own hold on the file is still being let go of: at once,
/// and the file stays; it is read ahead as before.
#[test]
fn given_up_before_a_picture_is_let_go_of() {
    let p = program("ahead-stop");
    let cache = p.with_cache();
    cache.set_delay(3000);
    let before = std::fs::read(p.path("b.tif")).unwrap();
    p.v().app(|a| {
        a.page_key = Some(1);
        a.start_prefetch();
    });
    p.until("b.tif being read", |_| cache.report().inflight.is_some());
    p.export("b.tif", "tiff");
    p.win().run(Duration::from_millis(100), || false);
    assert!(p.saving(), "{}", p.line());
    let began = Instant::now();
    assert!(p.escape());
    p.wait();
    assert!(began.elapsed() < Duration::from_secs(2), "{:?}", began.elapsed());
    assert_eq!((p.line().as_str(), p.boxes().len()), (words::CANCELLED, 0));
    assert!(std::fs::read(p.path("b.tif")).unwrap() == before);
    cache.set_delay(0);
    p.until("b.tif read ahead", |_| cache.report().entries.iter().any(|e| e.0.ends_with("b.tif") && e.2.is_some()));
    p.end();
}

// ------------------------------------------------------------------- given up

/// Esc, and the panel's button, at many moments of a save in each format: it says
/// so, nothing is left, and a file that was there before is as it was.
#[test]
fn it_is_cancelled_at_any_moment() {
    let p = slow("cancel");
    let mut stopped = 0;
    for (n, f) in offered().into_iter().filter(|f| f.key != "ico").enumerate() {
        let name = format!("x{}", f.ext);
        for (k, from) in [0, 3, 35, 80].into_iter().enumerate() {
            let before = (k == 1).then(|| std::fs::write(p.path(&name), b"another file of the user's").unwrap());
            p.answer(Answer::File { path: p.path(&name), filter: 0 });
            p.s.borrow_mut().model.format = f;
            assert!(key(p.win(), Key::Char('e'), CTRL, false));
            let at = |s: &mut Small| !s.saver.busy() || matches!(s.saver.state().progress, Progress::Percent(p) if p >= from);
            p.until("it is so far", |s| matches!(s.saver.step, Step::Saves(..)) && at(s) || s.saver.state().result);
            if p.saving() {
                assert!(if (n + k) % 2 == 0 { p.escape() } else { key(p.win(), Key::Char('c'), CTRL, false) });
                assert!(p.line() == words::cancelling(Some(&stopped_words(f))) || !p.saving());
                // Again changes nothing.
                p.escape();
            }
            p.wait();
            p.bar_only_rises();
            assert_eq!(p.boxes(), [""; 0]);
            let state = p.state();
            if state.result {
                // It was quicker than the key, as JPEG XL never is.
                assert_ne!(f.key, "jxl");
                assert!(p.line().starts_with(&format!("Saved {name}")), "{}", p.line());
                p.s.borrow_mut().saver.result = None;
                std::fs::remove_file(p.path(&name)).unwrap();
            } else {
                stopped += 1;
                assert_eq!((p.line().as_str(), state), (words::CANCELLED, State::default()));
                if before.is_some() {
                    assert_eq!(std::fs::read(p.path(&name)).unwrap(), b"another file of the user's");
                    std::fs::remove_file(p.path(&name)).unwrap();
                }
            }
            p.dir.has(&["a.tif", "b.tif"]);
        }
    }
    println!("{stopped} saves stopped");
    assert!(stopped >= 20);
    // Not saving, Esc is the viewer's own again.
    assert!(!p.s.borrow().saver.busy());
    p.end();
}

/// The time that is told is that of the whole save, by every writer.
#[test]
fn the_time_it_took() {
    let dir = Folder::new("time");
    std::fs::write(dir.0.join("a.tif"), tiff(1600, 1200, 8, None, photo)).unwrap();
    let store = Arc::new(Store::open(&dir.0.join("a.tif"), Budget::now()).unwrap());
    let frame = Arc::new(store.load_frame().unwrap().0);
    let win = Win::open((900, 640), 96);
    for f in offered() {
        let out = dir.0.join(format!("x{}", f.ext));
        let job = Job { store: store.clone(), frame: frame.clone(), req: Request::new(f), out, ahead: None };
        let saving = Saving::start(win, job, None).unwrap();
        let mut end = None;
        while end.is_none() {
            std::thread::sleep(Duration::from_millis(1));
            end = saving.end();
        }
        let Some(End::Saved(saved)) = end else { panic!("{}: {end:?}", f.key) };
        let wrote = saved.phases.encode_ms.expect("the writing is timed");
        assert!(wrote > 0.0 && saved.seconds * 1e3 >= wrote, "{}: {} s, and {wrote} ms of writing", f.key, saved.seconds);
    }
}

/// While a file is saved the window's thread goes before the save's; not any more
/// after its end, whichever it is.
#[cfg(windows)]
#[test]
fn the_window_goes_first() {
    let first = os::win::comes_first;
    let p = slow("first");
    for stop in [false, true] {
        assert!(!first());
        p.export("x.png", "png");
        p.until("it is saved", |s| matches!(s.saver.step, Step::Saves(..)));
        assert!(first());
        if stop {
            p.escape();
        }
        p.wait();
        assert!(!first());
    }
    // With few CPUs what is drawn meanwhile is drawn without helpers, and with them
    // again afterwards. (Other tests may be saving too: not for ever.)
    let few = Saving { shared: Arc::default(), thread: None, _ahead: Ahead::on(Some(2)) };
    assert!(render::is_alone() > 0);
    drop(few);
    let limit = Instant::now() + Duration::from_secs(60);
    while render::is_alone() > 0 {
        assert!(Instant::now() < limit, "still drawn without helpers");
        std::thread::sleep(Duration::from_millis(1));
    }
    // Two at a time, as the panel's and a preview's could be.
    let one = Ahead::new();
    let two = Ahead::new();
    drop(one);
    assert!(first());
    drop(two);
    assert!(!first());
    p.end();
}

fn stopped_words(f: &SaveFormat) -> SaveFormat {
    SaveFormat { can_cancel: true, ..*f }
}

/// A save that waits for the picture's load: nobody knows how far it is; given up,
/// the load goes on, for it is the window's.
#[test]
fn the_picture_is_still_being_loaded() {
    let dir = Folder::new("loading");
    std::fs::write(dir.0.join("a.tif"), tiff(1200, 800, 8, None, photo)).unwrap();
    let mut b = Bench::new();
    b.saver.begin = Saving::start;
    b.saver.room = |_| None;
    b.model.format = format("png");
    for stop in [true, false] {
        b.open(&dir.0.join("a.tif"));
        b.win.seen(|s| s.answers.push_back(Answer::File { path: dir.0.join("x.png"), filter: 0 }));
        b.call(|s, m, c, d| s.export(m, c, d));
        std::thread::sleep(Duration::from_millis(60));
        b.call(|s, m, _, d| s.tick(m, d));
        assert_eq!(b.saver.state(), State { busy: true, progress: Progress::Unknown, result: false });
        let (store, frame) = b.picture.clone().unwrap();
        let mut load = None;
        if stop {
            b.call(|s, _, _, d| assert_eq!(s.escape(d), Took::Yes));
        } else {
            load = Some(store.clone().start(frame.clone()));
        }
        let began = Instant::now();
        while b.saver.busy() {
            assert!(began.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(1));
            b.call(|s, m, _, d| s.tick(m, d));
        }
        assert_eq!(b.saver.state().result, !stop);
        assert!(!store.status().cancelled());
        load.map(|l| l.join().unwrap());
        dir.has(if stop { &["a.tif"] } else { &["a.tif", "x.png"] });
    }
    // The line of the save isn't given away to the viewer's "Loaded ...".
    b.saver.step = Step::None;
    assert_eq!(b.saver.hint(), None);
}

// -------------------------------------------------------------- it can't be saved

/// What can go wrong with the target, and the words for it. What was there stays.
#[test]
fn a_target_that_cannot_be_written() {
    let p = program("target");
    let failed = |name: &str| {
        assert_eq!(p.line(), words::not_saved(name));
        let boxes = p.boxes();
        assert!(boxes.len() == 1 && boxes[0].starts_with(&format!("Couldn't save {name}:\n")), "{boxes:?}");
        println!("{:?}", boxes[0]);
        assert_eq!(p.state(), State::default());
    };
    // Read-only.
    std::fs::write(p.path("only.png"), b"before").unwrap();
    let read_only = |on: bool| {
        let mut to = std::fs::metadata(p.path("only.png")).unwrap().permissions();
        to.set_readonly(on);
        std::fs::set_permissions(p.path("only.png"), to).unwrap();
    };
    read_only(true);
    if cfg!(windows) || std::fs::OpenOptions::new().write(true).open(p.path("only.png")).is_err() {
        // (root writes it all the same)
        p.export("only.png", "png");
        p.wait();
        failed("only.png");
        assert_eq!(std::fs::read(p.path("only.png")).unwrap(), b"before");
    } else {
        println!("a read-only file, as this user is root: skipped");
    }
    read_only(false);
    std::fs::remove_file(p.path("only.png")).unwrap();
    // In use by another program that shares nothing of it.
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::write(p.path("used.jpg"), b"before").unwrap();
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(p.path("used.jpg")).unwrap();
        p.export("used.jpg", "jpeg");
        p.wait();
        failed("used.jpg");
        drop(held);
        assert_eq!(std::fs::read(p.path("used.jpg")).unwrap(), b"before");
        // Free again, it can be.
        p.export("used.jpg", "jpeg");
        p.wait();
        assert!(p.state().result && p.boxes().is_empty());
        std::fs::remove_file(p.path("used.jpg")).unwrap();
        p.s.borrow_mut().saver.result = None;
        p.s.borrow_mut().saver.shown = Progress::Over;
    }
    // A folder where the file should be, and no folder where it should lie.
    std::fs::create_dir(p.path("folder.png")).unwrap();
    p.export("folder.png", "png");
    p.wait();
    failed("folder.png");
    std::fs::remove_dir(p.path("folder.png")).unwrap();
    p.export("gone/x.png", "png");
    p.wait();
    failed("x.png");
    // The disk is full in the middle of it.
    p.s.borrow_mut().saver.begin = |win, job, _| {
        ENDS.set(Some(full_disk()));
        no_saving(win, job, None)
    };
    p.export("full.png", "png");
    p.wait();
    failed("full.png");
    p.dir.has(&["a.tif", "b.tif"]);
    p.end();
}

/// A disk that is truly full: only on Linux, with a small one at `DFV_SMALL_DISK`
/// (`mount -t tmpfs -o size=2m`).
#[test]
fn a_disk_that_is_full() {
    let Some(disk) = std::env::var_os("DFV_SMALL_DISK").map(PathBuf::from) else { return };
    let p = slow("full");
    for f in offered().into_iter().filter(|f| f.key != "ico") {
        p.s.borrow_mut().model.format = f;
        p.answer(Answer::File { path: disk.join(format!("x{}", f.ext)), filter: 0 });
        p.key('e');
        p.wait();
        let boxes = p.boxes();
        assert!(boxes.len() == 1 && p.line().ends_with("was not saved."), "{}: {boxes:?}, {}", f.key, p.line());
        println!("{:?}", boxes[0]);
        assert_eq!(std::fs::read_dir(&disk).unwrap().count(), 0);
    }
    // It is told before, too.
    p.s.borrow_mut().saver.room = sys::disk_left;
    p.export("y.png", "png");
    p.wait();
    p.answer(Answer::File { path: disk.join("x.png"), filter: 0 });
    p.key('e');
    p.wait();
    assert_eq!(p.line(), words::CANCELLED);
    p.end();
}

/// The folder goes while the file is written, if the system lets it: refused or
/// saved, but never half.
#[test]
fn a_folder_that_vanishes() {
    let p = slow("vanishes");
    let sub = p.path("sub");
    std::fs::create_dir(&sub).unwrap();
    // (A PNG of it takes 20 ms on a fast PC, and is over before a tenth of it is seen.)
    p.export("sub/x.jxl", "jxl");
    p.until("a tenth of it", |s| matches!(s.saver.state().progress, Progress::Percent(10..)));
    let progress = p.state().progress;
    assert!(matches!(progress, Progress::Percent(10..=99)), "the save is over already: {progress:?}");
    let gone = std::fs::remove_dir_all(&sub).is_ok();
    p.wait();
    if p.state().result {
        assert!(sub.join("x.jxl").exists());
        assert_eq!(std::fs::read_dir(&sub).unwrap().count(), 1);
    } else {
        assert_eq!((p.line(), p.boxes().len()), (words::not_saved("x.jxl"), 1));
        assert!(!sub.exists() || std::fs::read_dir(&sub).unwrap().count() == 0);
    }
    println!("at {progress:?} the folder could be removed: {gone}; saved: {}", p.state().result);
    p.end();
}

/// Too little room is told before the work, and is the user's to decide.
#[test]
fn too_little_room() {
    let p = program("room");
    p.s.borrow_mut().saver.room = |_| Some(2_000_000);
    p.s.borrow_mut().model.format = format("png");
    for (answer, saved) in [(Answer::No, false), (Answer::Cancelled, false), (Answer::Yes, true)] {
        p.answer(Answer::File { path: p.path("x.png"), filter: 0 });
        p.answer(answer);
        p.key('e');
        p.wait();
        assert_eq!(p.boxes(), [words::little_room("x.png", 1200 * 800 * 3, 2_000_000)]);
        assert_eq!((p.state().result, p.line().starts_with("Saved x.png")), (saved, saved));
        assert!(saved || p.line() == words::CANCELLED);
    }
    // A JPEG of it is not half as large: no question.
    p.export("x.jpg", "jpeg");
    p.wait();
    assert_eq!(p.boxes(), [""; 0]);
    p.dir.has(&["a.tif", "b.tif", "x.jpg", "x.png"]);
    p.end();
}

/// The room a file is said to need is no less than it takes, and not absurdly more.
#[test]
fn the_room_a_file_needs() {
    let p = program("most");
    for f in offered() {
        for quality in [f.quality, 100] {
            let mut req = Request::new(f);
            req.quality = Some(quality).filter(|_| f.quality != 0);
            for lossless in [false, f.lossless] {
                req.lossless = lossless;
                p.s.borrow_mut().model.keep_quality(f, quality, lossless);
                p.export("x", f.key);
                p.wait();
                let took = std::fs::metadata(p.path(&format!("x{}", f.ext))).unwrap().len();
                let most = most(&req, (1200, 800));
                println!("{} {quality} {lossless}: {took} of {most}", f.key);
                assert!(took <= most + 8192, "{}: {took} of {most}", f.key);
                std::fs::remove_file(p.path(&format!("x{}", f.ext))).unwrap();
            }
        }
    }
    p.end();
}

/// The picture's own file is never the target, however it is written.
#[test]
fn never_over_the_picture_itself() {
    let p = program("itself");
    let before = std::fs::read(p.path("a.tif")).unwrap();
    let mut names: Vec<PathBuf> = vec![p.path("a.tif"), p.path(".").join("a.tif"), p.path("sub").join("..").join("a.tif")];
    std::fs::create_dir(p.path("sub")).unwrap();
    if cfg!(any(windows, target_os = "macos")) {
        names.push(p.path("A.TIF"));
    }
    if cfg!(windows) {
        names.push(PathBuf::from(format!(r"\\?\{}", p.path("a.tif").display())));
    }
    // By another way to the same folder.
    let link = p.path("link");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let made = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(&link).arg(&p.dir.0).creation_flags(0x0800_0000).output();
        assert!(made.unwrap().status.success());
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(&p.dir.0, &link).unwrap();
    names.push(link.join("a.tif"));
    // By a share of this PC, if it has one that can be had: no name in it says so.
    #[cfg(windows)]
    {
        let own = p.path("a.tif").to_string_lossy().replacen(':', "$", 1);
        let shared = PathBuf::from(format!(r"\\localhost\{own}"));
        println!("by a share: {}", shared.exists());
        names.extend(Some(shared).filter(|p| p.exists()));
    }
    // By another name of the file's own.
    std::fs::hard_link(p.path("a.tif"), p.path("sub").join("c.tif")).unwrap();
    names.push(p.path("sub").join("c.tif"));
    for name in names {
        for road in ['e', 's'] {
            p.s.borrow_mut().model.format = format("tiff");
            p.answer(Answer::File { path: name.clone(), filter: 0 });
            p.key(road);
            p.wait();
            assert_eq!(p.boxes(), [words::OVERWRITE], "{road}: {}", name.display());
            assert_eq!(p.state(), State::default());
        }
    }
    // A copy of it is another file.
    std::fs::copy(p.path("a.tif"), p.path("b.tif")).unwrap();
    p.export("b.tif", "tiff");
    p.wait();
    assert!(p.state().result && p.boxes().is_empty());
    assert!(std::fs::read(p.path("a.tif")).unwrap() == before);
    let _ = std::fs::remove_dir(&link).or_else(|_| std::fs::remove_file(&link));
    p.dir.has(&["a.tif", "b.tif", "sub"]);
    p.end();
}

/// An ending that was added makes it another file's name: that is asked about.
#[test]
fn a_name_that_gets_an_ending() {
    let p = program("ending");
    std::fs::write(p.path("x.png"), b"before").unwrap();
    p.s.borrow_mut().model.format = format("png");
    for (road, answer, saved) in [('e', Answer::No, false), ('s', Answer::Cancelled, false), ('e', Answer::Yes, true), ('s', Answer::Yes, true)] {
        std::fs::write(p.path("x.png"), b"before").unwrap();
        p.answer(p.file("x", "png"));
        p.answer(answer);
        p.key(road);
        p.wait();
        assert_eq!(p.boxes(), [words::replace("x.png")]);
        assert_eq!(std::fs::read(p.path("x.png")).unwrap() != b"before", saved);
    }
    // Typed whole, the system's dialog has asked.
    p.answer(p.file("x.png", "png"));
    p.key('e');
    p.wait();
    assert_eq!(p.boxes(), [""; 0]);
    p.end();
}

/// A Linux desktop whose dialog leaves the name as it was when another format is
/// picked in it (GTK's): the picture is saved in that format, under its ending. (The
/// desktop is the tests' own, `os/dialogs/desktop.rs`.)
#[cfg(target_os = "linux")]
#[test]
fn another_format_is_picked_in_the_portals_dialog() {
    use crate::viewer::os::dialogs::desktop::{Desktop, Does, ALL};
    let Some(desk) = Desktop::start("save", ALL) else { return };
    let p = program("portal");
    p.win().seen(|s| s.real = true);
    p.s.borrow_mut().model.save_as = format("png");
    let at = |key: &str| offered().iter().position(|f| f.key == key).unwrap();
    for (name, key, makes, begins) in [("x.png", "tiff", "x.tif", &b"II"[..]), ("y.png", "png", "y.png", &b"\x89PNG"[..]), ("z", "bmp", "z.bmp", &b"BM"[..])] {
        p.s.borrow_mut().model.save_as = format("png");
        desk.next(Duration::ZERO, Does::As(name.into(), at(key)));
        p.key('s');
        p.until("its end", |s| s.saver.result.as_ref().is_some_and(|r| r.ends_with(makes)));
        p.wait();
        assert!(std::fs::read(p.path(makes)).unwrap().starts_with(begins), "{makes}");
        assert_eq!(desk.state().got.pop().unwrap().name.as_deref(), Some("a.png"));
    }
    p.dir.has(&["a.tif", "b.tif", "x.tif", "y.png", "z.bmp"]);
    p.end();
}

/// `tiff` with an XMP block that names a place and a camera.
fn with_details(mut t: Vec<u8>) -> Vec<u8> {
    let xmp = br#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:exif="http://ns.adobe.com/exif/1.0/" xmlns:tiff="http://ns.adobe.com/tiff/1.0/" exif:GPSLatitude="35,8.964N" tiff:Model="Testkamera"/></rdf:RDF></x:xmpmeta>"#;
    let count = u16::from_le_bytes([t[8], t[9]]) as usize;
    let mut tags: Vec<Vec<u8>> = t[10..10 + 12 * count].chunks(12).map(<[u8]>::to_vec).collect();
    let xmp_at = t.len() as u32;
    tags.push([&700u16.to_le_bytes()[..], &1u16.to_le_bytes(), &(xmp.len() as u32).to_le_bytes(), &xmp_at.to_le_bytes()].concat());
    tags.sort_by_key(|e| u16::from_le_bytes([e[0], e[1]]));
    t.extend(xmp);
    t.resize(t.len().next_multiple_of(2), 0);
    let at = (t.len() as u32).to_le_bytes();
    t[4..8].copy_from_slice(&at);
    t.extend((tags.len() as u16).to_le_bytes());
    t.extend(tags.concat());
    t.extend([0; 4]);
    t
}

/// The panel's two ticks reach the file.
#[test]
fn what_is_ticked_is_not_in_the_file() {
    let p = program_with("details", with_details(tiff(300, 200, 8, None, photo)));
    let has = |file: &str, what: &str| std::fs::read(p.path(file)).unwrap().windows(what.len()).any(|w| w == what.as_bytes());
    for (location, all) in [(false, false), (true, false), (false, true), (true, true)] {
        {
            let mut s = p.s.borrow_mut();
            (s.model.no_location, s.model.no_details) = (location, all);
        }
        for (key, end) in [("jpeg", "jpg"), ("webp", "webp"), ("tiff", "tif")] {
            let name = format!("{key}-{location}-{all}.{end}");
            p.export(&name, key);
            p.wait();
            assert_eq!(has(&name, "35,8.964N"), !location && !all, "the place in {name}");
            assert_eq!(has(&name, "Testkamera"), !all, "the camera in {name}");
        }
    }
    p.end();
}

// ------------------------------------------------------------ closing the window

/// The window's close button during a save: each answer, with what is said, what
/// becomes of the file and of the window.
#[test]
fn the_window_is_closed_during_a_save() {
    for (button, name) in [(close::FINISH, "finish"), (close::STOP, "stop"), (close::KEEP, "keep")] {
        // (On a busy PC the save may be over before the hand has had its turn.)
        tries::tried(name, 4, || {
            let p = slow(&format!("close-{name}"));
            let done = closed_during_a_save(&p, button);
            p.end();
            done
        });
    }
}

/// An error: the save was over too soon.
fn closed_during_a_save(p: &Program, button: Id) -> Result<(), tries::Miss> {
    let goes_on = || if p.saving() { Ok(()) } else { Err(tries::raced(format!("not saving: {}", p.line()))) };
    p.export("x.png", "png");
    goes_on()?;
    p.win().close();
    p.quiet();
    goes_on()?;
    let first = p.dialog().expect("it asks");
    // Once more: the same question, in front.
    first.borrow().window().seen(|s| s.in_front = false);
    p.win().close();
    p.quiet();
    // (The save goes on meanwhile.)
    goes_on()?;
    assert!(Rc::ptr_eq(&first, &p.dialog().unwrap()) && first.borrow().window().is_front());
    p.click(button);
    match button {
        close::FINISH => {
            if p.win().seen(|s| s.closed) {
                return Err(tries::raced("saved as it was clicked"));
            }
            assert_eq!(p.line(), "Saving x.png\u{2026}  The window closes when it is saved.");
            p.until("it closes", |_| p.win().seen(|s| s.closed));
            p.dir.has(&["a.tif", "b.tif", "x.png"]);
        }
        close::STOP => {
            p.until("it closes", |_| p.win().seen(|s| s.closed));
            p.dir.has(&["a.tif", "b.tif"]);
        }
        _ => {
            goes_on()?;
            assert_eq!(p.line(), words::saving("x.png", &stopped_words(format("png"))));
            p.wait();
            assert!(!p.win().seen(|s| s.closed) && p.line().starts_with("Saved x.png"));
            // Now nothing is in the way.
            p.win().close();
            p.quiet();
            assert!(p.win().seen(|s| s.closed));
        }
    }
    Ok(())
}

/// The save ends while it is asked: the question stays, and then counts at once.
#[test]
fn the_save_ends_before_the_answer() {
    for (button, closes) in [(close::FINISH, true), (close::STOP, true), (close::KEEP, false)] {
        let p = program(&format!("late-{button}"));
        p.export("x.png", "png");
        // (Small as it is, it may be over by now.)
        let s = p.s.clone();
        p.win().close();
        p.quiet();
        if p.dialog().is_some() {
            p.until("the save's end", |s| matches!(s.saver.step, Step::None));
            p.quiet();
            assert!(p.line().starts_with("Saved x.png") && !p.win().seen(|s| s.closed));
            assert_eq!(p.question(), ["x.png is saved now.", "The window can be closed."]);
            p.click(button);
            assert_eq!(p.win().seen(|s| s.closed), closes);
        } else {
            assert!(!s.borrow().saver.busy());
        }
        p.dir.has(&["a.tif", "b.tif", "x.png"]);
        p.end();
    }
}

/// It ends with an error, before or after the answer: the user is told, and then the
/// window goes if the save was to be stopped, and stays if it was to be finished. (The
/// system's box runs the window's messages itself: nothing that is to close the window
/// may get lost in it.)
#[test]
fn it_is_to_close_and_fails() {
    for button in [close::FINISH, close::STOP, close::KEEP] {
        let p = program(&format!("fails-{button}"));
        p.s.borrow_mut().saver.begin = held_saving;
        p.export("x.png", "png");
        p.win().close();
        p.quiet();
        assert_eq!(p.question()[0], "x.png is still being saved.");
        p.click(button);
        assert!(p.saving() && !p.win().seen(|s| s.closed));
        let closes = button == close::STOP;
        ends(full_disk());
        p.quiet();
        let boxes = p.boxes();
        assert!(boxes.len() == 1 && boxes[0].starts_with("Couldn't save x.png:\n"), "{boxes:?}");
        assert_eq!((p.line(), p.win().seen(|s| s.closed)), (if closes { "closed".into() } else { words::not_saved("x.png") }, closes));
        // Another end of it closes the window as well, and nothing is left of the wish.
        if !closes {
            p.export("x.png", "png");
            ends(full_disk());
            p.quiet();
            assert!(!p.win().seen(|s| s.closed) && p.boxes().len() == 1);
        }
        p.end();
    }
}

/// It fails, or is given up, while it is asked whether to close: there is nothing to
/// ask any more, and the window stays. Too little room is asked about instead.
#[test]
fn it_fails_before_the_answer() {
    let p = program("fails-first");
    p.s.borrow_mut().saver.begin = held_saving;
    let ask = || {
        p.export("x.png", "png");
        p.win().close();
        p.quiet();
        p.dialog().expect("it asks").borrow().window()
    };
    let stays = |asked: Win, line: String, boxes: usize| {
        p.until("the question gone", |_| asked.seen(|s| s.closed));
        p.quiet();
        assert_eq!((p.line(), p.boxes().len()), (line, boxes));
        assert!(!p.win().seen(|s| s.closed) && !p.s.borrow().saver.busy());
    };
    let asked = ask();
    ends(full_disk());
    stays(asked, words::not_saved("x.png"), 1);
    let asked = ask();
    ends(End::Refused(Refusal::Cancelled));
    stays(asked, words::CANCELLED.into(), 0);
    let asked = ask();
    p.answer(Answer::No);
    ends(End::NoRoom { most: 2, left: 1 });
    stays(asked, words::CANCELLED.into(), 1);
    // "Stop" is clicked, and its window just about to go: it counts.
    let asked = ask();
    let r = p.dialog().unwrap().borrow().tree().node(close::STOP).unwrap().rect;
    for what in [Pointer::Press, Pointer::Release] {
        asked.hear(Event::Pointer { what, x: r.x + 6, y: r.y + r.h / 2, mods: NONE });
    }
    let (win, shared) = HELD.take().unwrap();
    *lock(&shared.end) = Some(full_disk());
    message(win, Msg::Tool);
    p.quiet();
    assert!(p.win().seen(|s| s.closed));
    p.end();
}

/// "Finish", and then it can't be saved: the user is told, and the window stays.
#[test]
fn it_was_to_finish_and_fails() {
    let p = slow("finish-fails");
    std::fs::create_dir(p.path("x.png")).unwrap();
    p.export("x.png", "png");
    if p.saving() {
        p.win().close();
        p.quiet();
        if p.dialog().is_some() && p.saving() {
            p.click(close::FINISH);
        }
    }
    p.until("the end", |s| matches!(s.saver.step, Step::None));
    p.quiet();
    assert_eq!((p.boxes().len(), p.line()), (1, words::not_saved("x.png")));
    assert!(!p.win().seen(|s| s.closed));
    std::fs::remove_dir(p.path("x.png")).unwrap();
    p.end();
}

/// The options are open: the window doesn't close, they come to the front.
#[test]
fn closing_with_the_options_open() {
    let p = program("close-options");
    p.answer(p.file("x.jpg", "jpeg"));
    p.key('s');
    let options = p.dialog().unwrap();
    options.borrow().window().seen(|s| s.in_front = false);
    p.win().close();
    p.quiet();
    assert!(!p.win().seen(|s| s.closed) && options.borrow().window().is_front());
    p.click(id::CANCEL);
    assert!(!p.s.borrow().saver.busy());
    p.win().close();
    p.quiet();
    assert!(p.win().seen(|s| s.closed));
    p.dir.has(&["a.tif", "b.tif"]);
    p.end();
}

/// The program ends in the middle of it, with nobody asked: the thread is stopped
/// and what it wrote goes. With a box open that goes too.
#[test]
fn the_program_ends() {
    for f in offered().into_iter().filter(|f| f.key != "ico") {
        tries::within(f.key, Duration::from_secs(5), 4, || {
            let p = slow(&format!("ends-{}", f.key));
            p.export(&format!("x{}", f.ext), f.key);
            p.until("a little of it", |s| !matches!(s.saver.state().progress, Progress::Percent(0..3)));
            let dir = Folder(p.dir.0.clone());
            let began = Instant::now();
            std::mem::forget(p.dir);
            // (The viewer, and with it the tool, goes here; the test's hand with it.)
            drop(p.v);
            drop(p.s);
            let took = began.elapsed();
            println!("{}: ended in {took:?}", f.key);
            let names = dir.names();
            // (A quick one may have come to its end first; JPEG XL takes seconds.)
            let whole = ["a.tif".into(), "b.tif".into(), format!("x{}", f.ext)];
            // (One that takes too long for the window is left to itself, with what it wrote.)
            assert!(took >= Duration::from_secs(5) || names == whole[..2] || f.key != "jxl" && names == whole, "{names:?}");
            Some(took)
        });
    }
    let p = program("ends-box");
    p.answer(p.file("x.jpg", "jpeg"));
    p.key('s');
    let win = p.dialog().unwrap().borrow().window();
    drop(p.v);
    drop(p.s);
    assert!(win.seen(|s| s.posted.iter().any(|m| matches!(m, crate::viewer::os::null::Posted::Close))));
}

// ----------------------------------------------------- the picture and the window

/// While it saves no other picture is opened, by no road; then it is, and the
/// finished file is no longer this picture's.
#[test]
fn another_picture_meanwhile() {
    let p = slow("other");
    p.export("x.png", "png");
    assert!(p.saving());
    let there = || p.v().app(|a| (a.pending_path.is_some(), a.picture.as_ref().unwrap().store.header().path.clone()));
    key(p.win(), Key::PageDown, NONE, false);
    assert!(!there().0);
    dropped(vec![p.path("b.tif")]);
    assert!(!there().0);
    // Export and Save as once more: nothing.
    p.key('e');
    p.key('s');
    assert!(p.asked().iter().filter(|a| matches!(a, Ask::Save { .. })).count() == 1);
    p.wait();
    assert_eq!(p.state(), State { busy: false, progress: Progress::Percent(100), result: true });
    assert_eq!(there(), (false, p.path("a.tif")));
    // While the next one is being opened none can be begun.
    p.asked();
    key(p.win(), Key::PageDown, NONE, false);
    assert!(there().0);
    for road in ['e', 's'] {
        key(p.win(), Key::Char(road), CTRL, false);
        assert!(!p.s.borrow().saver.busy() && p.asked().is_empty());
    }
    p.v().until_shown("b.tif");
    assert_eq!(p.state(), State::default());
    p.end();
}

/// The picture is a RAW file's JPEG: first the real one is asked for, and it goes
/// on by itself when that is there.
#[test]
fn a_raw_files_stand_in() {
    let dir = Folder::new("raw");
    for name in ["a.tif", "b.tif"] {
        std::fs::write(dir.0.join(name), tiff(30, 20, 8, None, photo)).unwrap();
    }
    let begin = |b: &mut Bench, road: char| match road {
        'e' => b.call(|s, m, c, d| s.export(m, c, d)),
        _ => b.call(|s, m, _, d| s.save_as(m, d)),
    };
    let news = |b: &mut Bench, news: News| b.call(|s, m, c, d| s.news(news, m, c, d));
    for (road, says, title) in [('e', "Opening Export once the RAW data is in\u{2026}", "Export"), ('s', SAVE_AS_WAITS_FOR_RAW, "Save as")] {
        let mut b = Bench::new();
        let titles = |b: &Bench| b.asked().into_iter().map(|a| if let Ask::Save { title, .. } = a { title } else { panic!("{a:?}") }).collect::<Vec<_>>();
        // The real one comes.
        b.open(&dir.0.join("a.tif"));
        b.stand_in = StandIn::ForNow;
        news(&mut b, News::Picture);
        begin(&mut b, road);
        assert!(b.real && b.said == [says] && titles(&b).is_empty());
        assert!(!b.saver.busy(), "another picture may be opened");
        news(&mut b, News::Loaded);
        assert!(titles(&b).is_empty());
        b.stand_in = StandIn::No;
        news(&mut b, News::Picture);
        assert_eq!(titles(&b), [title]);
        assert!(BEGUN.take().is_empty());
        // It can't be had: what there is, then.
        b.stand_in = StandIn::ForNow;
        begin(&mut b, road);
        b.stand_in = StandIn::ForGood;
        news(&mut b, News::StandIn);
        assert_eq!(titles(&b), [title]);
        begin(&mut b, road);
        assert_eq!(titles(&b), [title], "and at once from then on");
        // Another file, Esc, or the window's close: it is off.
        b.stand_in = StandIn::ForNow;
        begin(&mut b, road);
        b.call(|s, _, _, d| assert_eq!(s.escape(d), Took::Yes));
        b.stand_in = StandIn::No;
        news(&mut b, News::Picture);
        assert!(titles(&b).is_empty());
        b.stand_in = StandIn::ForNow;
        begin(&mut b, road);
        b.call(|s, _, _, d| assert!(s.closing(d)));
        b.open(&dir.0.join("b.tif"));
        b.stand_in = StandIn::No;
        news(&mut b, News::Picture);
        assert!(titles(&b).is_empty());
        b.call(|s, _, _, d| assert_eq!(s.escape(d), Took::No));
        // While another picture is on its way, not even that.
        (b.opening, b.stand_in, b.real) = (true, StandIn::ForNow, false);
        begin(&mut b, road);
        assert!(!b.real && titles(&b).is_empty());
    }
}

// ------------------------------------------------------------- the finished file

#[test]
fn open_result_and_show_in_folder() {
    let p = program("result");
    let started = || {
        let mut all = STARTED.lock().unwrap();
        let (mine, others) = all.drain(..).partition(|s: &Started| {
            let (Started::Folder(f) | Started::Viewer(f) | Started::Program(f)) = s;
            f.starts_with(&p.dir.0)
        });
        *all = others;
        mine
    };
    let press = |c: char| {
        let began = Instant::now();
        p.key(c);
        let mut all: Vec<Started> = started();
        while all.is_empty() && began.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(2));
            all = started();
        }
        all
    };
    // Nothing saved yet: nothing to open.
    p.key('r');
    p.key('f');
    std::thread::sleep(Duration::from_millis(30));
    assert!(started().is_empty());
    for (name, key) in [("x.png", "png"), ("x.PDF", "pdf"), ("x.jpg", "jpeg")] {
        p.export(name, key);
        p.wait();
        let file = p.path(name);
        assert_eq!(press('r'), [Started::Viewer(file.clone())]);
        assert_eq!(press('f'), [Started::Folder(file)]);
    }
    // A kind the viewer can't read goes to the program for it.
    let other = p.path("x.xyz");
    std::fs::write(&other, b"").unwrap();
    p.s.borrow_mut().saver.result = Some(other.clone());
    assert_eq!(press('r'), [Started::Program(other.clone())]);
    // It has gone meanwhile: the user is told.
    assert_eq!(p.boxes(), [""; 0]);
    std::fs::remove_file(&other).unwrap();
    press('r');
    p.until("a box", |_| p.win().seen(|s| s.asked.len() == 1));
    assert_eq!(p.boxes(), [words::cannot_open("x.xyz", "No such file")]);
    press('f');
    p.until("a box", |_| p.win().seen(|s| s.asked.len() == 1));
    assert_eq!(p.boxes(), [words::cannot_show(&other.to_string_lossy(), "No such file")]);
    p.end();
}

/// Whoever has no thread or no window to give: it is said, and nothing hangs.
#[test]
fn no_thread_and_no_window() {
    let p = program("none");
    p.s.borrow_mut().saver.begin = |_, _, _| None;
    p.export("x.png", "png");
    assert!(!p.s.borrow().saver.busy());
    let boxes = p.boxes();
    assert!(boxes.len() == 1 && boxes[0].starts_with("Couldn't save x.png:\n"), "{boxes:?}");
    // The status line stays the viewer's.
    message(p.win(), Msg::Tool);
    p.quiet();
    assert!(!closing() || !p.s.borrow().saver.busy());
    p.end();
}

impl Small {
    pub(super) fn longest(&self) -> Duration {
        self.longest
    }
}
