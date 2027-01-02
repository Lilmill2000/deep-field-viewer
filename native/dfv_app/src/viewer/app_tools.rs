//! The tools in the window (PHASE6_DESIGN 4.4): `tools/slot.rs` says what one
//! is; here the viewer asks them and does what they want. While none is open an
//! event costs a look at an empty list, and nothing else here runs.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use dfv_engine::work;

use super::opener::{self, Trigger};
use super::os::{Cursor, Key, Mods, Msg, Pointer};
use super::render::{BackBuffer, Rect};
use super::tools::slot::{Desk, News, Open, Outside, Place, Progress, Showing, Shown, StandIn, Told, Took, Tool, Want};
use super::tools::crop::Crop;
use super::tools::player;
use super::tools::settings::Settings;
use super::{arrows, chrome, render, words, App, TOOL_TIMER};

impl App {
    // ------------------------------------------------------------ coming and going

    /// Open a tool on top of the others. Gives its number, for `close_tool`.
    pub(super) fn open_tool(&mut self, tool: Box<dyn Tool>) -> u32 {
        self.add_tool(tool, false)
    }

    /// `with_picture`: it lies under the others, and goes when another picture comes.
    #[inline(never)]
    pub(super) fn add_tool(&mut self, tool: Box<dyn Tool>, with_picture: bool) -> u32 {
        self.tools.last += 1;
        let id = self.tools.last;
        let at = if with_picture { 0 } else { self.tools.open.len() };
        let (draws, frame) = (tool.draws(), tool.frame().is_some());
        self.tools.open.insert(at, Open { id, tool, with_picture });
        self.panel_owner();
        if !with_picture {
            self.tell_beside();
        }
        self.inform(id, News::Picture);
        self.lay_tools(draws, frame);
        if self.tools.hint().is_some() {
            self.settle(String::new());
        }
        if self.tools.hide_arrows() {
            self.hide_arrows();
        }
        self.refresh_chrome(false);
        id
    }

    /// A tool has come or gone, one that `draws` or has a `frame` of its own; or
    /// one's panel is another.
    #[inline(never)]
    fn lay_tools(&mut self, draws: bool, frame: bool) {
        if frame {
            self.redraw_frame(WHOLE);
        }
        if !self.on_size() {
            if draws {
                self.invalidate(Some(self.layout.canvas));
            }
            if self.layout.panel.w > 0 {
                // (As wide as before, but maybe another tool's.)
                self.invalidate(Some(self.layout.panel));
            }
        }
    }

    /// Close tool `id`, if it is open.
    #[inline(never)]
    pub(super) fn close_tool(&mut self, id: u32) {
        let had_hint = self.tools.hint().is_some();
        let Some(gone) = self.take_tool(id) else { return };
        if had_hint {
            self.settle(String::new());
        }
        self.lay_tools(gone.draws(), gone.frame().is_some());
        drop(gone);
        self.tell_beside();
        self.show_cursor(None);
        self.refresh_chrome(false);
        self.arm_tools();
    }

    /// Tool `id` out of the window, which is still to be drawn without it.
    #[inline(never)]
    fn take_tool(&mut self, id: u32) -> Option<Box<dyn Tool>> {
        let i = self.tools.open.iter().position(|o| o.id == id)?;
        self.tools.keys = self.tools.keys.filter(|k| *k != id);
        let tool = self.tools.open.remove(i).tool;
        self.tools.keep(tool.settings());
        if self.tools.progress.0 == id {
            self.tool_progress(id, Progress::Over);
        }
        if !self.tools.any() {
            self.tools.over = None;
            self.tools.under = None;
            self.tools.stale.borrow_mut().clear();
        }
        Some(tool)
    }

    /// Another picture has just taken the place of the last one, not drawn
    /// yet: the tools that came with that one go.
    pub(super) fn drop_picture_tools(&mut self) {
        while let Some(id) = self.tools.open.iter().find(|o| o.with_picture).map(|o| o.id) {
            self.take_tool(id);
            // (Nobody else would stop its timer.)
            self.arm_tools();
        }
    }

    /// The picture is on the screen, or will be with the next paint: the tools hear of it.
    pub(super) fn new_picture(&mut self) {
        if self.tools.any() {
            self.on_size();
            self.tell(News::Picture);
        }
    }

    /// Its first frame is up: the tools that come with it.
    pub(super) fn picture_tools(&mut self) {
        let Some(p) = self.showing() else { return };
        if let Some(tool) = player::of(&p) {
            self.add_tool(tool, true);
        }
    }

    /// Crop or "Save as", by its button or its key: whichever tool takes it, else
    /// `Crop`, made now, which has both (nothing of it is there before). Not before the
    /// first frame.
    #[inline(never)]
    pub(super) fn tools_act(&mut self, act: words::Act) -> bool {
        if !self.after_first_done {
            return false;
        }
        let mut hear = |t: &mut dyn Tool, d: &mut Desk| t.act(act, d);
        if self.offer(Place::Picture, &mut hear).is_none() {
            self.open_tool(Box::<Crop>::default());
            self.offer(Place::Picture, &mut hear);
        }
        true
    }

    /// The settings. Not before the first frame, and not twice.
    #[inline(never)]
    pub(super) fn settings(&mut self) -> bool {
        let can = self.after_first_done && !self.tools.busy() && !self.full;
        if can {
            self.open_tool(Box::new(Settings::new(self.smooth)));
        }
        can
    }

    // ------------------------------------------------------------------ asking

    /// What the window shows.
    fn shown(&self) -> Shown {
        let size = self.showing().map(|p| (p.header().width, p.header().height));
        let (width, height) = size.unwrap_or_default();
        Shown { canvas: self.layout.canvas, panel: self.layout.panel, view: self.view, width, height, dpi: self.dpi() }
    }

    fn showing(&self) -> Option<Showing<'_>> {
        self.picture.as_ref().map(|p| Showing {
            store: &p.store,
            frame: &p.frame,
            colour: p.colour.as_ref(),
            loaded: self.loaded.is_some(),
            stand_in: match (p.raw == opener::Raw::Preview, p.real_failed) {
                (false, _) => StandIn::No,
                (true, false) => StandIn::ForNow,
                (true, true) => StandIn::ForGood,
            },
        })
    }

    /// Ask tool `id`, then do what it wants. True: it took that. (Never made
    /// anew for each caller: it is large, and with no tool open it isn't run.)
    #[inline(never)]
    pub(super) fn call(&mut self, id: u32, f: &mut dyn FnMut(&mut dyn Tool, &mut Desk) -> Took) -> bool {
        let Some(i) = self.tools.open.iter().position(|o| o.id == id) else { return false };
        // (Out of the list meanwhile, so that it can be shown the rest.)
        let mut open = self.tools.open.remove(i);
        let mut desk = Desk {
            win: self.win,
            now: self.tools.now(),
            shown: self.shown(),
            picture: self.showing(),
            opening: self.pending_path.is_some(),
            tool_open: self.tools.others(),
            remote: self.remote.on,
            smooth: self.smoothing(),
            in_panel: self.tools.keys.is_some(),
            given: &self.tools.given,
            ahead: Some(self.cache),
            wants: Vec::new(),
        };
        let took = f(&mut *open.tool, &mut desk);
        let wants = desk.wants;
        self.tools.open.insert(i, open);
        self.grant(id, wants);
        took == Took::Yes
    }

    #[inline(never)]
    fn inform(&mut self, id: u32, news: News) {
        self.call(id, &mut |t, d| {
            t.news(news, d);
            Took::No
        });
    }

    fn grant(&mut self, id: u32, wants: Vec<Want>) {
        if wants.iter().any(|w| matches!(w, Want::RealPicture)) {
            // (First: what the tool says of its waiting is the line then.)
            self.want_real();
        }
        for want in wants {
            match want {
                Want::Redraw(part) => self.invalidate(Some(part)),
                Want::RedrawFrame(part) => self.redraw_frame(part),
                Want::Relayout => {
                    self.panel_owner();
                    self.lay_tools(false, false);
                    if self.tools.hide_arrows() {
                        self.hide_arrows();
                    }
                    if let (Some(_), Some((x, y))) = (self.tools.cursor, self.last_pointer) {
                        self.tools_cursor(x, y);
                    }
                }
                Want::Say(text) => {
                    match text {
                        Some(text) => self.say(text),
                        None => self.settle(String::new()),
                    }
                    self.refresh_chrome(false);
                }
                Want::Retell => {
                    self.settle(self.loaded_note.clone());
                    self.refresh_chrome(false);
                }
                Want::Progress(p) => {
                    self.tool_progress(id, p);
                    self.refresh_chrome(false);
                }
                Want::Focus(in_panel) => self.give_focus(in_panel, false),
                Want::Open(path) => self.open_path(path, Trigger::Open),
                Want::OpenPage(page) => self.open_page(page),
                Want::OpenTool(tool) => {
                    self.open_tool(tool);
                }
                Want::Outside(job) => {
                    // Done by `app_events::after`, which that message ends with.
                    self.tools.jobs.push_back((id, job));
                    self.win.post(Msg::Tool);
                }
                Want::RealPicture => {}
                Want::Smooth(on) => self.set_smooth(on),
                Want::Close => self.close_tool(id),
                Want::CloseWindow => self.win.close(),
            }
        }
        if self.tools.beside != self.tools.others() {
            // (One that stays in the window has come out, or rests again.)
            self.tell_beside();
        }
        self.arm_tools();
    }

    /// Every tool hears it.
    #[inline(never)]
    pub(super) fn tell(&mut self, news: News) {
        for id in self.tools.ids() {
            self.inform(id, news);
        }
    }

    /// Another tool has come or gone: those of the picture hear of it.
    pub(super) fn tell_beside(&mut self) {
        self.tools.beside = self.tools.others();
        let ids: Vec<u32> = self.tools.open.iter().filter(|o| o.with_picture).map(|o| o.id).collect();
        for id in ids {
            self.inform(id, News::Tools);
        }
    }

    /// The tools at `place`, the topmost first, until one takes it.
    #[inline(never)]
    fn offer(&mut self, place: Place, f: &mut dyn FnMut(&mut dyn Tool, &mut Desk) -> Took) -> Option<u32> {
        self.tools.at(place).into_iter().find(|&id| self.call(id, f))
    }

    // ------------------------------------------------------------- the pointer

    /// Whose the pointer is at client (x, y); None: the viewer's own, as over
    /// the full-screen bar and the arrows. (The waiting preview is no picture.)
    fn place_at(&self, x: i32, y: i32) -> Option<Place> {
        let inside = |r: Rect| arrows::inside(r, x, y);
        if self.bar.rect().is_some_and(inside) || self.arrow_at(x, y).is_some() {
            None
        } else if inside(self.layout.panel) {
            Some(Place::Panel)
        } else {
            (inside(self.layout.canvas) && self.waiting.is_none()).then_some(Place::Picture)
        }
    }

    /// The pointer is over `place` now: who heard of it elsewhere hears that it left.
    pub(super) fn tools_under(&mut self, place: Option<Place>) {
        if place == self.tools.under {
            return;
        }
        if let Some(was) = std::mem::replace(&mut self.tools.under, place) {
            self.offer(was, &mut |t, d| {
                t.news(News::Left, d);
                Took::No
            });
        }
    }

    /// The pointer moved. True: a tool took that.
    #[inline(never)]
    pub(super) fn tools_move(&mut self, x: i32, y: i32, buttons: bool, mods: Mods) -> bool {
        if let Some((id, place)) = self.tools.held {
            self.last_pointer = Some((x, y));
            if place == Place::Picture {
                // The pixel label goes along, as while the picture is dragged.
                self.hover(x, y);
                self.refresh_chrome(false);
            }
            self.call(id, &mut |t, d| t.pointer(Pointer::Move, x, y, mods, d));
            self.tools_cursor(x, y);
            return true;
        }
        if buttons || self.drag.is_some() {
            return false;
        }
        self.track(x, y);
        let place = self.place_at(x, y);
        self.tools_under(place);
        let took = place.and_then(|p| self.offer(p, &mut |t, d| t.pointer(Pointer::Move, x, y, mods, d)));
        self.tools_cursor(x, y);
        // (Over the panel the viewer only forgets what was under the pointer.)
        if took.is_none() || place == Some(Place::Panel) {
            return false;
        }
        self.forget_pointer();
        true
    }

    /// A button goes down at client (x, y): where that is nobody's but the viewer's,
    /// a list that is open in the panel hears of it.
    pub(super) fn tools_elsewhere(&mut self, x: i32, y: i32) {
        if self.tools.popup() && !self.tools.holding() && self.place_at(x, y).is_none() {
            if let Some((id, _)) = self.tools.panel() {
                self.inform(id, News::Elsewhere);
            }
        }
    }

    /// A button went down over what may be a tool's. True: a tool has the
    /// pointer now, and it is to be captured.
    #[inline(never)]
    pub(super) fn tools_press(&mut self, what: Pointer, x: i32, y: i32, left: bool, mods: Mods) -> bool {
        if !self.tools.any() || self.drag.is_some() {
            return false;
        }
        let Some(place) = self.place_at(x, y) else { return false };
        self.give_focus(place == Place::Panel, false);
        if !left {
            return false;
        }
        let Some(id) = self.offer(place, &mut |t, d| t.pointer(what, x, y, mods, d)) else { return false };
        self.tools.held = Some((id, place));
        self.tools_cursor(x, y);
        true
    }

    /// The left button came up. True: a tool had the pointer.
    pub(super) fn tools_release(&mut self, x: i32, y: i32, mods: Mods) -> bool {
        let Some((id, _)) = self.tools.held.take() else { return false };
        self.call(id, &mut |t, d| t.pointer(Pointer::Release, x, y, mods, d));
        let place = self.place_at(x, y);
        self.tools_under(place);
        self.tools_cursor(x, y);
        true
    }

    /// The system took the pointer away.
    pub(super) fn tools_lost(&mut self) {
        if let Some((id, _)) = self.tools.held.take() {
            self.inform(id, News::Lost);
        }
    }

    pub(super) fn tools_wheel(&mut self, x: i32, y: i32, delta: i32, mods: Mods) -> bool {
        let Some(place) = self.place_at(x, y) else { return false };
        self.offer(place, &mut |t, d| t.wheel(x, y, delta, mods, d)).is_some()
    }

    /// The pointer's shape at (x, y), as the tools there have it.
    #[inline(never)]
    fn tools_cursor(&mut self, x: i32, y: i32) {
        let shown = self.shown();
        // (The one that holds the pointer, else all there; a panel is one's only.)
        let one = match (self.tools.held, self.place_at(x, y)) {
            (Some((id, _)), _) => Some(id),
            (None, None) => return self.show_cursor(None),
            (None, Some(Place::Panel)) => self.tools.panel().map(|p| p.0),
            (None, Some(Place::Picture)) => None,
        };
        let there = self.tools.open.iter().rev().filter(|o| one.is_none_or(|id| o.id == id));
        let shape = there.filter_map(|o| o.tool.cursor(x, y, &shown)).next();
        self.show_cursor(shape);
    }

    /// The pointer's shape from now on, if a tool has one or had one.
    fn show_cursor(&mut self, shape: Option<Cursor>) {
        let was = std::mem::replace(&mut self.tools.cursor, shape);
        if self.drag.is_none() && (shape.is_some() || was.is_some()) {
            self.win.cursor(self.cursor().unwrap_or_default());
        }
    }

    // ---------------------------------------------------------------- the keys

    pub(super) fn tools_key(&mut self, key: Key, mods: Mods, repeat: bool) -> bool {
        let mut ids = self.tools.ids();
        if let Some(id) = self.tools.keys {
            ids.retain(|i| *i != id);
            ids.insert(0, id);
        }
        ids.into_iter().any(|id| self.call(id, &mut |t, d| t.key(key, mods, repeat, d)))
    }

    /// Esc, not in full screen: a running save first, then the others.
    pub(super) fn tools_escape(&mut self) -> bool {
        let busy = |a: &App, id: u32| a.tools.open.iter().any(|o| o.id == id && o.tool.busy());
        let (first, then): (Vec<u32>, Vec<u32>) = self.tools.ids().into_iter().partition(|&id| busy(self, id));
        first.into_iter().chain(then).any(|id| self.call(id, &mut |t, d| t.escape(d)))
    }

    /// Tab (`back`: with Shift): from the picture into the panel, and out of it
    /// again when the panel has no use for it.
    pub(super) fn tools_tab(&mut self, back: bool) -> bool {
        self.give_focus(self.tools.keys.is_none(), back);
        self.tools.panel().is_some()
    }

    #[inline(never)]
    pub(super) fn give_focus(&mut self, in_panel: bool, back: bool) {
        let to = self.tools.panel().map(|p| p.0).filter(|_| in_panel);
        let was = std::mem::replace(&mut self.tools.keys, to);
        if let (true, Some(id)) = (was != to, to.or(was)) {
            self.inform(id, News::Focus { back });
        }
    }

    /// The panel may be another tool's now, or gone: the keyboard doesn't stay
    /// with it.
    fn panel_owner(&mut self) {
        if self.tools.keys.is_some_and(|k| self.tools.panel().is_none_or(|p| p.0 != k)) {
            self.give_focus(false, false);
        }
    }

    // --------------------------------------------------------------- the others

    /// Files dropped on the window. True: that is all that is done with them.
    pub(super) fn tools_drop(&mut self, files: &[PathBuf]) -> bool {
        self.tools.busy() || self.offer(Place::Picture, &mut |t, d| t.dropped(files, d)).is_some()
    }

    /// `Tool::tick`: for all (`Msg::Tool`), or for those whose time has come.
    #[inline(never)]
    pub(super) fn tools_tick(&mut self, timed: bool) {
        if timed {
            self.win.stop_timer(TOOL_TIMER);
            self.tools.armed = None;
        }
        // (A timer may come a moment early.)
        let now = self.tools.now() + Duration::from_millis(2);
        for id in self.tools.ids() {
            let due = self.tools.open.iter().any(|o| o.id == id && o.tool.due().is_some_and(|t| t <= now));
            if due || !timed {
                self.call(id, &mut |t, d| {
                    t.tick(d);
                    Took::No
                });
            }
        }
        self.arm_tools();
    }

    /// `TOOL_TIMER` for the tool that is due first; none runs when none is.
    fn arm_tools(&mut self) {
        let due = self.tools.open.iter().filter_map(|o| o.tool.due()).min();
        if due == self.tools.armed {
            return;
        }
        self.tools.armed = due;
        match due {
            Some(at) => {
                let ms = at.saturating_duration_since(self.tools.now()).as_secs_f64() * 1e3;
                self.win.timer(TOOL_TIMER, ms.ceil().clamp(1.0, 1e9) as u32);
            }
            None => self.win.stop_timer(TOOL_TIMER),
        }
    }

    /// What a tool wants done outside every handler, one at a time, and not
    /// while the viewer has a box or a dialog up.
    pub(super) fn next_job(&mut self) -> Option<(u32, Outside)> {
        if self.modal {
            return None;
        }
        let job = self.tools.jobs.pop_front()?;
        (self.tools.working, self.modal) = (true, true);
        Some(job)
    }

    pub(super) fn job_done(&mut self, id: u32, told: Told) {
        (self.tools.working, self.modal) = (false, false);
        let mut told = Some(told);
        self.call(id, &mut |t, d| {
            t.told(told.take().unwrap_or(Told::Done(false)), d);
            Took::No
        });
        // (The tool has gone meanwhile: nobody else knows of its window.)
        if let Some(Told::Window(Some(w))) = told {
            w.close();
        }
    }

    /// Whether the tools let the window close; it does right after, so what
    /// they have for window.ini is written with its place.
    pub(super) fn may_close(&mut self) -> bool {
        // (While a tool's question is open the window stays.)
        let ids = self.tools.ids();
        if self.tools.working || ids.into_iter().any(|id| self.call(id, &mut |t, d| if t.closing(d) { Took::No } else { Took::Yes })) {
            return false;
        }
        for i in 0..self.tools.open.len() {
            let sections = self.tools.open[i].tool.settings();
            self.tools.keep(sections);
        }
        self.save_place();
        true
    }

    // -------------------------------------------------------------- the strips

    /// The line when nothing else is to be said: a tool's hint, else `note`,
    /// else how the picture is moved; of one that plays, how that is stopped.
    #[inline(never)]
    pub(super) fn settle(&mut self, note: String) {
        let hint = self.tools.hint().map(String::from);
        let plays = self.showing().is_some_and(|p| player::plays(&p)) && !self.tools.still() && !self.tools.others();
        self.say(hint.unwrap_or_else(|| match (note.is_empty(), plays) {
            (true, false) => words::VIEW_HINT.into(),
            (true, true) => format!("{}  \u{b7}  {}", player::HINT, words::VIEW_HINT),
            (false, false) => note,
            (false, true) => format!("{note}  \u{b7}  {}", player::HINT),
        }));
    }

    /// The loading bar shows how far the tool is; afterwards the load again, if one runs.
    fn tool_progress(&mut self, id: u32, p: Progress) {
        // (Of one that has gone nobody would say when it is over.)
        let p = if self.tools.open.iter().any(|o| o.id == id) { p } else { Progress::Over };
        if p == Progress::Over && self.tools.progress.0 != id {
            // Another's is shown, or none.
            return;
        }
        self.tools.progress = (id, p);
        if p == Progress::Over {
            self.load_bar();
        }
    }

    /// The loading bar as the picture has it: its load, or a RAW's real decode that is awaited.
    #[inline(never)]
    pub(super) fn load_bar(&mut self) {
        let loading = self.picture.is_some() && self.loaded.is_none();
        let raw = self.picture.as_ref().is_some_and(super::Picture::real_comes);
        let busy = self.pending_path.is_some() || raw && !loading;
        self.chrome.texts.bar = chrome::LoadBar { visible: loading || busy, busy, ..Default::default() };
    }

    /// The loading bar for a tool at work; None: it is the load's.
    pub(super) fn tool_bar(&self) -> Option<chrome::LoadBar> {
        let (busy, value) = match self.tools.progress.1 {
            Progress::Over => return None,
            Progress::Unknown => (true, 0),
            Progress::Percent(n) => (false, n.min(100)),
        };
        Some(chrome::LoadBar { visible: true, busy, value, phase: self.chrome.texts.bar.phase, still: false })
    }

    // ------------------------------------------------------------- the drawing

    /// Bring `tools.over` up to date where something is new: the back buffer
    /// with the tools on it. False: there is nothing on it.
    pub(super) fn compose(&mut self) -> bool {
        if !self.tools.any() {
            return false;
        }
        let shown = self.shown();
        if !self.tools.draw() {
            self.tools.over = None;
            self.tools.stale.borrow_mut().clear();
            return false;
        }
        let Some(buf) = &self.buf else { return false };
        let whole = Rect { x: 0, y: 0, w: buf.w, h: buf.h };
        let kept = self.tools.over.take().filter(|o| (o.w, o.h) == (buf.w, buf.h));
        if kept.is_none() {
            self.tools.stale(None);
        }
        let Some(mut over) = kept.or_else(|| BackBuffer::new(buf.w, buf.h)) else { return false };
        let panel = self.tools.panel().map(|p| p.0);
        for part in self.tools.stale.take() {
            let part = chrome::clip(part, whole);
            if part.w == 0 || part.h == 0 {
                // (Not in the window: nobody has to look where it draws.)
                continue;
            }
            over.copy_from(buf, part, work::workers_for(part.h as usize, work::DRAW_ROWS));
            // (Over the waiting preview there is nothing, as in 1.1.0.)
            let canvas = chrome::clip(part, if self.waiting.is_none() { shown.canvas } else { Rect::default() });
            let column = chrome::clip(part, shown.panel);
            for o in self.tools.open.iter_mut().filter(|o| o.tool.draws()) {
                if canvas.w > 0 && canvas.h > 0 {
                    o.tool.draw(&mut over, canvas, &shown);
                }
                if column.w > 0 && column.h > 0 && panel == Some(o.id) {
                    o.tool.draw(&mut over, column, &shown);
                }
            }
        }
        self.tools.over = Some(over);
        true
    }

    /// What is shown: the back buffer, or with tools on it.
    pub(super) fn front(&self) -> Option<&BackBuffer> {
        self.tools.over.as_ref().or(self.buf.as_ref())
    }

    /// A tool has other pixels for `part` of the picture (`Tool::frame`), or
    /// none any more: draw what of the canvas shows it, and nothing else.
    #[inline(never)]
    fn redraw_frame(&mut self, part: Rect) {
        let Some(g) = self.geom().filter(|_| self.frame_made && self.waiting.is_none()) else { return };
        let k = self.level();
        let part = chrome::clip(part, Rect { x: 0, y: 0, w: g.w as i32, h: g.h as i32 });
        let c = self.layout.canvas;
        let to = render::shows(&self.view.at_level(k), part, k, (c.w.max(0), c.h.max(0)));
        if to.w == 0 || to.h == 0 {
            return;
        }
        if self.drawn.iter().all(|d| d.load(Ordering::Relaxed)) {
            let rows = to.y..to.y + to.h;
            let todo: Vec<AtomicBool> = (0..c.h).map(|y| AtomicBool::new(rows.contains(&y))).collect();
            let done: Vec<AtomicBool> = (0..c.h).map(|_| AtomicBool::new(false)).collect();
            self.render_part(&todo, (to.x as usize, (to.x + to.w) as usize), &done, k);
            for y in rows.map(|y| y as usize).filter(|&y| !done[y].load(Ordering::Relaxed)) {
                self.drawn[y].store(false, Ordering::Relaxed);
            }
        } else {
            // (The picture itself isn't all on the canvas yet.)
            self.drawn.iter().for_each(|d| d.store(false, Ordering::Relaxed));
            self.fallback.fill(false);
        }
        self.draw_new_rows();
        let to = Rect { x: c.x + to.x, y: c.y + to.y, ..to };
        self.invalidate(Some(to));
        // The pointer lies still over a pixel that is another now.
        if let Some((x, y)) = self.last_pointer.filter(|p| !self.chrome.texts.pixel.is_empty() && arrows::inside(to, p.0, p.1)) {
            self.hover(x, y);
            self.refresh_chrome(false);
        }
    }
}

/// All of any picture.
const WHOLE: Rect = Rect { x: 0, y: 0, w: i32::MAX, h: i32::MAX };
