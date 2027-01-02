//! How a tool sits in the window (PHASE6_DESIGN 4.4, "As built, P6-V3"). `Tool`
//! is all the viewer asks of one and tells it; `Desk` is what a tool is handed
//! with it: what the window shows, and where it puts down what it wants. The
//! viewer's side is `app_tools.rs`. A tool is opened with `App::open_tool` and
//! goes with `Desk::close` or `App::close_tool`, or with the window; the one
//! opened last is on top. What it leaves behind (a window of its own, a thread, a
//! file half written) its `Drop` puts away. That runs in each of these cases; when
//! the viewer closes, the window is off the screen by then and the process waits.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dfv_engine::{Frame, Header, Store};

use super::close::Choice;
use crate::viewer::cache::Cache;
use crate::viewer::colour::Screen;
use crate::viewer::os::{self, Answer, Ask, Cursor, Key, Mods, Pointer, Second, Win};
use crate::viewer::placement;
use crate::viewer::render::{BackBuffer, Rect};
use crate::viewer::ui::access::{Asked, Parts};
use crate::viewer::ui::Id;
use crate::viewer::view::View;
use crate::viewer::words::Act;

/// What the window shows now, in client pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Shown {
    /// Where the picture is drawn.
    pub canvas: Rect,
    /// The panel beside it; empty while none is open.
    pub panel: Rect,
    pub view: View,
    /// The picture's size; 0 while there is none.
    pub width: u32,
    pub height: u32,
    pub dpi: u32,
}

/// The picture on the screen.
#[derive(Clone, Copy)]
pub struct Showing<'a> {
    pub store: &'a Arc<Store>,
    pub frame: &'a Arc<Frame>,
    /// How its colours get to the screen; None: as they are.
    pub colour: Option<&'a Arc<Screen>>,
    /// Its load has ended. (`Status::error` says how.)
    pub loaded: bool,
    pub stand_in: StandIn,
}

/// Whether a camera's RAW file is shown by the JPEG in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StandIn {
    /// No: this is the picture itself.
    No,
    /// Yes. The picture itself can be had (`Desk::real_picture`), and comes as
    /// another one.
    ForNow,
    /// Yes, and it stays so: the picture itself can't be read.
    ForGood,
}

impl<'a> Showing<'a> {
    /// Its path, size, page (`asked.page`, from 0) and how many there are (`pages`).
    pub fn header(&self) -> &'a Header {
        self.store.header()
    }
}

/// What a tool made of an event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Took {
    /// Not the tool's: the viewer does with it what it always does.
    No,
    Yes,
}

/// What has happened, whoever did it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum News {
    /// Another picture is on the screen (`Desk::picture`). It is also the first
    /// thing a tool hears, there a picture or not.
    Picture,
    /// The picture's load has ended. (Not told of one that came loaded.)
    Loaded,
    /// Another picture has been asked for; or it was, and can't be had
    /// (`Desk::opening`). That it is there is `Picture`.
    Opening,
    /// `Desk::tool_open` has changed. (Told to the tools that came with the picture.)
    Tools,
    /// `Showing::stand_in` says `ForGood` from now on.
    StandIn,
    /// The canvas or the panel has another size, or the window is back from
    /// being minimised. (While it is, `Win::client` says (0, 0).)
    Layout,
    /// `Shown::dpi` is another.
    Dpi,
    /// The pointer has left the picture or the panel, where this tool had
    /// heard of it last. If it went to the other one, its `Move` comes next.
    Left,
    /// The system took the pointer away with the button held: no `Release` comes.
    Lost,
    /// A list is open in the panel (`Tool::popup`), and a button went down on the
    /// toolbar, the full-screen bar or an arrow, which is theirs as before.
    Elsewhere,
    /// The keyboard went to the panel or to the picture (`Desk::in_panel`);
    /// `back`: by Shift+Tab, so the panel's last control is the one to have it.
    Focus { back: bool },
    /// The program came to the front or went from there: ask `Win::is_front`,
    /// not now but when it matters (a caret, at its next blink).
    Front,
}

/// Done with nothing of the viewer borrowed (`app_events::after`): a question, a
/// second window, another program started. The tool gets what comes of it.
pub type Outside = Box<dyn FnOnce(Win) -> Told>;

pub enum Told {
    Answer(Answer),
    /// None: there could be no window.
    Window(Option<Win>),
    Choice(Choice),
    Done(bool),
}

/// How far something is that takes its time, in the status bar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Progress {
    #[default]
    Over,
    /// Under way, nobody knows how far.
    Unknown,
    Percent(u32),
}

/// A section of window.ini and the lines a tool has for it, all of them each
/// time. Those it doesn't name stay as they are.
pub type Section = (&'static str, Vec<(String, String)>);

/// A tool in the window. Positions are client pixels. Each call comes with the
/// viewer's state held: what makes the system call back at once (a question, a
/// second window, `Win::update`) is done by `Desk::outside`.
pub trait Tool {
    /// The width of the panel it wants beside the picture, at 96 dpi. When that
    /// changes: `Desk::relayout`. (Of several tools the topmost has the panel.)
    fn panel(&self) -> Option<f64> {
        None
    }

    /// The toolbar's button it stands for: ticked while the tool is open.
    fn button(&self) -> Option<Act> {
        None
    }

    /// A button of the toolbar that is a tool's was pressed, or its key. If none takes
    /// it, `App::tools_act` opens the tool for it, and that hears it.
    fn act(&mut self, act: Act, desk: &mut Desk) -> Took {
        let _ = (act, desk);
        Took::No
    }

    /// False: it never draws, over the picture or in the panel. Then it costs
    /// no buffer.
    fn draws(&self) -> bool {
        true
    }

    /// Draw `part`, a piece of the canvas or, if the panel is this tool's, of
    /// the panel. `buf` has the picture there, and in the panel nothing but the
    /// strips' colour. Outside `part` stands what was drawn before: whoever
    /// draws there too must draw the same again (so nothing see-through).
    fn draw(&mut self, buf: &mut BackBuffer, part: Rect, shown: &Shown);

    /// The pixels to show in place of the picture's own (a film's frame), as
    /// many, RGB. Where they are others than before: `Desk::redraw_frame`.
    fn frame(&self) -> Option<&[u8]> {
        None
    }

    /// Of the tool that plays the picture: there is no film after all. When
    /// that has turned out: `Desk::retell`.
    fn still(&self) -> bool {
        false
    }

    /// It stays in the window, but nothing of it is to be seen or under way: to those
    /// that came with the picture it isn't there (`Desk::tool_open`).
    fn rests(&self) -> bool {
        false
    }

    /// The arrows over the canvas stay away.
    fn hides_arrows(&self) -> bool {
        false
    }

    /// A list of its is open: the full-screen bar stays down.
    fn popup(&self) -> bool {
        false
    }

    /// What the status line says when there is nothing else to say, in place of
    /// the viewer's own hint and of its "Loaded ...".
    fn hint(&self) -> Option<&str> {
        None
    }

    /// The left button and the pointer over the canvas or, if the panel is this
    /// tool's, over the panel. After a press it took, all comes here until the
    /// release, from anywhere. (While another button moves the picture, nothing
    /// does.)
    fn pointer(&mut self, what: Pointer, x: i32, y: i32, mods: Mods, desk: &mut Desk) -> Took {
        let _ = (what, x, y, mods, desk);
        Took::No
    }

    /// The pointer's shape at (x, y), asked after each event; None: the viewer's own.
    fn cursor(&self, x: i32, y: i32, shown: &Shown) -> Option<Cursor> {
        let _ = (x, y, shown);
        None
    }

    /// `delta`: 120 for a notch of the wheel, away from the user.
    fn wheel(&mut self, x: i32, y: i32, delta: i32, mods: Mods, desk: &mut Desk) -> Took {
        let _ = (x, y, delta, mods, desk);
        Took::No
    }

    /// The tool whose panel has the keyboard is asked first, then the topmost.
    /// Of Escape only what is open within the tool is meant here, such as a
    /// list: what else it does is `escape`. `repeat`: the key is still held and
    /// the system sends it again.
    fn key(&mut self, key: Key, mods: Mods, repeat: bool, desk: &mut Desk) -> Took {
        let _ = (key, mods, repeat, desk);
        Took::No
    }

    /// Esc, not in full screen: give up what makes it `busy`, else close. The
    /// busy tools are asked first. Once for each press, not again while it is held.
    fn escape(&mut self, desk: &mut Desk) -> Took {
        let _ = desk;
        Took::No
    }

    /// Files were dropped on the window, where the pointer is now
    /// (`Win::pointer`); if no tool takes them the first is opened. (Not asked
    /// while a tool is busy: they are refused.)
    fn dropped(&mut self, files: &[PathBuf], desk: &mut Desk) -> Took {
        let _ = (files, desk);
        Took::No
    }

    fn news(&mut self, news: News, desk: &mut Desk) {
        let _ = (news, desk);
    }

    /// The time of `due` has come, or `Msg::Tool` was posted: by a thread of a
    /// tool's or by the viewer. So look whether there is news.
    fn tick(&mut self, desk: &mut Desk) {
        let _ = desk;
    }

    /// When `tick` is wanted; None: not at all, and no timer runs.
    fn due(&self) -> Option<Instant> {
        None
    }

    /// What `Desk::{outside, ask, second}` led to.
    fn told(&mut self, told: Told, desk: &mut Desk) {
        let _ = (told, desk);
    }

    /// Something is being saved or made: no other picture is opened meanwhile.
    fn busy(&self) -> bool {
        false
    }

    /// Whether the window may close. Who says no can ask why (`Desk::ask`), and
    /// have it closed later (`Desk::close_window`).
    fn closing(&mut self, desk: &mut Desk) -> bool {
        let _ = desk;
        !self.busy()
    }

    /// What window.ini is to keep of it, asked when it goes or the window does.
    fn settings(&self) -> Vec<Section> {
        Vec::new()
    }

    /// What it shows, for a screen reader: asked only while one listens. (Of a `Host`,
    /// `Host::parts`.) `parts.of` and `parts.inside` are set.
    fn parts(&self, parts: &mut Parts) {
        let _ = parts;
    }

    /// A reader wants `what` done with control `id` of those: it does what a click or
    /// the keys do (of a `Host`, it hears `Event::Asked`).
    fn asked(&mut self, id: Id, what: Asked, desk: &mut Desk) {
        let _ = (id, what, desk);
    }

    /// For the test pipe: how it stands and where its controls are, as JSON.
    fn stands(&self) -> Option<String> {
        None
    }
}

/// What a tool wants of the viewer: the calls of `Desk` by their names.
pub enum Want {
    Redraw(Rect),
    RedrawFrame(Rect),
    Relayout,
    Say(Option<String>),
    Retell,
    Progress(Progress),
    Focus(bool),
    Open(PathBuf),
    OpenPage(u32),
    OpenTool(Box<dyn Tool>),
    Outside(Outside),
    RealPicture,
    Smooth(bool),
    Close,
    CloseWindow,
}

/// What a tool is handed with every call.
pub struct Desk<'a> {
    pub win: Win,
    /// The time now, for `due`.
    pub now: Instant,
    pub shown: Shown,
    pub picture: Option<Showing<'a>>,
    /// Another picture has been asked for and isn't there yet: no time to start
    /// a save or a preview of this one (1.1.0's `can_save_now`).
    pub opening: bool,
    /// Another tool is open beside this one, not counting those that came with
    /// the picture: a crop, an export or a preview.
    pub tool_open: bool,
    /// What is drawn goes over the network (`remote`).
    pub remote: bool,
    /// Enlarged, the picture is smooth, not squares.
    pub smooth: bool,
    /// The keyboard is the panel's, not the picture's.
    pub in_panel: bool,
    /// What tools have given for window.ini since the start.
    pub given: &'a [Section],
    /// The pictures read ahead: whoever puts a file in the place of one of them has
    /// it let go of first (`Cache::let_go`).
    pub ahead: Option<&'static Cache>,
    /// Done in this order as soon as the call is over.
    pub wants: Vec<Want>,
}

impl Desk<'_> {
    /// Draw this part of the canvas or the panel again; nothing else is.
    pub fn redraw(&mut self, part: Rect) {
        self.wants.push(Want::Redraw(part));
    }

    /// `Tool::frame` gives other pixels than before in `part`, which is in the
    /// picture's pixels: what of the canvas shows them is drawn, no more.
    pub fn redraw_frame(&mut self, part: Rect) {
        self.wants.push(Want::RedrawFrame(part));
    }

    /// `Tool::panel` gives another width than before, or none any more.
    pub fn relayout(&mut self) {
        self.wants.push(Want::Relayout);
    }

    /// The status line; None: the hint again.
    pub fn say(&mut self, text: Option<String>) {
        self.wants.push(Want::Say(text));
    }

    /// The status line as after the picture's load.
    pub fn retell(&mut self) {
        self.wants.push(Want::Retell);
    }

    pub fn progress(&mut self, how_far: Progress) {
        self.wants.push(Want::Progress(how_far));
    }

    /// Give the keyboard to the panel or to the picture.
    pub fn focus(&mut self, in_panel: bool) {
        self.wants.push(Want::Focus(in_panel));
    }

    /// Open another picture, or another page of this one's file (from 0).
    /// Refused while a tool is busy, as for the user.
    pub fn open(&mut self, path: PathBuf) {
        self.wants.push(Want::Open(path));
    }

    pub fn open_page(&mut self, page: u32) {
        self.wants.push(Want::OpenPage(page));
    }

    /// Open a tool on top of this one.
    pub fn open_tool(&mut self, tool: Box<dyn Tool>) {
        self.wants.push(Want::OpenTool(tool));
    }

    /// Do this outside every handler; `Tool::told` hears what came of it. It is
    /// done also when the tool closes first: then nobody hears.
    pub fn outside(&mut self, job: Outside) {
        self.wants.push(Want::Outside(job));
    }

    pub fn ask(&mut self, question: Ask) {
        self.outside(Box::new(move |win| Told::Answer(os::ask(win, &question))));
    }

    /// Open a second window (`Win::second`). It is the tool's to close, also when
    /// the tool goes, until `Event::Closed` has said that it is gone.
    pub fn second(&mut self, title: String, client: (i32, i32), inside: Rc<RefCell<dyn Second>>) {
        self.outside(Box::new(move |win| Told::Window(win.second(&title, client, inside))));
    }

    /// Have the picture itself read, where the JPEG in a RAW file stands for it: the
    /// viewer stays on that until somebody needs more. Asked twice is asked once.
    pub fn real_picture(&mut self) {
        self.wants.push(Want::RealPicture);
    }

    /// The setting: enlarged pictures are smooth from now on, or squares.
    pub fn smooth_pictures(&mut self, on: bool) {
        self.wants.push(Want::Smooth(on));
    }

    /// Close this tool.
    pub fn close(&mut self) {
        self.wants.push(Want::Close);
    }

    /// Close the viewer's window: the tools are asked again (`Tool::closing`).
    pub fn close_window(&mut self) {
        self.wants.push(Want::CloseWindow);
    }

    /// The lines of a section of window.ini, read now; what a tool gave last
    /// (`Tool::settings`) stands at the end.
    pub fn settings(&self, section: &str) -> Vec<(String, String)> {
        let mut lines = placement::section(section);
        lines.extend(self.given.iter().filter(|s| s.0 == section).flat_map(|s| s.1.iter().cloned()));
        lines
    }
}

/// A desk for a tool's own tests: no window, no picture.
#[cfg(test)]
impl Desk<'_> {
    pub fn of_test(shown: Shown) -> Desk<'static> {
        let (win, now) = (Win::default(), Instant::now());
        Desk { win, now, shown, picture: None, opening: false, tool_open: false, remote: false, smooth: true, in_panel: false, given: &[], ahead: None, wants: Vec::new() }
    }
}

/// Where the pointer is, for the tools.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    Picture,
    Panel,
}

pub struct Open {
    pub id: u32,
    pub tool: Box<dyn Tool>,
    /// It came with the picture, and goes with it.
    pub with_picture: bool,
}

/// The tools open now, and what the viewer keeps for them. Without any it is
/// a few empty fields.
#[derive(Default)]
pub struct Tools {
    /// The topmost last.
    pub open: Vec<Open>,
    pub last: u32,
    /// Whose panel has the keyboard; None: the picture has it.
    pub keys: Option<u32>,
    /// Who took the press, and where: it has the pointer until the release.
    pub held: Option<(u32, Place)>,
    /// Where the pointer was over the tools last.
    pub under: Option<Place>,
    /// The pointer's shape a tool gave.
    pub cursor: Option<Cursor>,
    /// What `TOOL_TIMER` is set for.
    pub armed: Option<Instant>,
    /// The window as it is shown: the back buffer with the tools drawn over it.
    pub over: Option<BackBuffer>,
    /// The parts of it that are to be made anew.
    pub stale: RefCell<Vec<Rect>>,
    pub jobs: VecDeque<(u32, Outside)>,
    /// One of them is under way.
    pub working: bool,
    /// Whose progress the status bar shows.
    pub progress: (u32, Progress),
    pub given: Vec<Section>,
    /// `Desk::tool_open` as those that came with the picture heard of it last.
    pub beside: bool,
    /// The time as a test has it.
    #[cfg(test)]
    pub clock: Option<Instant>,
}

impl Tools {
    pub fn any(&self) -> bool {
        !self.open.is_empty()
    }

    pub fn now(&self) -> Instant {
        #[cfg(test)]
        if let Some(t) = self.clock {
            return t;
        }
        Instant::now()
    }

    /// `TOOL_TIMER` ought to have come by now. (The system has it wait while
    /// other events come, as when the pointer is dragged.)
    pub fn overdue(&self) -> bool {
        self.armed.is_some_and(|t| self.now() > t + Duration::from_millis(16))
    }

    /// One of them has the pointer, though it may have gone meanwhile.
    pub fn holding(&self) -> bool {
        self.held.is_some()
    }

    /// From the topmost down.
    pub fn ids(&self) -> Vec<u32> {
        self.open.iter().rev().map(|o| o.id).collect()
    }

    fn has(&self, what: impl Fn(&dyn Tool) -> bool) -> bool {
        self.open.iter().any(|o| what(&*o.tool))
    }

    /// One that didn't come with the picture is open, and does not rest.
    pub fn others(&self) -> bool {
        self.open.iter().any(|o| !o.with_picture && !o.tool.rests())
    }

    pub fn busy(&self) -> bool {
        self.has(|t| t.busy())
    }

    pub fn draw(&self) -> bool {
        self.has(|t| t.draws())
    }

    pub fn still(&self) -> bool {
        self.has(|t| t.still())
    }

    pub fn hide_arrows(&self) -> bool {
        self.has(|t| t.hides_arrows())
    }

    pub fn popup(&self) -> bool {
        self.has(|t| t.popup())
    }

    /// The tool that stands for this button.
    pub fn of(&self, button: Act) -> Option<u32> {
        self.open.iter().find(|o| o.tool.button() == Some(button)).map(|o| o.id)
    }

    /// Whose panel it is, and how wide.
    pub fn panel(&self) -> Option<(u32, f64)> {
        self.open.iter().rev().find_map(|o| Some((o.id, o.tool.panel()?)))
    }

    pub fn hint(&self) -> Option<&str> {
        self.open.iter().rev().find_map(|o| o.tool.hint())
    }

    /// The pixels shown in place of a `w` x `h` picture's own.
    pub fn frame(&self, w: u32, h: u32) -> Option<&[u8]> {
        let size = w as usize * h as usize * 3;
        self.open.iter().rev().find_map(|o| o.tool.frame()).filter(|f| f.len() == size && size > 0)
    }

    /// Who hears of the pointer there.
    pub fn at(&self, place: Place) -> Vec<u32> {
        match place {
            Place::Picture => self.ids(),
            Place::Panel => self.panel().map(|p| p.0).into_iter().collect(),
        }
    }

    /// Keep what a tool gave for window.ini, in place of what it gave before.
    pub fn keep(&mut self, sections: Vec<Section>) {
        for new in sections {
            match self.given.iter_mut().find(|s| s.0 == new.0) {
                Some(s) => *s = new,
                None => self.given.push(new),
            }
        }
    }

    /// `part` (None: all) of the window is to be shown again.
    pub fn stale(&self, part: Option<Rect>) {
        let all = Rect { x: 0, y: 0, w: i32::MAX, h: i32::MAX };
        let mut stale = self.stale.borrow_mut();
        let part = part.unwrap_or(all);
        if part == all || stale.len() >= 32 {
            // (More than that is not worth telling apart.)
            stale.clear();
            stale.push(all);
        } else if stale.first() != Some(&all) && !stale.contains(&part) {
            stale.push(part);
        }
    }
}
