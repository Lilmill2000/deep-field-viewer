//! The preview as a user goes through it, on the null window: the smallest tool
//! around a `Previewer` (`Small`), which V12 can look at for its own. The table
//! `../tables/preview.txt` is what 1.1.0 previews and says.
//!
//! The pictures beside this file are drawn with the kit's box letters, the same on
//! every system. After a change that is meant to be seen, `DFV_KEEP_SHOTS=1 cargo
//! test tools::preview` writes them anew; look at them before they are committed.
//! (`DFV_SHOTS` names a folder that gets them with the system's font.)

use std::ffi::OsString;
use std::path::Path;
use std::sync::atomic::AtomicI32;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use dfv_engine::export::colour_plan::{srgb_profile_bytes, Colour};
use dfv_engine::export::formats::save;
use dfv_engine::export::{Lost, Phases, Road, Saved};
use dfv_engine::{Budget, Frame, Store};

use super::super::cropbox::CropBox;
use super::super::model::{offered, Mode};
use super::super::save::Saver;
use super::super::slot::{Section, Showing, Shown, Tool, Want};
use super::make::{self, compared, describe, page_of, whole_view, Before, Compared, Look, Shared};
use super::window::id;
use super::*;
use crate::tries;
use crate::viewer::app_events::key;
use crate::viewer::app_start::Viewer;
use crate::viewer::chrome::clip;
use crate::viewer::opener::Trigger;
use crate::viewer::os::{Event, Key, Mods, Pointer, Second, Win};
use crate::viewer::render::{BackBuffer, Rect};
use crate::viewer::ui::boxfont::BoxFont;
use crate::viewer::ui::style::Style;
use crate::viewer::ui::tests::{compare_in, write_png, Dice};
use crate::viewer::ui::{Control, Id};

const NONE: Mods = Mods { shift: false, ctrl: false };
const CTRL: Mods = Mods { shift: false, ctrl: true };

pub(super) fn boxes(tree: Tree) -> Host {
    Host::with(tree, Style::dark(96), |s| Box::new(BoxFont::new(s)))
}

fn large(tree: Tree) -> Host {
    Host::with(tree, Style { text: 1.5, ..Style::dark(96) }, |s| Box::new(BoxFont::new(s)))
}

pub(super) fn format(key: &str) -> &'static SaveFormat {
    save(key).unwrap()
}

// -------------------------------------------------------------------- pictures

/// A folder that goes with it.
pub(super) struct Folder(pub PathBuf);

impl Folder {
    pub(super) fn new(test: &str) -> Folder {
        let dir = std::env::temp_dir().join(format!("dfv-preview-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Folder(dir)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Lines, curves and a little grain, as a photo has them.
pub(super) fn photo(x: u32, y: u32) -> [u8; 3] {
    let grain = (x.wrapping_mul(2_654_435_761) ^ y.wrapping_mul(40_503).rotate_left(11)) >> 29;
    let ring = (x * x / 64 + y * y / 64) / 64;
    [(x / 5 + grain) as u8, (y / 4 + ring % 40) as u8, ((x ^ y) / 3) as u8 / 2 + grain as u8]
}

fn pixels(w: u32, h: u32, pixel: impl Fn(u32, u32) -> [u8; 3]) -> Vec<u8> {
    (0..h).flat_map(|y| (0..w).map(move |x| (x, y))).flat_map(|(x, y)| pixel(x, y)).collect()
}

/// A PNG file.
pub(super) fn png(w: u32, h: u32, profile: Option<&[u8]>, pixel: impl Fn(u32, u32) -> [u8; 3]) -> Vec<u8> {
    let mut out = Vec::new();
    let rgb = pixels(w, h, pixel);
    dfv_core::api::png_write(&mut out, &rgb, w as usize * 3, w, h, profile, 0.0, 5, 0, 1, 256, 4, &AtomicI32::new(0)).unwrap();
    out
}

/// A profile with these colours for red, green and blue (XYZ at D50) and sRGB's
/// curve.
fn profile(name: &str, colours: [[f64; 3]; 3]) -> Vec<u8> {
    let mut icc = srgb_profile_bytes().to_vec();
    let tag = |icc: &[u8], name: &[u8]| {
        let at = 132 + icc[132..].chunks(12).position(|t| &t[..4] == name).unwrap() * 12;
        u32::from_be_bytes(icc[at + 4..at + 8].try_into().unwrap()) as usize
    };
    for (which, xyz) in [b"rXYZ", b"gXYZ", b"bXYZ"].into_iter().zip(colours) {
        let at = tag(&icc, which) + 8;
        for (i, v) in xyz.into_iter().enumerate() {
            icc[at + i * 4..][..4].copy_from_slice(&((v * 65536.0).round() as i32).to_be_bytes());
        }
    }
    let name: Vec<u8> = format!("{name:<13}").encode_utf16().flat_map(u16::to_be_bytes).collect();
    let at = icc.windows(8).position(|w| w == b"\0s\0R\0G\0B").unwrap();
    icc[at..at + name.len()].copy_from_slice(&name);
    icc
}

fn adobe_rgb() -> Vec<u8> {
    profile("Adobe RGB", [[0.60974, 0.31111, 0.01947], [0.20528, 0.62567, 0.06087], [0.14919, 0.06322, 0.74457]])
}

fn display_p3() -> Vec<u8> {
    profile("Display P3", [[0.51512, 0.2412, -0.00105], [0.29198, 0.69225, 0.04189], [0.1571, 0.06657, 0.78407]])
}

// ------------------------------------------------------------- the smallest tool

/// What a tool with a `Previewer`, and a `Saver` beside it, has to do for them.
pub(super) struct Small {
    pub previewer: Previewer,
    pub saver: Saver,
    pub model: Model,
    pub crop: Option<CropBox>,
    /// What the status bar's own bar was given.
    pub bar: Vec<Progress>,
    /// How often the panel was to show its model anew.
    pub anew: u32,
    /// The longest that one of its calls took.
    pub longest: Duration,
}

struct Hand(Rc<RefCell<Small>>);

impl Hand {
    fn call<R>(&self, desk: &mut Desk, f: impl FnOnce(&mut Small, &mut Desk) -> R) -> R {
        let began = Instant::now();
        let mut s = self.0.borrow_mut();
        let out = f(&mut s, desk);
        s.longest = s.longest.max(began.elapsed());
        s.bar.extend(desk.wants.iter().filter_map(|w| if let Want::Progress(p) = w { Some(*p) } else { None }));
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
        let s = unsafe { &*self.0.as_ptr() };
        s.saver.hint().or(s.previewer.hint())
    }

    fn key(&mut self, key: Key, mods: Mods, repeat: bool, desk: &mut Desk) -> Took {
        if repeat || !mods.ctrl {
            return Took::No;
        }
        self.call(desk, |s, desk| {
            match key {
                Key::Char('p') => s.previewer.start(&s.model, s.crop.as_ref(), desk),
                Key::Char('e') => {
                    s.previewer.cancel(desk);
                    s.saver.export(&s.model, s.crop.as_ref(), desk);
                }
                Key::Char('q') => desk.close(),
                _ => return Took::No,
            }
            Took::Yes
        })
    }

    fn escape(&mut self, desk: &mut Desk) -> Took {
        self.call(desk, |s, desk| if s.saver.escape(desk) == Took::Yes { Took::Yes } else { s.previewer.escape(desk) })
    }

    fn news(&mut self, news: News, desk: &mut Desk) {
        self.call(desk, |s, desk| {
            s.saver.news(news, &s.model, s.crop.as_ref(), desk);
            s.previewer.news(news, &s.model, s.crop.as_ref(), desk);
        });
    }

    fn tick(&mut self, desk: &mut Desk) {
        self.call(desk, |s, desk| {
            s.saver.tick(&mut s.model, desk);
            s.anew += s.previewer.tick(&mut s.model, s.crop.as_ref(), &s.saver, desk) as u32;
        });
    }

    fn told(&mut self, told: Told, desk: &mut Desk) {
        // (That is the previewer's, and nobody needs to hear of it.)
        if !matches!(told, Told::Done(false)) {
            self.call(desk, |s, desk| s.saver.told(told, &mut s.model, desk));
        }
    }

    fn busy(&self) -> bool {
        self.0.borrow().saver.busy()
    }

    fn settings(&self) -> Vec<Section> {
        vec![("preview", self.0.borrow().previewer.settings())]
    }
}

/// The viewer with `a.png` on the screen, the tool in it, and a hand on that.
pub(super) struct Program {
    v: Option<Viewer>,
    pub s: Rc<RefCell<Small>>,
    pub dir: Folder,
}

pub(super) fn program_with(test: &str, a: Vec<u8>, host: fn(Tree) -> Host) -> Program {
    let dir = Folder::new(test);
    std::fs::write(dir.0.join("a.png"), a).unwrap();
    std::fs::write(dir.0.join("b.png"), png(300, 200, None, |_, _| [20, 180, 60])).unwrap();
    program_of(dir, "a.png", host)
}

pub(super) fn program_of(dir: Folder, name: &str, host: fn(Tree) -> Host) -> Program {
    let v = Viewer::open(Some(dir.0.join(name)), (900, 641));
    v.until_shown(name);
    let small = Small {
        previewer: Previewer::new(host),
        saver: Saver::new(host),
        model: Model::default(),
        crop: None,
        bar: vec![],
        anew: 0,
        longest: Duration::ZERO,
    };
    let s = Rc::new(RefCell::new(small));
    v.app(|a| a.open_tool(Box::new(Hand(s.clone()))));
    let p = Program { v: Some(v), s, dir };
    p.quiet();
    p
}

fn program(test: &str) -> Program {
    program_with(test, png(1200, 800, None, photo), boxes)
}

/// Of so many megapixels that a piece of it is previewed.
fn big(test: &str) -> Program {
    program_with(test, png(6000, 4000, None, photo), boxes)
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

    /// The preview's window, while there is one.
    pub(super) fn window(&self) -> Option<Rc<RefCell<Window>>> {
        self.s.borrow().previewer.window.clone()
    }

    pub(super) fn second(&self) -> Win {
        self.window().expect("the preview's window").borrow().win()
    }

    /// Until nothing waits.
    pub(super) fn quiet(&self) {
        let still = |w: Win| w == Win::default() || w.seen(|s| s.closed || s.posted.is_empty() && s.invalid.is_empty());
        let second = || self.window().is_none_or(|w| still(w.borrow().win()));
        assert!(self.win().run(Duration::from_secs(20), || self.win().seen(|s| s.closed) || still(self.win()) && second()));
    }

    pub(super) fn busy(&self) -> bool {
        self.s.borrow().previewer.state().busy
    }

    pub(super) fn wait(&self) {
        assert!(self.win().run(Duration::from_secs(60), || !self.busy()), "never ended: {}", self.line());
        self.quiet();
    }

    pub(super) fn key(&self, c: char) {
        assert!(key(self.win(), Key::Char(c), CTRL, false), "{c}");
    }

    fn escape(&self) -> bool {
        key(self.win(), Key::Escape, NONE, false)
    }

    /// The preview of what the model says now.
    pub(super) fn preview(&self) {
        self.key('p');
        self.wait();
    }

    fn line(&self) -> String {
        if self.win().seen(|s| s.closed) {
            return "closed".into();
        }
        self.v().app(|a| a.chrome.texts.msg.clone())
    }

    /// The boxes that came up since last asked: what they say.
    fn boxes(&self) -> Vec<String> {
        let text = |a| if let Ask::Message { text, .. } = a { Some(text) } else { None };
        self.win().seen(|s| std::mem::take(&mut s.asked)).into_iter().filter_map(text).collect()
    }

    fn open(&self, name: &str) {
        self.v().app(|a| a.open_path(self.path(name), Trigger::Open));
    }

    /// The program ends here.
    pub(super) fn end(mut self) {
        drop(self.v.take());
    }

    /// What is on its views.
    fn seen(&self) -> [Vec<u8>; 2] {
        let w = self.window().expect("the preview's window");
        let w = w.borrow();
        let [before, after] = [0, 1].map(|i| &w.look.views[i].pixels);
        // (What is the same is in the memory once.)
        assert_eq!(Arc::ptr_eq(before, after), before.rgb == after.rgb);
        [before, after].map(|p| p.rgb.clone())
    }

    fn size(&self) -> (u32, u32) {
        self.window().unwrap().borrow().look.size
    }

    /// A key in the preview's window.
    fn there(&self, key: Key) {
        self.second().hear(Event::Key { key, mods: NONE, repeat: false });
        self.quiet();
    }

    pub(super) fn click(&self, id: Id) {
        let r = self.window().unwrap().borrow().strip.tree.node(id).unwrap().rect;
        let at = (r.x + r.w.min(20) / 2, r.y + r.h / 2);
        for what in [Pointer::Move, Pointer::Press, Pointer::Release] {
            self.second().hear(Event::Pointer { what, x: at.0, y: at.1, mods: NONE });
        }
        self.quiet();
    }
}

/// For the tests of the whole tool (../crop).
impl Previewer {
    /// The preview's window, if it is open.
    pub fn second(&self) -> Option<Win> {
        self.window.as_ref().map(|w| w.borrow().win()).filter(|w| *w != Win::default())
    }

    /// What its controls for the quality and "Update preview" say, and where they are.
    pub fn quality_and_update(&self) -> [(String, (i32, i32)); 2] {
        let w = self.window.as_ref().expect("the preview's window").borrow();
        [id::QUALITY, id::UPDATE].map(|id| {
            let r = w.strip.tree.node(id).unwrap().rect;
            (w.strip.tree.text(id).to_string(), (r.x + r.w.min(20) / 2, r.y + r.h / 2))
        })
    }

    /// The words below its views.
    pub fn text(&self) -> String {
        self.window.as_ref().expect("the preview's window").borrow().look.text.clone()
    }

    /// The pixels on its views: before the file, and out of it.
    pub fn pixels(&self) -> [Vec<u8>; 2] {
        let w = self.window.as_ref().expect("the preview's window").borrow();
        [0, 1].map(|i| w.look.views[i].pixels.rgb.clone())
    }

    pub fn strip_tree(&self) -> Tree {
        self.window.as_ref().expect("the preview's window").borrow().strip.tree.clone()
    }

    /// Where its "Side by side" is.
    pub fn side_by_side_at(&self) -> (i32, i32) {
        let r = self.window.as_ref().expect("the preview's window").borrow().strip.tree.node(id::SIDE).unwrap().rect;
        (r.x + r.w.min(20) / 2, r.y + r.h / 2)
    }
}

/// The folders for the files of previews that this program has now.
fn folders() -> Vec<PathBuf> {
    let own = format!("dfv-look-{}-", std::process::id());
    let all = std::fs::read_dir(std::env::temp_dir()).unwrap().flatten();
    all.filter(|e| e.file_name().to_string_lossy().starts_with(&own)).map(|e| e.path()).collect()
}

/// None of the folders that there are now stays. (Those of a test beside this one
/// go too, in their time.)
fn no_folder_stays() {
    let (now, began) = (folders(), Instant::now());
    while let Some(left) = now.iter().find(|f| f.exists()) {
        assert!(began.elapsed() < Duration::from_secs(60), "{} stays", left.display());
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The size of the picture in `file` and its pixels, as the engine reads them.
pub(super) fn read(file: &Path) -> ((u32, u32), Vec<u8>) {
    let store = Arc::new(Store::open(file, Budget::now()).unwrap_or_else(|e| panic!("{}: {e:?}", file.display())));
    let size = (store.header().width, store.header().height);
    let frame = Arc::new(Frame::new(size.0, size.1).unwrap());
    store.clone().start(frame.clone()).join().unwrap();
    assert!(store.status().error().is_none());
    (size, Arc::into_inner(frame).unwrap().into_vec())
}

/// The part (x, y, w, h) of a picture `width` pixels wide.
fn part_of(rgb: &[u8], width: u32, (x, y, w, h): (u32, u32, u32, u32)) -> Vec<u8> {
    let row = |y: u32| (y as usize * width as usize + x as usize) * 3;
    (y..y + h).flat_map(|y| &rgb[row(y)..row(y) + w as usize * 3]).copied().collect()
}

/// `dfv_app convert <from> <to> <options>`.
fn convert(from: &Path, to: &Path, options: &str) {
    let mut args: Vec<OsString> = vec!["convert".into(), from.into(), to.into()];
    args.extend(options.split_whitespace().map(OsString::from));
    let crate::args::Command::Convert(c) = crate::args::parse(args).unwrap_or_else(|e| panic!("{options}: {}", e.text())) else { panic!() };
    let done = crate::cmd_convert::convert(&c, Budget::now(), None, None, None, &mut crate::trace::Trace::unread());
    assert_eq!(done.exit, 0, "{options}: {}", done.said);
}

// ------------------------------------------------------------- as 1.1.0 has it

/// `[..]` as numbers.
fn numbers(line: &str) -> Vec<f64> {
    line.split(' ').map(|n| n.parse().unwrap()).collect()
}

/// The same piece of the export as `preview_region` takes, for 2,000 boxes, angles
/// and places looked at.
#[test]
fn the_piece_is_pythons() {
    let (mut pieces, mut cases) = (0, 0);
    for line in include_str!("../tables/preview.txt").lines().filter(|l| l.starts_with("region")) {
        let columns: Vec<&str> = line.split('\t').collect();
        let (of, want) = (numbers(columns[1]), numbers(columns[2]));
        let [cx, cy, w, h, angle, out_w, out_h, x, y] = of[..] else { panic!("{line}") };
        let got = region([cx, cy, w, h], angle, (out_w as u32, out_h as u32), (x, y));
        cases += 1;
        let Some((left, top, tw, th)) = got else {
            assert_eq!(want, [cx, cy, w, h, out_w, out_h, 1.0], "{line}");
            continue;
        };
        pieces += 1;
        // Python says where the piece lies in the picture.
        let (sin, cos) = angle.to_radians().sin_cos();
        let (tw, th) = (tw as f64, th as f64);
        let fu = ((left as f64 + tw / 2.0) / out_w * 2.0 - 1.0) * w / 2.0;
        let fv = ((top as f64 + th / 2.0) / out_h * 2.0 - 1.0) * h / 2.0;
        let place = [cx + fu * cos - fv * sin, cy + fu * sin + fv * cos, w * tw / out_w, h * th / out_h, tw, th, 0.0];
        for (got, want) in place.iter().zip(&want) {
            assert!((got - want).abs() <= 1e-9 * want.abs().max(1.0), "{line}: {place:?}");
        }
        assert!(left as f64 + tw <= out_w && top as f64 + th <= out_h);
    }
    assert!(cases == 2000 && pieces > 800, "{cases} {pieces}");
}

/// What `describe` is told of a file.
fn saved(bytes: u64, seconds: f64) -> Saved {
    Saved {
        path: PathBuf::new(),
        width: 1,
        height: 1,
        ppi: 96.0,
        bytes,
        seconds,
        resampler: None,
        colour: "kept sRGB".into(),
        from_ram: true,
        format: "",
        lost: Vec::new(),
        pictures: 1,
        phases: Phases::default(),
    }
}

/// And the same words below the views and over them.
#[test]
fn the_words_are_pythons() {
    let mut cases = 0;
    for line in include_str!("../tables/preview.txt").lines().filter(|l| l.starts_with("words")) {
        let columns: Vec<&str> = line.split('\t').collect();
        let n = numbers(columns[2]);
        let u = |i: usize| n[i] as u32;
        let choice = Choice { format: format(columns[1]), quality: n[0] as u8, lossless: n[1] == 1.0 };
        assert_eq!(choice.words(), columns[3]);
        let size = (u(2), u(3));
        // (The estimate by the area alone, which was all there was.)
        let whole = n[7] * (n[2] * n[3]) / (n[4] * n[5]);
        let piece = (n[6] == 0.0).then_some(((u(4), u(5)), whole));
        let before = vec![0; 300];
        let after: Vec<u8> = (0..300).map(|i| if i < u(9) { n[10] as u8 } else { 0 }).collect();
        let off = compared(&whole_view(&before, (100, 1)), &after, Before::Nothing, &AtomicI32::new(0)).unwrap().off;
        assert_eq!(describe(&choice, size, piece, false, &saved(n[7] as u64, n[8]), &off, None), columns[4], "{line}");
        cases += 1;
    }
    assert_eq!(cases, 120);
    // Of a film too big to preview whole, too, it is the size of the one picture (P6-L10).
    let choice = Choice { format: format("gif"), quality: 0, lossless: false };
    let text = describe(&choice, (9000, 9000), Some(((900, 900), 5e7)), true, &saved(500_000, 0.1), &make::Off::default(), None);
    assert!(text.contains(&format!("so about 47.7 MB for all of this one; {}", words::SIZE_OF_FILM)), "{text}");
}

// ------------------------------------------------------------------ how it looks

/// A finished preview of `rgb`, with fewer `levels` in its file (1: as many).
fn look_of(w: u32, h: u32, rgb: Vec<u8>, key: &str, levels: u8) -> Box<Look> {
    let after: Vec<u8> = rgb.iter().map(|v| (v / levels * levels).saturating_add(levels / 2)).collect();
    let choice = Choice { format: format(key), quality: 40, lossless: false };
    let Compared { off, levels: [before, levels], .. } = compared(&whole_view(&rgb, (w, h)), &after, Before::Halves, &AtomicI32::new(0)).unwrap();
    let text = describe(&choice, (12_000, 9000), Some(((w, h), 9.4e6)), false, &saved(1_234_567, 0.25), &off, None);
    let views = [(rgb, before), (after, levels)].map(|(rgb, levels)| make::View { pixels: Arc::new(make::Pixels { rgb, levels }), colour: None });
    Box::new(Look { choice, text, size: (w, h), views })
}

/// The window by itself, over one that isn't the viewer's.
struct Alone {
    window: Rc<RefCell<Window>>,
    win: Win,
    over: Win,
}

fn alone(look: Box<Look>, side: bool, client: (i32, i32), dpi: u32, host: fn(Tree) -> Host) -> Alone {
    let over = Win::open((900, 640), dpi);
    over.seen(|s| s.screen = (3840, 2160));
    let window = Rc::new(RefCell::new(Window::new(look, side, host)));
    let win = over.second("Export preview", client, window.clone()).unwrap();
    window.borrow_mut().opened(Some(win), over);
    let a = Alone { window, win, over };
    a.quiet();
    a
}

impl Alone {
    fn quiet(&self) {
        // (What is posted to the viewer's window nobody reads here.)
        self.over.seen(|s| s.posted.clear());
        self.over.run(Duration::from_secs(5), || self.win.seen(|s| s.closed || s.posted.is_empty() && s.invalid.is_empty()));
    }

    fn key(&self, key: Key) {
        self.win.hear(Event::Key { key, mods: NONE, repeat: false });
        self.quiet();
    }

    /// What it shows now, which is also what a whole drawing gives.
    fn picture(&self) -> (BackBuffer, Rect) {
        let (w, h) = self.win.client();
        let all = Rect { x: 0, y: 0, w, h };
        let mut buf = BackBuffer::new(w, h).unwrap();
        self.window.borrow_mut().draw(&mut buf, all);
        let shown = self.win.seen(|s| s.shown.clone()).unwrap();
        let at = buf.copy_rect(all).chunks_exact(4).zip(shown.chunks_exact(4)).position(|(a, b)| a[..3] != b[..3]);
        assert_eq!(at.map(|at| (at as i32 % w, at as i32 / w)), None, "drawn whole it is another");
        (buf, all)
    }
}

/// A picture with something to see: rings, edges, a slope, letters' size of detail.
fn chart(x: u32, y: u32) -> [u8; 3] {
    let (dx, dy) = (x as f64 - 700.0, y as f64 - 450.0);
    let r = (dx * dx + dy * dy).sqrt();
    let ring = ((r / 9.0).sin() * 60.0 + 128.0) as u8;
    let sky = [(40 + y / 8) as u8, (60 + y / 7) as u8, (120 + y / 10) as u8];
    match () {
        _ if r < 260.0 => [ring, (ring / 2).wrapping_add((x / 6) as u8), 255 - ring],
        _ if (x / 40 + y / 40) % 9 == 0 => [230, 226, 210],
        _ => sky,
    }
}

/// Enlarged it is smooth, or with its pixels as squares where the viewer's picture is;
/// at 100% they are one.
#[test]
fn smooth_or_squares() {
    let rgb = pixels(1400, 900, chart);
    let both = [false, true].map(|sharp| {
        let a = alone(look_of(1400, 900, rgb.clone(), "jpeg", 24), true, (1100, 700), 96, boxes);
        a.window.borrow_mut().sharp = sharp;
        ['1', '+', '+', '+'].map(|c| {
            a.key(Key::Char(c));
            let (w, h) = a.win.client();
            a.picture().0.copy_rect(Rect { x: 0, y: 0, w, h })
        })
    });
    for (n, (smooth, sharp)) in both[0].iter().zip(&both[1]).enumerate() {
        assert_eq!(smooth == sharp, n == 0, "{n}");
    }
}

#[test]
fn both_layouts_pixels() {
    let rgb = pixels(1400, 900, chart);
    let shots = std::env::var_os("DFV_SHOTS").map(PathBuf::from);
    let system = |tree: Tree| Host::new(tree);
    for (dpi, client) in [(96, (1100, 700)), (192, (2000, 1300))] {
        for side in [true, false] {
            let name = format!("{}_{dpi}", if side { "side" } else { "turns" });
            let hosts: [(&str, fn(Tree) -> Host); 2] = [("boxes", boxes), ("system", system)];
            for (font, host) in hosts {
                let a = alone(look_of(1400, 900, rgb.clone(), "jpeg", 24), side, client, dpi, host);
                let (buf, all) = a.picture();
                match (font, &shots) {
                    ("boxes", None) => compare_in("tools/preview", &buf, all, &name),
                    ("system", Some(folder)) => {
                        let rgb: Vec<u8> = buf.copy_rect(all).chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect();
                        write_png(&folder.join(format!("{name}.png")), (all.w as usize, all.h as usize), &rgb);
                    }
                    _ => {}
                }
                a.win.close();
                a.quiet();
            }
        }
    }
}

/// Whatever the window's size, the dpi and the size of text: all of it lies in the
/// window and nothing on anything else, the views are equally large, and in a low
/// window they come before the words.
#[test]
fn it_all_has_room() {
    let rgb = pixels(300, 200, chart);
    for host in [boxes as fn(Tree) -> Host, large] {
        for (dpi, scale) in [(96, 1.0), (144, 1.5), (192, 2.0)] {
            for (w, h) in [(1600, 900), (1000, 600), (640, 400), (420, 300), (300, 700), (200, 120), (60, 40), (1, 1)] {
                let client = ((w as f64 * scale) as i32, (h as f64 * scale) as i32);
                for side in [true, false] {
                    let a = alone(look_of(300, 200, rgb.clone(), "webp", 24), side, client, dpi, host);
                    a.picture();
                    let window = a.window.borrow();
                    let high = window.strip.tree.nodes.iter().map(|n| n.rect.y + n.rect.h).max().unwrap();
                    let mut all = vec![Rect { x: 0, y: 0, w: client.0, h: high }];
                    all.extend(window.canvases.iter().chain(window.titles.iter().chain([&window.text, &window.hint]).map(|t| &t.at)));
                    all.retain(|r| r.w > 0 && r.h > 0);
                    let fits = w >= 300 && h >= 300;
                    for (i, r) in all.iter().enumerate().skip(1) {
                        assert!(!fits || r.x >= 0 && r.x + r.w <= client.0 && r.y + r.h <= client.1, "{client:?} at {dpi}: {all:?}");
                        assert!(all[..i].iter().all(|o| clip(*o, *r).w == 0 || clip(*o, *r).h == 0), "{client:?} at {dpi}: {all:?}");
                    }
                    let [a, b] = window.canvases;
                    assert!(!side || (a.w, a.h) == (b.w, b.h));
                    if (w, h) == (1000, 600) && scale == 1.0 {
                        assert!(a.h.max(b.h) >= 300 && window.hint.at.h > 0, "{all:?}");
                    }
                }
            }
        }
    }
}

// ----------------------------------------------------- one zoom and one place in both

/// 1,000 steps at random, of the wheel, the pointer, the keys, new sizes and other
/// dpi, in both layouts: the views show the same place in the same size after each,
/// a switch between them moves nothing, and what was drawn part by part is what is
/// drawn whole.
#[test]
fn both_views_go_together() {
    // The same picture in both, to be compared; and two, which could be mixed up.
    let zooms = steps_at_random(20_261_222, 1000, 1);
    println!("{zooms} zooms");
    assert!(zooms > 100);
    steps_at_random(872_210, 400, 24);
}

fn steps_at_random(seed: u64, steps: u32, levels: u8) -> usize {
    let same = levels == 1;
    let rgb = pixels(700, 500, chart);
    let mut dice = Dice(seed);
    let mut a = alone(look_of(700, 500, rgb.clone(), "png", levels), true, (900, 500), 96, boxes);
    let part = |a: &Alone, c: Rect| {
        let (w, shown) = (a.win.client().0, a.win.seen(|s| s.shown.clone()).unwrap());
        (c.y..c.y + c.h).flat_map(|y| shown[((y * w + c.x) * 4) as usize..((y * w + c.x + c.w) * 4) as usize].to_vec()).collect::<Vec<u8>>()
    };
    let mut views = std::collections::BTreeSet::new();
    for step in 0..steps {
        let (w, h) = a.win.client();
        let at = |dice: &mut Dice| (dice.below(w as usize) as i32, dice.below(h as usize) as i32);
        let point = |what, (x, y)| a.win.hear(Event::Pointer { what, x, y, mods: NONE });
        let before = a.window.borrow().view;
        match dice.below(10) {
            0..=2 => {
                let (x, y) = at(&mut dice);
                a.win.hear(Event::Wheel { x, y, delta: dice.of(&[120, -120, 30, -45, 360]), mods: NONE });
            }
            3 | 4 => {
                // (Not on a control: those are another test's.)
                let c = dice.of(&a.window.borrow().canvases);
                if c.w > 0 && c.h > 0 {
                    point(Pointer::Press, (c.x + c.w / 2, c.y + c.h / 2));
                    (0..3).for_each(|_| point(Pointer::Move, at(&mut dice)));
                    point(Pointer::Release, at(&mut dice));
                }
            }
            5 | 6 => {
                let key = dice.of(&[Key::Char('f'), Key::Char('0'), Key::Char('1'), Key::Char('+'), Key::Char('='), Key::Char('-'), Key::Left, Key::Right, Key::Up, Key::Down]);
                a.win.hear(Event::Key { key, mods: Mods { shift: dice.one(2), ctrl: false }, repeat: dice.one(3) });
            }
            7 => {
                let c = dice.of(&a.window.borrow().canvases);
                if c.w > 0 && c.h > 0 {
                    let at = (c.x + dice.below(c.w as usize) as i32, c.y + dice.below(c.h as usize) as i32);
                    [Pointer::Press, Pointer::Release, Pointer::DoubleClick, Pointer::Release].into_iter().for_each(|what| point(what, at));
                }
            }
            8 => {
                let dpi = dice.of(&[96, 96, 120, 144, 192]);
                let to = [0, 0, 60 + dice.below(900) as i32, 60 + dice.below(700) as i32];
                a.win.say_dpi(dpi, Some(to));
            }
            _ => {
                a.quiet();
                let shown = |a: &Alone| {
                    let window = a.window.borrow();
                    window.canvases.into_iter().find(|c| c.w > 0)
                };
                let (was, view) = (shown(&a).map(|c| part(&a, c)), a.window.borrow().view);
                if a.window.borrow().side {
                    a.key(Key::Char(' '));
                    assert_eq!(a.window.borrow().view, view);
                    a.click(id::TURNS);
                } else if dice.one(2) {
                    a.key(Key::Char(' '));
                    assert!(!same || shown(&a).map(|c| part(&a, c)) == was, "step {step}: a switch moves it");
                } else {
                    a.click(id::SIDE);
                }
            }
        }
        a.quiet();
        let (side, [left, right], view) = {
            let w = a.window.borrow();
            (w.side, w.canvases, w.view)
        };
        if view != before {
            views.insert((view.zoom * 1e6) as u64);
        }
        if side {
            assert_eq!((left.w, left.h, left.y), (right.w, right.h, right.y));
            assert!(!same || part(&a, left) == part(&a, right), "step {step}: {view:?}");
        } else {
            assert!(left.w == 0 || right.w == 0);
        }
        if dice.one(if same { 20 } else { 5 }) {
            a.picture();
        }
        if step == steps / 2 {
            // Another preview of the same size: the place stays.
            a.window.borrow_mut().show(look_of(700, 500, rgb.clone(), "png", levels));
            a.quiet();
            assert_eq!(a.window.borrow().view, view);
            // Of another: 100% again.
            a.window.borrow_mut().show(look_of(350, 500, rgb[..350 * 500 * 3].to_vec(), "png", levels));
            a.quiet();
            assert_eq!(a.window.borrow().view.zoom, 1.0);
        }
    }
    a.win.close();
    a.quiet();
    let left = Rc::downgrade(&std::mem::replace(&mut a.window, Rc::new(RefCell::new(Window::new(look_of(1, 1, vec![0; 3], "png", 1), true, boxes)))));
    assert!(left.upgrade().is_none(), "the window's memory stays");
    views.len()
}

// --------------------------------------------------------- what is shown is the file

/// An export: what is set in the panel for it.
struct Case {
    key: &'static str,
    /// 0: the format's own.
    quality: u8,
    lossless: bool,
    srgb: bool,
    linear: bool,
    /// Its middle, size, angle, and how much of its pixels, in percent.
    crop: Option<([f64; 4], f64, f64)>,
}

const WHOLE: Case = Case { key: "", quality: 0, lossless: false, srgb: false, linear: false, crop: None };

impl Case {
    fn set(&self, s: &mut Small, size: (u32, u32)) {
        let f = format(self.key);
        s.model = Model::default();
        (s.model.srgb, s.model.linear, s.model.format, s.model.cropping) = (self.srgb, self.linear, f, self.crop.is_some());
        s.model.keep_quality(f, if self.quality == 0 { f.quality } else { self.quality }, self.lossless);
        if let Some((_, _, scale)) = self.crop {
            (s.model.mode, s.model.scale) = (Mode::Free, scale);
        }
        s.crop = s.model.new_box(size);
        if let (Some(c), Some(([cx, cy, w, h], angle, _))) = (&mut s.crop, self.crop) {
            c.set_angle(angle, None);
            (c.cx, c.cy, c.w, c.h) = (cx, cy, w, h);
        }
    }
}

/// The panel offers it, and what was written can be read back. (The readers of some
/// of the rarer formats are still to come: P6-F1.)
fn can(case: &Case) -> bool {
    let read = |f: &str| dfv_engine::kinds::KINDS.iter().any(|k| k.ready() && k.saves.contains(&f));
    offered().iter().any(|f| f.key == case.key) && read(case.key)
}

fn icon(case: &Case) -> bool {
    matches!(case.key, "ico" | "cur" | "icns")
}

/// What `convert` is told for the export that the panel stands for, and its size.
fn options(s: &Small, size: (u32, u32)) -> (String, (u32, u32)) {
    let out = s.model.export(s.crop.as_ref(), size).unwrap();
    let req = request(&s.model, s.crop.as_ref(), &out);
    let mut o = format!("--format {}", req.fmt.key);
    if let (Some([cx, cy, w, h]), Some((ow, oh))) = (req.box_, req.out_size) {
        o += &format!(" --box {cx},{cy},{w},{h} --size {ow}x{oh} --angle {}", req.angle);
    }
    o += &req.quality.map_or(String::new(), |q| format!(" --quality {q}"));
    o += if req.lossless { " --lossless" } else { "" };
    o += if req.linear { " --linear" } else { "" };
    o += if req.colour == Colour::Srgb { " --colour srgb" } else { "" };
    (o, (out.width, out.height))
}

/// The picture that `file` holds, a PDF's too.
fn picture_of(dir: &Folder, file: &Path, size: (u32, u32)) -> ((u32, u32), Vec<u8>) {
    match file.extension().is_some_and(|e| e == "pdf") {
        true => read(&page_of(&dir.0, file, 1, size).unwrap()),
        false => read(file),
    }
}

/// How far apart, on average.
fn apart(a: &[u8], b: &[u8]) -> f64 {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).map(|(a, b)| a.abs_diff(*b) as u64).sum::<u64>() as f64 / a.len() as f64
}

/// Up to 16 megapixels: on the right are the pixels of the file that `convert`
/// writes with the same settings, all of them; in every format that the panel
/// offers, whole and cropped, turned, made smaller and larger, in other colours and
/// qualities.
#[test]
fn it_shows_what_convert_writes() {
    let size = (1200, 800);
    let p = program_with("same", png(size.0, size.1, Some(&adobe_rgb()), photo), boxes);
    let mut cases: Vec<Case> = offered().iter().map(|f| Case { key: f.key, ..WHOLE }).collect();
    let (some, turned) = (Some(([610.5, 390.25, 501.0, 333.0], 0.0, 100.0)), Some(([600.0, 400.0, 420.0, 310.0], 12.5, 100.0)));
    let (less, more) = (Some(([600.0, 400.0, 500.0, 400.0], 33.0, 50.0)), Some(([600.0, 400.0, 300.0, 250.0], -7.0, 180.0)));
    for (key, quality) in [("jpeg", 35), ("webp", 71), ("jxl", 55), ("avif", 63), ("pdf", 80), ("png", 0), ("tiff", 0)] {
        cases.push(Case { key, quality, crop: some, ..WHOLE });
        cases.push(Case { key, quality, srgb: true, crop: turned, ..WHOLE });
        cases.push(Case { key, linear: true, crop: less, ..WHOLE });
    }
    for key in ["webp", "jxl", "avif", "pdf"] {
        cases.push(Case { key, lossless: true, crop: more, ..WHOLE });
    }
    cases.push(Case { key: "ico", crop: some, ..WHOLE });
    cases.retain(can);
    for case in &cases {
        case.set(&mut p.s.borrow_mut(), size);
        let (options, out) = options(&p.s.borrow(), size);
        p.preview();
        assert_eq!(p.boxes(), [""; 0], "{options}");
        assert_eq!(p.line(), words::preview_ready(&Choice::of(&p.s.borrow().model).words()), "{options}");
        let file = p.path(&format!("x{}", format(case.key).ext));
        convert(&p.path("a.png"), &file, &options);
        let ((w, h), rgb) = picture_of(&p.dir, &file, out);
        let [before, after] = p.seen();
        assert_eq!(p.size(), (w, h), "{options}");
        assert!(after == rgb, "{options}: other pixels, {:.3} apart", apart(&after, &rgb));
        let text = p.window().unwrap().borrow().look.text.clone();
        let exact = format(case.key).quality == 0 || case.lossless;
        // (A GIF has 256 colours, a PGM none, ...)
        if exact && !make::LESS.contains(&case.key) {
            assert!(before == after, "{options}");
            assert!(text.contains("nothing") && text.contains("is lost"), "{text}");
        }
        assert!(icon(case) || w * h == out.0 * out.1 && text.contains(&format!(" for {} (encoded in ", words::pixels(w, h))), "{text}");
        // (One without a place for a profile has all in sRGB.)
        assert!(text.contains("Colour: ") || !case.srgb || icon(case), "{text}");
        assert!(!icon(case) || text.contains(&words::pixels(w, h)), "{text}");
        let bytes = std::fs::metadata(&file).unwrap().len() as f64;
        assert!(text.starts_with(&format!("Saved file: {}", words::bytes(bytes))), "{options}: {bytes}, {text}");
        std::fs::remove_file(&file).unwrap();
    }
    println!("{} files with the pixels shown", cases.len());
    assert!(cases.len() >= 20);
    p.second().close();
    p.quiet();
    assert!(p.window().is_none());
    p.end();
    no_folder_stays();
}

/// Of a bigger one the piece in the middle of the view: the same pixels as in the
/// whole file where nothing is lost; else as in a file of that piece by itself,
/// whose blocks lie otherwise than the whole one's.
#[test]
fn a_piece_is_that_of_the_file() {
    let size = (5000, 3600);
    let p = program_with("piece", png(size.0, size.1, Some(&display_p3()), photo), boxes);
    let half = Some(([2400.0, 1800.0, 4600.0, 3500.0], 3.25, 100.0));
    let larger = Some(([2500.0, 1700.0, 1700.0, 1500.0], 0.0, 280.0));
    let mut cases = vec![Case { key: "tiff", ..WHOLE }, Case { key: "png", crop: larger, ..WHOLE }];
    cases.push(Case { key: "png", srgb: true, crop: half, ..WHOLE });
    cases.push(Case { key: "webp", lossless: true, ..WHOLE });
    cases.extend([("jpeg", 90), ("jpeg", 40), ("webp", 80), ("avif", 70), ("jxl", 85), ("pdf", 75)].map(|(key, quality)| Case { key, quality, ..WHOLE }));
    cases.push(Case { key: "jxl", lossless: true, crop: half, ..WHOLE });
    cases.retain(can);
    for (n, case) in cases.iter().enumerate() {
        case.set(&mut p.s.borrow_mut(), size);
        // Another place each time, at the picture's edges too.
        let at = [(2503.0, 1800.0), (0.0, 0.0), (5000.0, 3600.0), (2757.5, 900.0), (2999.0, 3000.0)][n % 5];
        p.v().app(|a| (a.view.cx, a.view.cy) = at);
        let (options, out) = options(&p.s.borrow(), size);
        p.preview();
        assert_eq!(p.boxes(), [""; 0], "{options}");
        let [cx, cy, w, h] = case.crop.map_or([2500.0, 1800.0, 5000.0, 3600.0], |c| c.0);
        let piece = region([cx, cy, w, h], case.crop.map_or(0.0, |c| c.1), out, at).expect("a piece");
        let [before, after] = p.seen();
        assert_eq!(p.size(), (piece.2, piece.3), "{options}");
        let file = p.path(&format!("x{}", format(case.key).ext));
        convert(&p.path("a.png"), &file, &options);
        let ((width, _), rgb) = picture_of(&p.dir, &file, out);
        let there = part_of(&rgb, width, piece);
        let text = p.window().unwrap().borrow().look.text.clone();
        assert!(text.contains("too big to preview whole: this is a "), "{text}");
        if format(case.key).quality == 0 || case.lossless {
            assert!(after == there && before == there, "{options}: other pixels");
            println!("{options}: the same pixels");
        } else {
            let own = p.path(&format!("own{}", format(case.key).ext));
            // (Some formats have it in sRGB.)
            let icc = p.window().unwrap().borrow().look.views[0].colour.is_some().then(display_p3);
            std::fs::write(p.path("own.png"), png(piece.2, piece.3, icc.as_deref(), |x, y| {
                let i = (y as usize * piece.2 as usize + x as usize) * 3;
                [before[i], before[i + 1], before[i + 2]]
            }))
            .unwrap();
            convert(&p.path("own.png"), &own, &options);
            let (_, alone) = picture_of(&p.dir, &own, (piece.2, piece.3));
            assert!(after == alone, "{options}: other pixels, {:.3} apart", apart(&after, &alone));
            let (off, lost) = (apart(&after, &there), apart(&before, &there));
            println!("{options}: the piece {off:.3} from the whole file's, which is {lost:.3} from the original");
            assert!(off < lost * 1.5, "{options}: {off} {lost}");
        }
    }
    p.end();
    no_folder_stays();
}

/// A JPEG that goes into a PDF as it is: shown as it lies on the page, turned as
/// the picture is, and nothing is lost.
#[test]
fn a_jpeg_in_a_pdf_as_it_is() {
    let dir = Folder::new("pdf");
    std::fs::write(dir.0.join("t.png"), png(640, 400, None, chart)).unwrap();
    convert(&dir.0.join("t.png"), &dir.0.join("t.jpg"), "--format jpeg --quality 80");
    let plain = std::fs::read(dir.0.join("t.jpg")).unwrap();
    for turn in [1u8, 3, 6, 8] {
        let exif = [b"\xFF\xE1\0\x22Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0" as &[u8], &[turn, 0, 0, 0, 0, 0, 0, 0]].concat();
        std::fs::write(dir.0.join(format!("a{turn}.jpg")), [&plain[..2], &exif, &plain[2..]].concat()).unwrap();
    }
    let p = program_of(dir, "a1.jpg", boxes);
    for turn in [1, 3, 6, 8] {
        let name = format!("a{turn}.jpg");
        if turn != 1 {
            p.open(&name);
            p.v().until_shown(&name);
        }
        p.s.borrow_mut().model.format = format("pdf");
        p.preview();
        let ((w, h), rgb) = read(&p.path(&name));
        assert_eq!((w > h, p.size()), (turn < 5, (w, h)));
        let [before, after] = p.seen();
        assert!(before == rgb && after == rgb, "turned {turn}");
        let text = p.window().unwrap().borrow().look.text.clone();
        assert!(text.contains("The PDF's page holds the JPEG file as it is") && text.contains("nothing is lost"), "{text}");
    }
    p.end();
}

/// And one so big that a piece of it is shown: the file holds that too as it is, and its
/// size is known. In another quality it is compressed again.
#[test]
fn a_big_jpeg_in_a_pdf_as_it_is() {
    let dir = Folder::new("big-pdf");
    std::fs::write(dir.0.join("t.png"), png(5000, 3600, None, photo)).unwrap();
    convert(&dir.0.join("t.png"), &dir.0.join("t.jpg"), "--format jpeg --quality 80");
    let plain = std::fs::read(dir.0.join("t.jpg")).unwrap();
    let exif = b"\xFF\xE1\0\x22Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0";
    std::fs::write(dir.0.join("u.jpg"), [&plain[..2], exif, &plain[2..]].concat()).unwrap();
    let p = program_of(dir, "t.jpg", boxes);
    let text = || p.window().unwrap().borrow().look.text.clone();
    for (name, size, at) in [("t.jpg", (5000, 3600), (4000.0, 100.0)), ("u.jpg", (3600, 5000), (1800.0, 4100.0))] {
        if name != "t.jpg" {
            p.open(name);
            p.v().until_shown(name);
        }
        p.s.borrow_mut().model.format = format("pdf");
        p.v().app(|a| (a.view.cx, a.view.cy) = at);
        p.preview();
        let file = p.path("x.pdf");
        convert(&p.path(name), &file, &options(&p.s.borrow(), size).0);
        let turn = if name == "t.jpg" { 1 } else { 6 };
        let (whole, rgb) = read(&page_of(&p.dir.0, &file, turn, size).unwrap());
        assert!((whole, &rgb) == (size, &read(&p.path(name)).1), "{name}: the export puts it in as it is");
        let all = [size.0, size.1].map(|n| n as f64);
        let piece = region([all[0] / 2.0, all[1] / 2.0, all[0], all[1]], 0.0, size, at).unwrap();
        let there = part_of(&rgb, size.0, piece);
        let [before, after] = p.seen();
        assert!(p.size() == (piece.2, piece.3) && before == there && after == there, "{name}");
        let bytes = words::bytes(std::fs::metadata(&file).unwrap().len() as f64);
        assert!(text().contains(&format!("The whole file takes {bytes}.  The PDF's page holds the JPEG file as it is")), "{}", text());
        assert!(text().ends_with("nothing is lost."), "{}", text());
    }
    p.s.borrow_mut().model.keep_quality(format("pdf"), 50, false);
    p.preview();
    let [before, after] = p.seen();
    assert!(before != after && text().contains("for the piece, so about ") && text().contains("A PDF page holds a JPEG at this quality"), "{}", text());
    p.end();
    no_folder_stays();
}

/// The colours get to the screen as the viewer's picture's do: the same pixels at
/// 100% in both windows, whatever the picture's profile.
#[test]
fn colours_are_the_viewers() {
    let mut seen = Vec::new();
    for icc in [None, Some(adobe_rgb()), Some(display_p3())] {
        let p = program_with("colours", png(420, 300, icc.as_deref(), chart), boxes);
        assert_eq!(p.v().app(|a| a.picture.as_ref().unwrap().colour.is_some()), icc.is_some());
        key(p.win(), Key::Char('1'), NONE, false);
        p.quiet();
        // The middle of a window's view, and as much around it.
        let middle = |win: Win, c: Rect, (dx, dy): (i32, i32)| {
            let (w, shown) = (win.client().0, win.seen(|s| s.shown.clone()).unwrap());
            let (x, y) = (c.x + c.w / 2 + dx, c.y + c.h / 2 + dy);
            (y - 100..y + 100).flat_map(|y| shown[((y * w + x - 150) * 4) as usize..((y * w + x + 150) * 4) as usize].to_vec()).collect::<Vec<u8>>()
        };
        let viewers = middle(p.win(), p.v().app(|a| a.layout.canvas), (0, 0));
        for key in ["png", "tiff", "jxl"] {
            p.s.borrow_mut().model.format = format(key);
            p.s.borrow_mut().model.keep_quality(format(key), 90, format(key).lossless);
            p.preview();
            let canvases = p.window().unwrap().borrow().canvases;
            for c in canvases {
                // (The middle can lie half a pixel elsewhere in a view of another size.)
                let same = (-1..=1).flat_map(|dx| (-1..=1).map(move |dy| (dx, dy))).any(|d| middle(p.second(), c, d) == viewers);
                assert!(same, "{key}: other colours than the viewer's");
            }
        }
        // In sRGB: its colours are other numbers, and look the same (to a level or two).
        p.s.borrow_mut().model.srgb = true;
        p.preview();
        let c = p.window().unwrap().borrow().canvases[1];
        let near = (-1..=1).flat_map(|dx| (-1..=1).map(move |dy| (dx, dy))).map(|d| apart(&middle(p.second(), c, d), &viewers)).fold(f64::MAX, f64::min);
        println!("in sRGB {near:.3} from the viewer's");
        assert!(near < 0.8, "{near}");
        seen.push(viewers);
        p.end();
    }
    assert!(seen[0] != seen[1] && seen[1] != seen[2]);
}

/// Every value counts once, in pictures of any shape, and the halves and the copy are
/// those of the whole picture, wherever it lies.
#[test]
fn it_is_compared_and_halved_at_one_go() {
    let mut dice = Dice(872_210);
    let never = AtomicI32::new(0);
    for (w, h) in [(1, 1), (511, 300), (513, 1), (701, 513), (600, 129), (514, 1031), (90_001, 7), (3, 4000)] {
        let a: Vec<u8> = (0..w * h * 3).map(|_| dice.below(256) as u8).collect();
        let b: Vec<u8> = a.iter().map(|v| if dice.below(3) == 0 { v ^ 1 } else { *v }).collect();
        let changed = a.iter().zip(&b).filter(|(a, b)| a != b).count() as u64;
        // (The first as a part of a wider picture.)
        let stride = w * 3 + 48;
        let mut wide = vec![7; stride * h];
        for (to, from) in wide.chunks_mut(stride).zip(a.chunks(w * 3)) {
            to[24..][..w * 3].copy_from_slice(from);
        }
        let part = whole_view(&wide, (w as u32 + 16, h as u32)).crop(8, 0, w as u32, h as u32);
        for want in [Before::Nothing, Before::Halves, Before::Copy] {
            let Compared { off, copy, levels: [before, after] } = compared(&part, &b, want, &never).unwrap();
            assert_eq!((off.values, off.changed, off.total, off.most), (a.len() as u64, changed, changed, (changed > 0) as u64), "{w} x {h}");
            assert!(copy == if want == Before::Copy { &a[..] } else { &[] }, "{w} x {h}");
            for (levels, whole) in [(before, &a), (after, &b)] {
                if levels.is_empty() && want == Before::Nothing && whole == &a {
                    continue;
                }
                let (mut above, mut wide, mut high) = (whole.clone(), w, h);
                for level in levels {
                    let (hw, hh) = (wide / 2, high / 2);
                    let mut half = vec![0; hw * hh * 3];
                    dfv_core::api::half_rgb8(&above, wide * 3, hw as u32, hh as u32, &mut half, hw * 3).unwrap();
                    assert!(level == half, "{w} x {h}: {hw} x {hh}");
                    (above, wide, high) = (half, hw, hh);
                }
                assert!(wide.max(high) < 512 || wide.min(high) == 1, "{w} x {h} ends at {wide} x {high}");
            }
        }
    }
}

/// A picture shown straight from its file, which is cut short: nothing is shown that is
/// black for it.
#[cfg(unix)]
#[test]
fn the_file_is_cut_short_meanwhile() {
    // (An uncompressed TIFF: width, height, bits, photometric, where the rows are,
    // samples, rows in the strip, its bytes.)
    let tags = [(256, 3000), (257, 2000), (258, 8), (262, 2), (273, 126), (277, 3), (278, 2000), (279, 18_000_000)];
    let mut tiff = [&b"II*\0\x08\0\0\0"[..], &[tags.len() as u8, 0]].concat();
    for (tag, value) in tags {
        tiff.extend([&(tag as u16).to_le_bytes()[..], &[4, 0, 1, 0, 0, 0], &(value as u32).to_le_bytes()].concat());
    }
    tiff.resize(126, 0);
    let p = program_with("cut", [tiff, pixels(3000, 2000, photo)].concat(), boxes);
    assert!(p.v().app(|a| a.picture.as_ref().unwrap().frame.is_view()));
    p.preview();
    let [before, _] = p.seen();
    assert_ne!(before[before.len() - 9..], [0; 9]);
    p.there(Key::Escape);
    assert!(p.window().is_none());
    std::fs::OpenOptions::new().write(true).open(p.path("a.png")).unwrap().set_len(1 << 20).unwrap();
    p.preview();
    assert!(p.window().is_none(), "{}", p.line());
    println!("the file cut short: {} {:?}", p.line(), p.boxes());
}

/// A picture of more bits: what the file lacks of it is said.
#[test]
fn it_says_what_is_lost() {
    let choice = Choice { format: format("png"), quality: 90, lossless: false };
    let of = |most: u8, saved: &Saved| {
        let off = compared(&whole_view(&[0; 30], (10, 1)), &[most; 30], Before::Nothing, &AtomicI32::new(0)).unwrap().off;
        describe(&choice, (9, 9), None, false, saved, &off, None)
    };
    let told = |most: u8| of(most, &Saved { lost: vec![Lost::Bits(16)], ..saved(9, 0.1) });
    assert!(told(0).ends_with("Every pixel is exactly as it was before encoding.  The 16-bit original is saved with 8 bits per channel."), "{}", told(0));
    assert!(told(3).ends_with("changed.  The 16-bit original is saved with 8 bits per channel."), "{}", told(3));
    // One that the export has all of.
    let mut whole = saved(9, 0.1);
    whole.phases.road = Road::Rich;
    let text = of(0, &whole);
    assert!(text.ends_with("nothing is lost."), "{text}");
}

/// A picture of 16 bits that can be seen through: the preview is `convert`'s file with
/// all of that, whole, cropped and turned.
#[test]
fn it_shows_what_convert_writes_of_a_rich_picture() {
    use dfv_engine::rich::{Picture, Samples};
    let (w, h) = (1200u32, 800u32);
    let values = (0..w as usize * h as usize).flat_map(|i| {
        let (x, y) = (i as u32 % w, i as u32 / w);
        [x * 50, y * 80, (x + y) * 31, if (x / 90 + y / 70) % 3 == 0 { x * 54 } else { 65_535 }].map(|v| v as u16)
    });
    let dir = Folder::new("rich-source");
    let file = dir.0.join("deep.png");
    let picture = Picture { width: w, height: h, alpha: true, samples: Samples::U16(values.collect()) };
    dfv_engine::export::png::write_rich(&file, &picture, [0, 0, w, h], Some(&adobe_rgb()), 300.0, 4, &AtomicI32::new(0)).unwrap();
    let p = program_with("rich", std::fs::read(&file).unwrap(), boxes);
    let (some, turned) = (Some(([610.5, 390.25, 501.0, 333.0], 0.0, 100.0)), Some(([600.0, 400.0, 420.0, 310.0], 12.5, 100.0)));
    let mut cases = Vec::new();
    for (key, quality) in [("png", 0), ("tiff", 0), ("tga", 0), ("gif", 0), ("jpeg", 90)] {
        cases.extend([None, some, turned].map(|crop| Case { key, quality, crop, ..WHOLE }));
    }
    cases.retain(can);
    for case in &cases {
        case.set(&mut p.s.borrow_mut(), (w, h));
        let (options, out) = options(&p.s.borrow(), (w, h));
        p.preview();
        assert_eq!(p.boxes(), [""; 0], "{options}");
        let to = p.path(&format!("x{}", format(case.key).ext));
        convert(&p.path("a.png"), &to, &options);
        let ((w, h), rgb) = picture_of(&p.dir, &to, out);
        let [before, after] = p.seen();
        assert_eq!(p.size(), (w, h), "{options}");
        assert!(after == rgb, "{options}: other pixels, {:.3} apart", apart(&after, &rgb));
        let text = p.window().unwrap().borrow().look.text.clone();
        println!("{options}: {text}");
        let bytes = std::fs::metadata(&to).unwrap().len() as f64;
        assert!(text.starts_with(&format!("Saved file: {}", words::bytes(bytes))), "{options}: {bytes}, {text}");
        if matches!(case.key, "png" | "tiff" | "tga") {
            assert!(before == after && text.contains("very pixel is exactly as"), "{options}: {text}");
        }
        assert_eq!(text.contains("The 16-bit original is saved with 8 bits per channel."), matches!(case.key, "tga" | "gif" | "jpeg"), "{text}");
        assert_eq!(text.contains("Transparency is not kept"), case.key == "jpeg", "{text}");
        std::fs::remove_file(&to).unwrap();
    }
    assert!(cases.len() >= 12);
    p.end();
}

// -------------------------------------------------------------- as a user goes on

impl Alone {
    pub(super) fn click(&self, id: Id) {
        let r = self.window.borrow().strip.tree.node(id).unwrap().rect;
        for what in [Pointer::Move, Pointer::Press, Pointer::Release] {
            self.win.hear(Event::Pointer { what, x: r.x + r.w.min(20) / 2, y: r.y + r.h / 2, mods: NONE });
        }
        self.quiet();
    }
}

/// The window's format, quality and lossless are the panel's: a change in either is
/// one in both, and "Update preview" and Enter make a preview of it.
#[test]
fn the_window_and_the_panel_say_the_same() {
    let p = program("same-values");
    p.preview();
    let node = |id: Id| p.window().unwrap().borrow().strip.tree.node(id).unwrap().clone();
    let says = |id: Id| match node(id).control {
        Control::Combo { text, .. } | Control::Number { text, .. } => text,
        Control::Tick { on } => on.to_string(),
        other => panic!("{other:?}"),
    };
    let jpeg = format("jpeg");
    assert_eq!((says(id::FORMAT), says(id::QUALITY), node(id::LOSSLESS).shown), (jpeg.label.into(), jpeg.quality.to_string(), false));
    assert_eq!(node(id::UPDATE).words, "Update preview");
    // The list: the next format down.
    p.click(id::FORMAT);
    p.there(Key::Down);
    p.there(Key::Enter);
    let now = p.s.borrow().model.format;
    assert_eq!((now.key, says(id::FORMAT)), (offered()[1].key, now.label.to_string()));
    assert_eq!((p.s.borrow().anew, node(id::QUALITY).shown), (1, now.quality != 0));
    assert_eq!(node(id::UPDATE).words, "Update preview  \u{25cf}");
    p.there(Key::Enter);
    p.wait();
    assert_eq!((node(id::UPDATE).words.as_str(), p.line()), ("Update preview", words::preview_ready(now.name())));
    // One with a quality of its own: that comes with it.
    let jxl = format("jxl");
    p.s.borrow_mut().model.keep_quality(jxl, 73, false);
    p.click(id::FORMAT);
    let down = |key: &str| offered().iter().position(|f| f.key == key).unwrap();
    (down(now.key)..down("jxl")).for_each(|_| p.there(Key::Down));
    p.there(Key::Enter);
    assert_eq!((says(id::FORMAT).as_str(), says(id::QUALITY).as_str(), node(id::QUALITY).shown), (jxl.label, "73", true));
    assert_eq!((p.s.borrow().model.format.key, p.s.borrow().model.quality(jxl)), ("jxl", (73, false)));
    // Enter begins one, but not for as long as it is held.
    p.second().hear(Event::Key { key: Key::Enter, mods: NONE, repeat: true });
    p.win().run(Duration::from_millis(50), || false);
    assert!(!p.busy() && p.window().unwrap().borrow().look.choice.format.key == now.key);
    // From the panel.
    p.s.borrow_mut().model.format = jxl;
    p.s.borrow_mut().model.keep_quality(jxl, 61, false);
    p.s.borrow().previewer.chosen(&p.s.borrow().model);
    p.quiet();
    assert_eq!((says(id::FORMAT).as_str(), says(id::QUALITY).as_str(), says(id::LOSSLESS).as_str()), (jxl.label, "61", "false"));
    // A quality typed, and Enter.
    p.click(id::QUALITY);
    p.second().hear(Event::Key { key: Key::Char('a'), mods: CTRL, repeat: false });
    p.there(Key::Char('4'));
    p.there(Key::Char('7'));
    p.there(Key::Enter);
    p.wait();
    assert_eq!(p.s.borrow().model.quality(jxl), (47, false));
    assert_eq!(p.window().unwrap().borrow().look.choice.words(), "JPEG XL, quality 47");
    p.click(id::LOSSLESS);
    assert_eq!((p.s.borrow().model.quality(jxl), node(id::QUALITY).enabled), ((47, true), false));
    p.click(id::UPDATE);
    p.wait();
    assert_eq!(p.window().unwrap().borrow().look.choice.words(), "JPEG XL, lossless");
    let [before, after] = p.seen();
    assert!(before == after);
    p.end();
}

/// The keys, the layouts, Esc, and what is remembered of it.
#[test]
fn it_is_used_and_closed() {
    let p = program("used");
    p.preview();
    let win = p.second();
    assert_eq!(win.seen(|s| (s.client, s.title.clone(), s.in_front)), ((1536, 864), format!("Export preview \u{2013} {APP_NAME}"), true));
    let zoom = || p.window().unwrap().borrow().view.zoom;
    assert_eq!(zoom(), 1.0);
    p.there(Key::Char('+'));
    assert_eq!(zoom(), 1.5);
    p.there(Key::Char('f'));
    assert!(p.window().unwrap().borrow().view.fitted);
    // One at a time: the saved one first.
    let seen = || p.window().unwrap().borrow().canvases.map(|c| c.w > 0);
    assert_eq!(seen(), [true, true]);
    p.there(Key::Char(' '));
    assert_eq!(seen(), [true, true]);
    p.click(id::TURNS);
    assert_eq!(seen(), [false, true]);
    p.there(Key::Char(' '));
    assert_eq!(seen(), [true, false]);
    p.click(id::SWAP);
    assert_eq!(seen(), [false, true]);
    // Esc while one is made: that is given up, the window stays.
    p.there(Key::Enter);
    if p.busy() {
        p.there(Key::Escape);
        assert_eq!((p.busy(), p.line().as_str()), (false, words::PREVIEW_CANCELLED));
    }
    p.quiet();
    let left = Rc::downgrade(&p.window().unwrap());
    p.there(Key::Escape);
    assert!(p.window().is_none() && win.seen(|s| s.closed));
    assert!(left.upgrade().is_none());
    assert_eq!(p.s.borrow().previewer.settings(), [("side".to_string(), "false".to_string())]);
    // Another one comes up as this one was left.
    p.preview();
    assert_eq!(seen(), [false, true]);
    // The viewer's window goes, and it with that.
    let win = p.second();
    p.win().close();
    p.quiet();
    assert!(p.win().seen(|s| s.closed) && win.seen(|s| s.closed));
    p.end();
}

/// What the settings say of the layout.
#[test]
fn the_layout_is_read() {
    let of = |lines: &[(&str, &str)]| side_by_side(&lines.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<Vec<_>>());
    assert!(of(&[]) && of(&[("side", "true")]) && of(&[("side", "false"), ("side", "true")]));
    assert!(!of(&[("side", "false")]) && !of(&[("other", "true"), ("side", "false")]));
}

/// What is asked for while one is made: another preview, another picture, a save.
#[test]
fn something_else_comes_first() {
    let p = big("else");
    // A new one takes its place, and is made with what the panel says then.
    p.key('p');
    p.win().run(Duration::from_millis(60), || false);
    p.s.borrow_mut().model.format = format("png");
    p.key('p');
    assert!(p.busy() && p.line() == words::previewing(format("png")));
    p.wait();
    assert_eq!((p.line(), p.window().unwrap().borrow().look.choice.format.key), (words::preview_ready("PNG"), "png"));
    // Another picture: it is given up, the window stays as it was.
    p.key('p');
    p.open("b.png");
    assert_eq!(p.busy(), false);
    p.v().until_shown("b.png");
    p.quiet();
    assert!(p.window().is_some() && p.line() != words::previewing(format("png")));
    p.preview();
    assert_eq!(p.size(), (300, 200));
    // A save. (No file is chosen for it.)
    p.open("a.png");
    p.v().until_shown("a.png");
    p.key('p');
    p.key('e');
    assert_eq!((p.busy(), p.line().as_str()), (false, words::PREVIEW_CANCELLED));
    p.quiet();
    // The window is closed while one is made: given up too.
    p.key('p');
    p.second().close();
    assert!(p.win().run(Duration::from_secs(5), || p.window().is_none()));
    assert_eq!((p.busy(), p.line().as_str()), (false, words::PREVIEW_CANCELLED));
    p.quiet();
    // Not while a picture is on its way.
    p.open("b.png");
    if p.v().app(|a| a.pending_path.is_some()) {
        p.key('p');
        assert!(!p.busy());
    }
    p.v().until_shown("b.png");
    p.end();
    no_folder_stays();
}

/// A second one is asked for, and can't be made when the first has ended: that is
/// said, and nothing is under way any more.
#[test]
fn what_was_to_begin_later_cannot() {
    let p = big("later");
    p.preview();
    for esc in [false, true] {
        p.key('p');
        p.key('p');
        assert!(p.s.borrow().previewer.waits() && p.busy());
        p.s.borrow_mut().model.cropping = true;
        let why = p.s.borrow().model.export(None, (6000, 4000)).unwrap_err();
        p.wait();
        if esc {
            // (Its window hasn't heard of the end yet: Esc is its own all the same.)
            p.window().unwrap().borrow_mut().says(Some("still at it"), true);
        }
        assert_eq!((p.boxes(), p.line().as_str()), (vec![why], words::NO_PREVIEW));
        assert_eq!((p.s.borrow().previewer.state(), p.s.borrow().bar.last()), (State::default(), Some(&Progress::Over)));
        if !esc {
            assert!(p.window().unwrap().borrow().hint.says().contains("Esc closes"));
        }
        p.s.borrow_mut().model.cropping = false;
    }
    p.there(Key::Escape);
    assert!(p.window().is_none());
    p.end();
}

/// While a file is saved no preview is made, whatever is pressed in the preview's
/// window, and what is said of the save stays.
#[test]
fn a_save_comes_first() {
    // (On a busy PC a save may be over before this thread has looked: once more, then.)
    assert!((0..10).any(|n| before_a_preview(&format!("save{n}"))), "it was over too soon to tell");
}

/// False: the save was over too soon to tell.
fn before_a_preview(name: &str) -> bool {
    let p = big(name);
    p.preview();
    let update = || p.window().unwrap().borrow().strip.tree.node(id::UPDATE).unwrap().enabled;
    let hint = || p.window().unwrap().borrow().hint.says().to_string();
    assert!(update());
    p.s.borrow_mut().model.format = format("jxl");
    p.win().seen(|s| s.answers.push_back(crate::viewer::os::Answer::File { path: p.path("out.jxl"), filter: 0 }));
    p.key('e');
    let saving = || p.s.borrow().saver.state().busy;
    let over = || !saving() && p.line().starts_with("Saved out.jxl");
    assert!(p.win().run(Duration::from_secs(20), || saving() && !update() || over()));
    let line = p.line();
    if over() {
        p.end();
        return false;
    }
    assert!(line.starts_with("Saving out.jxl"), "{line}");
    p.s.borrow_mut().bar.clear();
    p.there(Key::Enter);
    p.click(id::UPDATE);
    p.there(Key::Enter);
    if !saving() {
        p.wait();
        p.end();
        return false;
    }
    assert_eq!((p.busy(), p.line(), hint().starts_with("A file is being saved.")), (false, line, true));
    assert!(!p.s.borrow().bar.contains(&Progress::Over) && p.s.borrow().bar.iter().all(|p| *p != Progress::Unknown));
    assert!(p.win().run(Duration::from_secs(60), || !saving()));
    p.quiet();
    assert!(p.path("out.jxl").exists() && p.line().starts_with("Saved out.jxl"), "{}", p.line());
    assert!(update() && hint().contains("Esc closes"));
    // And afterwards it is made.
    p.there(Key::Enter);
    p.wait();
    assert_eq!(p.line(), words::preview_ready(&Choice::of(&p.s.borrow().model).words()));
    p.end();
    no_folder_stays();
    true
}

/// The tool goes while its preview's window is still to be made, as a box of the
/// viewer's is up: then no window comes.
#[test]
fn no_window_without_the_tool() {
    let p = program("nobodys");
    p.v().app(|a| a.modal = true);
    p.key('p');
    assert!(p.win().run(Duration::from_secs(60), || !p.busy()));
    p.win().run(Duration::from_millis(50), || false);
    assert!(p.window().unwrap().borrow().win() == Win::default());
    p.key('q');
    let Program { v, s, dir } = p;
    let v = v.unwrap();
    assert_eq!(Rc::strong_count(&s), 1, "the tool has gone");
    drop(s);
    v.app(|a| a.modal = false);
    v.win.post(crate::viewer::os::Msg::Tool);
    v.win.run(Duration::from_millis(100), || false);
    assert_eq!(crate::viewer::os::null::seconds(), []);
    drop((v, dir));
}

/// One that is given up doesn't go on in secret: its thread is over long before the
/// file would have been made.
#[test]
fn a_cancel_stops_the_work() {
    let p = big("stops");
    p.s.borrow_mut().model.format = format("jxl");
    p.preview();
    // (What it takes in all and what the end takes, in the same try.)
    tries::tried("given up", 8, || {
        let began = Instant::now();
        p.preview();
        let whole = began.elapsed();
        let mut ends = Vec::new();
        while ends.len() < 3 {
            p.key('p');
            if !p.win().run(whole, || matches!(p.s.borrow().previewer.state().progress, Progress::Percent(_))) {
                p.wait();
                return Err(tries::raced("it told of no rows, or was over too soon"));
            }
            let began = Instant::now();
            assert!(p.escape());
            assert!(p.win().run(Duration::from_secs(60), || p.s.borrow().previewer.ending.is_none()));
            ends.push(began.elapsed());
        }
        ends.sort();
        println!("given up after its first rows it is over after {ends:?}; done it takes {whole:?}");
        if ends[1] < whole / 3 { Ok(()) } else { Err(format!("{ends:?} of {whole:?}").into()) }
    });
    p.end();
    no_folder_stays();
}

/// A desk for a previewer without a viewer; the wants, after what is to be done
/// outside has been.
fn at_a_desk(p: &mut Previewer, picture: &(Arc<Store>, Arc<Frame>), stand_in: StandIn, opening: bool, win: Win, f: impl FnOnce(&mut Previewer, &mut Desk)) -> Vec<Want> {
    let mut desk = Desk { win, opening, ..Desk::of_test(Shown::default()) };
    desk.picture = Some(Showing { store: &picture.0, frame: &picture.1, colour: None, loaded: true, stand_in });
    f(p, &mut desk);
    let mut left = Vec::new();
    for want in desk.wants {
        match want {
            Want::Outside(job) => assert!(matches!(job(win), Told::Done(false))),
            want => left.push(want),
        }
    }
    left
}

/// Shown by the JPEG in it, a RAW file is asked for first; the preview comes when
/// it is there, or could not be read.
#[test]
fn a_raw_file_waits_for_itself() {
    let dir = Folder::new("raw");
    for name in ["a.png", "b.png"] {
        std::fs::write(dir.0.join(name), png(64, 48, None, chart)).unwrap();
    }
    let [a, b] = ["a.png", "b.png"].map(|name| {
        let store = Arc::new(Store::open(&dir.0.join(name), Budget::now()).unwrap());
        let frame = Arc::new(store.frame().unwrap());
        store.clone().start(frame.clone()).join().unwrap();
        (store, frame)
    });
    let win = Win::open((900, 640), 96);
    let model = Model::default();
    let line = |wants: &[Want]| wants.iter().rev().find_map(|w| if let Want::Say(line) = w { line.clone() } else { None });
    for (gives_up, comes) in [(false, StandIn::No), (false, StandIn::ForGood), (true, StandIn::No)] {
        let mut p = Previewer::new(boxes);
        let wants = at_a_desk(&mut p, &a, StandIn::ForNow, false, win, |p, d| p.start(&model, None, d));
        assert!(wants.iter().any(|w| matches!(w, Want::RealPicture)) && line(&wants).as_deref() == Some(WAITS_FOR_RAW));
        assert_eq!(p.state(), State::default());
        // It is asked for, as any other, and is still the stand-in.
        at_a_desk(&mut p, &a, StandIn::ForNow, true, win, |p, d| p.news(News::Opening, &model, None, d));
        at_a_desk(&mut p, &a, StandIn::ForNow, false, win, |p, d| p.news(News::StandIn, &model, None, d));
        assert!(matches!(p.step, Step::Waits(_)));
        if gives_up {
            let wants = at_a_desk(&mut p, &a, StandIn::ForNow, true, win, |p, d| assert_eq!(p.escape(d), Took::Yes));
            assert_eq!(line(&wants).as_deref(), Some(words::PREVIEW_CANCELLED));
        }
        at_a_desk(&mut p, &a, comes, false, win, |p, d| p.news(News::Picture, &model, None, d));
        assert_eq!(p.state().busy, !gives_up);
        if gives_up {
            // Another picture comes instead of it.
            at_a_desk(&mut p, &a, StandIn::ForNow, false, win, |p, d| p.start(&model, None, d));
            at_a_desk(&mut p, &b, StandIn::No, false, win, |p, d| p.news(News::Picture, &model, None, d));
            assert!(matches!(p.step, Step::None));
        }
    }
    // None of another picture that is still on its way.
    let mut p = Previewer::new(boxes);
    assert!(at_a_desk(&mut p, &a, StandIn::No, true, win, |p, d| p.start(&model, None, d)).is_empty());
    assert_eq!(p.state(), State::default());
}

/// What can't be previewed is said in words, and nothing is left on the way.
#[test]
fn it_says_why_not() {
    let p = program("why");
    p.s.borrow_mut().model.cropping = true;
    let why = p.s.borrow().model.export(None, (1200, 800)).unwrap_err();
    p.key('p');
    p.quiet();
    assert_eq!((p.busy(), p.boxes()), (false, vec![why]));
    p.end();
    // It goes wrong on the way: the disk of the temporary files is full.
    let dir = Folder::new("full");
    std::fs::write(dir.0.join("a.png"), png(64, 48, None, chart)).unwrap();
    let store = Arc::new(Store::open(&dir.0.join("a.png"), Budget::now()).unwrap());
    let picture = (store.clone(), Arc::new(store.frame().unwrap()));
    let win = Win::open((900, 640), 96);
    let mut p = Previewer::new(boxes);
    let full = Err(Refusal::Words(Error::from_errno(28)));
    let wants = at_a_desk(&mut p, &picture, StandIn::No, false, win, |p, d| p.ended(full, &Model::default(), d));
    assert!(wants.iter().any(|w| matches!(w, Want::Say(Some(line)) if line == words::NO_PREVIEW)));
    let asked = win.seen(|s| std::mem::take(&mut s.asked));
    let [Ask::Message { text, error: true, .. }] = &asked[..] else { panic!("{asked:?}") };
    assert_eq!(*text, words::preview_failed(&reason(&Refusal::Words(Error::from_errno(28)))));
    assert!(p.window.is_none());
}

/// Esc at any moment of it, in either window: answered at once, the thread soon
/// gone, and no folder left. (With whole pictures of 24 megapixels: `measure`.)
#[test]
fn it_is_given_up_at_any_moment() {
    let p = program("given-up");
    p.preview();
    let (mut stopped, mut slowest) = (0, Duration::ZERO);
    for (n, f, from) in offered().into_iter().enumerate().flat_map(|(n, f)| [0, 2, 30, 60, 81].map(|from| (n, f, from))) {
        let took = tries::within(&format!("{} from {from}%", f.key), Duration::from_millis(100), 2, || {
            p.s.borrow_mut().model.format = f;
            p.key('p');
            let far = |s: &Small| matches!(s.previewer.state().progress, Progress::Percent(now) if now >= from);
            assert!(p.win().run(Duration::from_secs(60), || !p.busy() || from == 0 || far(&p.s.borrow())));
            if !p.busy() {
                p.quiet();
                return None;
            }
            let began = Instant::now();
            if n % 2 == 0 {
                assert!(p.escape());
            } else {
                p.second().hear(Event::Key { key: Key::Escape, mods: NONE, repeat: false });
                assert!(p.win().run(Duration::from_secs(5), || !p.busy()));
            }
            let took = began.elapsed();
            assert_eq!((p.busy(), p.line().as_str()), (false, words::PREVIEW_CANCELLED));
            assert_eq!(p.s.borrow().previewer.state(), State::default());
            Some(took)
        });
        stopped += took.is_some() as usize;
        slowest = slowest.max(took.unwrap_or_default());
    }
    println!("{stopped} given up, answered after {slowest:?} at the most");
    assert!(stopped >= 30, "{stopped}");
    // The viewer's Esc is its own again.
    assert!(!p.s.borrow().previewer.state().busy && p.window().is_some());
    p.end();
    no_folder_stays();
}

/// 200 orders at random of previews, updates, cancels, other pictures, closed
/// windows, and the program's end in the middle of it: no thread, no folder, no
/// window and no picture stays in memory.
#[test]
fn nothing_stays() {
    let mut dice = Dice(872_210);
    let dir = Folder::new("stays");
    std::fs::write(dir.0.join("a.png"), png(1200, 800, Some(&adobe_rgb()), photo)).unwrap();
    std::fs::write(dir.0.join("b.png"), png(300, 200, None, |_, _| [20, 180, 60])).unwrap();
    let mut path = Some(dir);
    let (mut previews, mut middle, mut private) = (0, 0, vec![]);
    let mut longest = (Duration::ZERO, Duration::ZERO);
    for order in 0..200 {
        let p = program_of(path.take().unwrap(), "a.png", boxes);
        let mut threads: Vec<Weak<Shared>> = vec![];
        let seconds = RefCell::new(Vec::<Win>::new());
        let mut looks = vec![];
        let mut frames: Vec<Weak<Frame>> = vec![];
        let note = |threads: &mut Vec<Weak<Shared>>, looks: &mut Vec<std::rc::Weak<RefCell<Window>>>, frames: &mut Vec<Weak<Frame>>| {
            let s = p.s.borrow();
            let making = if let Step::Makes(m) = &s.previewer.step { Some(m) } else { None };
            threads.extend(making.into_iter().chain(&s.previewer.ending).map(|m| Arc::downgrade(&m.shared)));
            looks.extend(s.previewer.window.as_ref().map(Rc::downgrade));
            seconds.borrow_mut().extend(s.previewer.window.as_ref().map(|w| w.borrow().win()).filter(|w| *w != Win::default()));
            drop(s);
            frames.extend(p.v().app(|a| a.picture.as_ref().map(|p| Arc::downgrade(&p.frame))));
        };
        for _ in 0..3 + dice.below(8) {
            let second = p.window().map(|w| w.borrow().win()).filter(|w| *w != Win::default() && !w.seen(|s| s.closed));
            let there = |key| second.iter().for_each(|w| w.hear(Event::Key { key, mods: NONE, repeat: false }));
            match dice.below(12) {
                0..=2 => {
                    p.s.borrow_mut().model.format = dice.of(&offered());
                    p.key('p');
                    previews += 1;
                }
                3 | 4 => drop(p.win().run(Duration::from_millis(dice.below(40) as u64), || false)),
                5 => drop(p.escape()),
                6 => p.open(dice.of(&["a.png", "b.png"])),
                7 => p.wait(),
                8 => there(Key::Enter),
                9 => there(Key::Escape),
                10 => second.iter().for_each(|w| w.close()),
                _ => p.key('e'),
            }
            note(&mut threads, &mut looks, &mut frames);
        }
        middle += p.busy() as u32;
        // By the window's own button, or the program goes as it is.
        if dice.one(2) {
            p.win().close();
            assert!(p.win().run(Duration::from_secs(20), || p.win().seen(|s| s.closed)) || p.win().seen(|s| s.closed));
        }
        let viewers = p.win();
        let Program { v, s, dir } = p;
        let began = Instant::now();
        drop(v);
        let viewer = began.elapsed();
        drop(s);
        longest = longest.max((began.elapsed(), viewer));
        // (A tenth of a second. But a file that another program looks through is waited
        // for, so that it doesn't stay.)
        assert!(began.elapsed() < Duration::from_secs(10), "order {order}: {:?}, {viewer:?} the viewer's", began.elapsed());
        // (Its own windows go with the program's.)
        for w in seconds.into_inner() {
            assert!(w.run(Duration::from_secs(5), || w.seen(|s| s.closed)) || w.seen(|s| s.closed));
            w.seen(|s| s.shown = None);
        }
        // (The null windows' last pictures would stay for whoever asks.)
        viewers.seen(|s| s.shown = None);
        assert!(threads.iter().all(|t| t.upgrade().is_none()), "order {order}: a thread stays");
        assert!(looks.iter().all(|w| w.upgrade().is_none()), "order {order}: a window stays");
        // (The viewer's own load of one that was left may still be ending.)
        while frames.iter().any(|f| f.upgrade().is_some()) {
            assert!(began.elapsed() < Duration::from_secs(10), "order {order}: a picture stays");
            std::thread::sleep(Duration::from_millis(1));
        }
        path = Some(dir);
        if order % 50 == 49 {
            private.push(crate::viewer::steps::memory().1 >> 20);
        }
    }
    println!("{previews} previews begun, {middle} orders ended in the middle of one; private memory after each 50: {private:?} MB");
    println!("the longest end took {:?}, {:?} of it the viewer's", longest.0, longest.1);
    assert!(previews > 300 && middle > 20);
    no_folder_stays();
}
