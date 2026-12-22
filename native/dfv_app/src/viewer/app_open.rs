//! Opening and paging: from a path asked for to its picture on screen, its
//! load's end, its preview and the next-picture cache.

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dfv_engine::{plain_words, Doing, Error};

use super::opener::Trigger;
use super::os::{self, Msg};
use super::tools::pages;
use super::tools::slot::News;
use super::view::View;
use super::{
    base_name, cache, chrome, folder, handoff, opener, preview_min_ms, previews, steps, title, trace, words, App,
    Loaded, Picture, Request, Shot, PREVIEWS_IN, PREVIEW_MEM_NOW, PREVIEW_MEM_PEAK, PREVIEW_READS, PREVIEW_SKIPS,
    PREVIEW_TOUCHES, PREVIEW_WRITES,
};

impl App {
    // -------------------------------------------------------------- opening (§6.3)

    /// `open_path`: ask the opener for `path` (made absolute); the line says
    /// `Opening {name}…` and the loading bar is busy until it is in.
    pub(super) fn open_path(&mut self, path: PathBuf, trigger: Trigger) {
        self.open(path, trigger, 0);
    }

    /// Page `page` (from 0) of the file whose picture is on the screen.
    pub(super) fn open_page(&mut self, page: u32) {
        if let Some(path) = self.picture.as_ref().map(|p| p.store.header().path.clone()) {
            self.open(path, Trigger::Key, page);
        }
    }

    fn open(&mut self, path: PathBuf, trigger: Trigger, page: u32) {
        if self.tools.busy() {
            // Nothing else is opened while a file is saved, and nothing said (1.1.0).
            return;
        }
        let at = trace::now();
        let path = std::path::absolute(&path).unwrap_or(path);
        // Anything opened that is not a cache entry drops the cache (§9),
        // before the opener budgets the picture with the memory there is.
        self.cache.drop_all();
        // Not a page key (`open_neighbour` sets it again after this).
        self.page_key = None;
        let token = match page {
            0 => self.opener.want(path.clone()),
            n => match pages::want(self.opener, path.clone(), n) {
                Some(token) => token,
                None => return,
            },
        };
        self.request = Some(Request { token, trigger, file: path.to_string_lossy().into_owned(), at });
        self.say(words::opening(&base_name(&path)));
        let began = self.pending_path.replace(path.clone()).is_none();
        self.paging_from = Some(path.clone());
        self.pending_preview = None;
        self.chrome.texts.bar = chrome::LoadBar { visible: true, busy: true, value: 0, phase: 0, still: false };
        self.refresh_chrome(false);
        if self.after_first_done && page == 0 {
            self.read_preview(token, path);
        }
        if began {
            self.tell(News::Opening);
        }
    }

    /// `read_preview` (1871-1883): the cached preview of a picture seen
    /// before, read and decoded on a thread of its own, handed to the window
    /// (`Msg::Preview`) only while it is still the newest asked for.
    pub(super) fn read_preview(&self, token: u64, path: PathBuf) {
        let win = self.win;
        let opener = self.opener;
        let spawned = std::thread::Builder::new().name("dfv-preview-read".into()).spawn(move || {
            let Ok(cache) = previews::cache_path(&path) else { return };
            if token != opener.token() || !dfv_engine::paths::long_path(&cache).exists() {
                return; // (another picture has been asked for since)
            }
            let Some(p) = previews::read(&dfv_engine::paths::long_path(&cache)) else { return };
            if token != opener.token() {
                return;
            }
            PREVIEW_READS.fetch_add(1, Ordering::Relaxed);
            PREVIEWS_IN.lock().unwrap_or_else(|p| p.into_inner()).push((token, Arc::new(p)));
            win.post(Msg::Preview);
        });
        if spawned.is_ok() {
            steps::spawned();
        }
    }

    /// `_preview_read` (1997-2004): while the file is being opened, the
    /// waiting preview; once it is open with rows still to come, the
    /// preview under them.
    pub(super) fn on_preview(&mut self) -> bool {
        let got: Vec<(u64, Arc<previews::Preview>)> = std::mem::take(&mut *PREVIEWS_IN.lock().unwrap_or_else(|p| p.into_inner()));
        let mut now = false;
        for (token, pv) in got {
            if token != self.opener.token() {
                continue;
            }
            if self.pending_path.is_some() {
                self.pending_preview = Some(pv.clone());
                self.waiting = Some(pv);
                if self.frame_made {
                    self.draw_waiting();
                    now = true;
                }
            } else if self.loaded.is_none() {
                let Some(p) = self.picture.as_mut() else { continue };
                if p.token != token || p.preview.is_some() {
                    continue;
                }
                p.preview = Some(pv);
                if self.frame_made && self.draw_new_rows().is_some() {
                    self.invalidate(Some(self.canvas_rect()));
                    now = true;
                }
            }
        }
        now
    }

    /// `im.save_preview(s)` after a load (2104-2107), on a thread below
    /// normal priority: touched when it is there, else the sharpest level
    /// still at least PREVIEW_MAX on its longer side (once the levels are
    /// built), shrunk to it, in sRGB, written; then the cache pruned.
    pub(super) fn write_preview(&mut self) {
        let Some(p) = self.picture.as_mut() else { return };
        if p.preview_asked || self.fail_text.is_some() || p.raw == opener::Raw::Preview || p.store.header().asked.page > 0 {
            // (A RAW's embedded preview is not the picture: the real one's is
            // written. Of a file with pages it is the first.)
            return;
        }
        let st = p.store.status();
        if st.error().is_some() || st.cancelled() || !st.done() {
            return;
        }
        p.preview_asked = true;
        // P4-6 (PHASE4_DESIGN 4.4): written only when it pays: the load took
        // 250 ms or more from the open to loaded (or its decode alone did, for
        // a picture the cache loaded), or it is a RAW's real decode (whose
        // preview is the embedded JPEG otherwise). Below that the picture
        // opens about as fast as its preview could be read and drawn. An
        // existing preview is still touched.
        let took_ms = p.times.get().map_or(0.0, |&(at, ms)| ((at - p.asked_at) * 1e3).max(ms));
        let pays = p.raw == opener::Raw::Real || took_ms >= preview_min_ms();
        let (store, frame, levels, colour) = (p.store.clone(), p.frame.clone(), p.levels.clone(), p.colour.clone());
        let spawned = std::thread::Builder::new().name("dfv-preview-write".into()).spawn(move || {
            os::give_way();
            let h = store.header();
            let Ok(cache) = previews::cache_path(&h.path) else { return };
            if !previews::touch_or_needed(&cache) {
                PREVIEW_TOUCHES.fetch_add(1, Ordering::Relaxed);
                steps::stamp(steps::Step::PreviewWritten);
                return;
            }
            if !pays {
                PREVIEW_SKIPS.fetch_add(1, Ordering::Relaxed);
                return;
            }
            let st = store.status();
            // Levels wanted are built band by band: wait for them while the
            // picture is still the one on screen (not wanted: level 0).
            let end = Instant::now() + Duration::from_secs(60);
            let built = levels.as_ref().filter(|l| l.wanted()).filter(|l| {
                while !l.all_in() && !st.cancelled() && Instant::now() < end {
                    std::thread::sleep(Duration::from_millis(20));
                }
                l.all_in()
            });
            if st.cancelled() || st.error().is_some() {
                return;
            }
            let mut k = 0;
            if let Some(l) = built {
                for level in (1..=l.deepest).rev() {
                    let (w, hh) = l.size(level);
                    if w.max(hh) >= previews::PREVIEW_MAX {
                        k = level;
                        break;
                    }
                }
            }
            let (w, hh, rows) = match (k, built) {
                (0, _) | (_, None) => (frame.width(), frame.height(), frame.ready_rows(st, 0, frame.height())),
                (k, Some(l)) => {
                    let (w, hh) = l.size(k);
                    (w, hh, l.rows(k, 0, hh))
                }
            };
            let Some(rows) = rows else { return };
            let Ok((mut rgb, ow, oh)) = previews::shrink(rows, w as usize * 3, w, hh) else { return };
            PREVIEW_MEM_NOW.store(rgb.len() as u64, Ordering::Relaxed);
            PREVIEW_MEM_PEAK.fetch_max(rgb.len() as u64, Ordering::Relaxed);
            if let Some(c) = &colour {
                c.rgb_frame(&mut rgb, ow as usize);
            }
            if previews::store(&cache, &rgb, ow, oh).is_ok() {
                PREVIEW_WRITES.fetch_add(1, Ordering::Relaxed);
            }
            drop(rgb);
            PREVIEW_MEM_NOW.store(0, Ordering::Relaxed);
            steps::stamp(steps::Step::PreviewWritten);
        });
        if spawned.is_ok() {
            steps::spawned();
        }
    }

    /// `open_neighbour`: from the last picture asked for, even when it could
    /// not be opened, so the next press moves on past a file that won't open.
    /// A picture in the next-picture cache is put on screen here, in the
    /// key's own handler (§9): true then (update the window now).
    pub(super) fn open_neighbour(&mut self, step: i64, trigger: Trigger) -> bool {
        if self.tools.busy() {
            return false;
        }
        let at = trace::now();
        let Some(here) = self.paging_here() else { return false };
        if self.looking.more(&here, step, trigger) {
            return false; // (its folder hasn't answered yet)
        }
        let win = self.win;
        let tell = move || {
            win.post(Msg::Opened);
        };
        if self.pending_path.is_none() && self.waiting.is_none() && self.after_first_done && self.buf.is_some() {
            if let Some(hit) = self.cache.take(&here, step, folder::patience(), tell) {
                self.page_key = Some(step);
                return self.show_hit(hit.entry, at, trigger, here, step);
            }
        }
        if let Some(next) = self.looking.next(folder::patience(), &here, step, trigger, tell) {
            self.open_next(next);
        }
        false
    }

    /// The file the next page key steps from.
    fn paging_here(&self) -> Option<PathBuf> {
        let shown = || self.picture.as_ref().map(|p| p.store.header().path.clone());
        self.pending_path.clone().or_else(|| self.paging_from.clone()).or_else(shown)
    }

    fn open_next(&mut self, next: folder::Next) {
        self.open_path(next.path, next.trigger);
        self.page_key = Some(next.step);
    }

    /// What a slow folder or file has answered in the end.
    fn answered_late(&mut self) {
        let here = self.paging_here();
        if let Some(next) = self.looking.came(here.as_deref()) {
            self.open_next(next);
        } else if self.cache.late(here.as_deref()) {
            if let Some(path) = here {
                self.open_path(path, Trigger::Open);
            }
        }
        #[cfg(unix)]
        self.open_lost();
    }

    /// After a drawing: a picture shown straight from its file is black where
    /// another program has cut the file short since. (On Windows none can, while
    /// it is shown.)
    #[cfg(unix)]
    pub(super) fn look_for_loss(&mut self) {
        let Some(p) = self.picture.as_mut().filter(|p| p.lost != Some(true)) else { return };
        if dfv_engine::sys::broken(p.frame.as_ptr()) {
            p.lost = Some(false);
            // (`open_lost`, once this drawing is over.)
            self.win.post(Msg::Opened);
        }
    }

    /// The file of such a picture is opened anew, once: what it holds now is
    /// shown, or why it can't be, and then the line says what became of the picture.
    #[cfg(unix)]
    fn open_lost(&mut self) {
        if self.pending_path.is_some() || self.tools.busy() {
            return; // (The next drawing asks again.)
        }
        let Some(p) = self.picture.as_mut().filter(|p| p.lost == Some(false)) else { return };
        p.lost = Some(true);
        let h = p.store.header();
        let (path, page) = (h.path.clone(), h.asked.page);
        self.loaded_note = words::cut_short(&base_name(&path));
        self.settle(self.loaded_note.clone());
        self.open(path, Trigger::Open, page);
        self.refresh_chrome(false);
    }

    /// A picture the cache holds may be kept there (the one replaced by a
    /// hit): its load ended whole, its levels are built, it is no RAW
    /// preview, nothing was made to fail it.
    fn cacheable(&self, p: &Picture) -> bool {
        let st = p.store.status();
        st.done()
            && !st.cancelled()
            && st.error().is_none()
            && st.warning().is_none()
            && p.raw == opener::Raw::No
            && self.fail_text.is_none()
            && p.times.get().is_some()
            && match &p.levels {
                Some(l) => l.built() == l.units(),
                None => p.store.header().deepest == 0,
            }
    }

    /// The canvas the cache's views are made for.
    pub(super) fn cache_canvas(&self) -> cache::Canvas {
        let c = self.layout.canvas;
        cache::Canvas { w: c.w, h: c.h, dpi: self.dpi() }
    }

    /// A cache hit (§9): the cached picture replaces the one on screen with
    /// no opener round trip; its pre-made view goes into the back buffer
    /// (one copy; the window's update presents it); its texts and the
    /// cache's next steps follow its paint (`Msg::Hit`).
    fn show_hit(&mut self, e: cache::Entry, at: f64, trigger: Trigger, here: PathBuf, step: i64) -> bool {
        if let Some((Some(o), ..)) = self.hit_after.take() {
            self.retire_picture(o);
        }
        let token = self.opener.bump();
        let old = self.picture.take();
        let keep = old.as_ref().is_some_and(|p| self.cacheable(p));
        let old = match old {
            Some(o) if keep => {
                if let Some(b) = &o.builder {
                    b.stop();
                }
                Some(o)
            }
            Some(o) => {
                self.retire_picture(o);
                None
            }
            None => None,
        };
        let file = e.path.to_string_lossy().into_owned();
        self.request = Some(Request { token, trigger, file: file.clone(), at });
        self.pending_path = None;
        self.paging_from = Some(e.path);
        self.pending_preview = None;
        self.waiting = None;
        let seq = self.take_seq();
        self.shot = Some(Shot {
            seq,
            trigger,
            file,
            key_pressed: Some(at),
            // Nothing was read or decoded for this open: it was done ahead.
            decode_started: at,
            read_ms: 0.0,
            first_paint: None,
            full_paint: None,
            error: None,
            sent: false,
            cache_hit: true,
        });
        self.resets_seen = e.store.status().resets();
        self.levels_cleared = e.levels.as_ref().map_or(0, |l| l.cleared.load(Ordering::Acquire));
        self.loaded = Some(Loaded { decode_done: at, decode_ms: 0.0 });
        self.open_error = None;
        self.fail_text = None;
        self.scale_ms = 0.0;
        self.empty_text = None;
        self.tool_wait = None;
        self.picture = Some(Picture {
            store: e.store,
            frame: e.frame,
            token,
            times: e.times,
            stamp: e.stamp,
            asked_at: at,
            levels: e.levels,
            builder: None,
            levels_tried: true,
            first_look: None,
            section: None,
            colour: e.colour,
            preview: None,
            preview_asked: false,
            raw: opener::Raw::No,
            real_asked: false,
            real_failed: false,
            #[cfg(unix)]
            lost: None,
        });
        self.drop_picture_tools();
        let canvas = self.cache_canvas();
        let c = self.layout.canvas;
        match (e.premade, self.geom()) {
            (Some(pm), Some(_)) if pm.canvas == canvas && self.colour_override.is_none() && pm.px.len() == c.w as usize * c.h as usize * 4 => {
                self.view = pm.view;
                // Its first look is the cache's view (P4-6: another wants the levels).
                if let Some(p) = self.picture.as_mut() {
                    p.first_look = Some((pm.view, c));
                }
                let t = Instant::now();
                if let Some(buf) = self.buf.as_mut() {
                    let stride = buf.stride();
                    let all = buf.pixels();
                    let n = c.w as usize * 4;
                    for y in 0..c.h as usize {
                        let o = (c.y as usize + y) * stride + c.x as usize * 4;
                        all[o..o + n].copy_from_slice(&pm.px[y * n..(y + 1) * n]);
                    }
                }
                for d in &self.drawn {
                    d.store(true, Ordering::Relaxed);
                }
                self.fallback.fill(false);
                self.preview_rows.fill(false);
                self.filled.clear();
                self.full_draws += 1;
                self.scale_ms = t.elapsed().as_secs_f64() * 1e3;
                self.invalidate(Some(self.canvas_rect()));
            }
            (_, g) => {
                // A view made for another canvas: drawn now (still no decode).
                if let Some(g) = g {
                    self.view = View::fitted(&g);
                }
                self.redraw();
            }
        }
        self.complete = true;
        self.hit_after = Some((old, Some(here), step, token));
        self.win.post(Msg::Hit);
        self.new_picture();
        true
    }

    /// After a hit's paint (§9): the title, the Loaded line, the bar; the
    /// picture replaced kept as the entry the other way (if it may be and
    /// fits); the preview for next time; then the new neighbours prefetched.
    pub(super) fn after_hit(&mut self) {
        let Some((old, old_path, step, token)) = self.hit_after.take() else { return };
        if self.pending_path.is_some() || self.picture.as_ref().is_none_or(|p| p.token != token) {
            // Something else was asked for before these steps came: the
            // picture replaced is let go, and nothing is prefetched for this one.
            if let Some(o) = old {
                self.retire_picture(o);
            }
            return;
        }
        self.opener.set_held(self.held_bytes());
        if let Some(p) = &self.picture {
            let h = p.store.header();
            self.win.title(&title(Some(&h.path)));
            let note = words::reduced_note(h.top) + &p.colour.as_ref().map_or_else(String::new, |c| words::converted_note(&c.name));
            self.loaded_note = words::loaded(h.width as u64, h.height as u64, 0.0, &h.how, &note);
            self.settle(self.loaded_note.clone());
        }
        self.chrome.texts.bar = chrome::LoadBar::default();
        self.refresh_chrome(false);
        let from = self.paging_from.clone();
        if let (Some(o), Some(op), Some(from)) = (old.filter(|o| o.store.header().top == 0), old_path, from) {
            let bytes = cache::picture_bytes(o.store.header().width, o.store.header().height, o.levels.as_ref().map_or(0, |l| if l.wanted() { l.deepest } else { 0 }));
            let entry = cache::Entry {
                path: op,
                stamp: o.stamp,
                store: o.store.clone(),
                frame: o.frame.clone(),
                levels: o.levels.clone(),
                colour: o.colour.clone(),
                times: o.times.clone(),
                // Its view is made by the worker (below normal priority).
                premade: None,
                bytes,
            };
            if self.cache.keep_old(&from, -step, entry).is_some() {
                self.opener.retire(&o.store);
            }
        }
        self.write_preview();
        self.start_prefetch();
        self.picture_tools();
    }

    /// Prefetch the neighbours of the picture on screen (§9), once its first
    /// frame is up and its load has ended.
    pub(super) fn start_prefetch(&mut self) {
        if !self.cache.on() || !self.after_first_done || self.loaded.is_none() || self.pending_path.is_some() {
            return;
        }
        let Some(p) = &self.picture else { return };
        let st = p.store.status();
        if p.raw == opener::Raw::Preview || st.error().is_some() || st.cancelled() || self.fail_text.is_some() {
            return;
        }
        let Some(from) = self.paging_from.clone() else { return };
        let canvas = self.cache_canvas();
        self.cache.set_current(from, canvas, self.page_key);
    }

    /// Where the open dialog starts (`choose_image`): the folder of the
    /// picture being opened or shown, else Documents.
    pub(super) fn dialog_folder(&self) -> PathBuf {
        let here = self.pending_path.clone().or_else(|| self.picture.as_ref().map(|p| p.store.header().path.clone()));
        #[cfg(windows)]
        return match here {
            Some(h) => folder::split(&h.to_string_lossy()).0,
            None => {
                let home = std::env::var("USERPROFILE").unwrap_or_default();
                folder::join(&home, "Documents")
            }
        }
        .into();
        #[cfg(unix)]
        here.as_deref().and_then(std::path::Path::parent).map_or_else(
            || PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join("Documents"),
            PathBuf::from,
        )
    }

    /// What the opener has handed over (`_take` / `_opened`).
    pub(super) fn on_opened(&mut self) -> bool {
        self.answered_late();
        let mut now = false;
        for o in self.opener.take() {
            let ok = o.result.is_ok();
            now |= self.show_opened(o);
            if ok {
                // The opener may go on to the next picture asked for.
                self.opener.taken();
            }
        }
        now
    }

    /// `_show_opened` (2023-2071).
    fn show_opened(&mut self, o: opener::Opened) -> bool {
        if o.token != self.opener.token() {
            // Another picture was asked for meanwhile.
            if let Ok(l) = &o.result {
                self.opener.retire(&l.store);
            }
            return false;
        }
        let awaited = self.pending_path.take().is_some();
        self.opened = Some((o.decode_started, o.read_ms));
        let req = self.request.clone().filter(|r| r.token == o.token);
        let name = base_name(&o.path);
        match o.result {
            Err(e) => {
                let mut req = req;
                if o.raw == opener::Raw::Real {
                    // The preview stays (with its chip); what waited for the RAW data won't come.
                    self.raw_wait = None;
                    if let Some(p) = self.picture.as_mut() {
                        p.real_failed = true;
                    }
                    // The real decode's line: trigger `raw`, as when it succeeds.
                    req = req.map(|r| Request { trigger: Trigger::Raw, ..r });
                }
                let now = self.open_failed(&name, &e, req, o.decode_started, o.read_ms, Some(&o.path));
                if awaited {
                    self.real_again();
                }
                self.tell(if awaited { News::Opening } else { News::StandIn });
                now
            }
            Ok(l) => self.show_store(l, o.token, req, o.decode_started, o.read_ms, o.raw),
        }
    }

    /// A picture that could not be opened: the one on screen stays (or the
    /// "can't open" state when there is none), the line goes back, and the
    /// box `Can't open {name}:` (2033-2047).
    fn open_failed(&mut self, name: &str, e: &Error, req: Option<Request>, decode_started: f64, read_ms: f64, path: Option<&std::path::Path>) -> bool {
        // A file the engine leaves to the Python app (§14): it opens there,
        // and this window closes once that is up; no box (unless it fails).
        let fell = handoff::goes_to_python(e) && path.is_some_and(|p| self.start_fallback(p, name, e));
        let said = plain_words(e, Doing::Open);
        // `show_waiting(None)`: the picture on screen (or the empty canvas) again.
        self.pending_preview = None;
        if self.waiting.take().is_some() && self.frame_made {
            self.redraw();
            self.empty_text = None;
            self.draw_empty_canvas();
        }
        let text = words::open_failed_box(name, &said);
        let seq = self.take_seq();
        let req = req.unwrap_or(Request { token: 0, trigger: Trigger::Open, file: name.into(), at: trace::now() });
        // A RAW's real decode asked for at the start (argv) has no key either.
        let keyed = match req.trigger {
            Trigger::Raw => self.request.as_ref().is_some_and(|r| r.trigger != Trigger::Argv),
            t => t != Trigger::Argv,
        };
        self.shot = Some(Shot {
            seq,
            trigger: req.trigger,
            file: req.file,
            key_pressed: keyed.then_some(req.at),
            decode_started,
            read_ms,
            first_paint: None,
            full_paint: None,
            error: Some(said.clone()),
            sent: false,
            cache_hit: false,
        });
        if self.picture.is_some() {
            if self.loaded.is_some() {
                self.chrome.texts.bar = chrome::LoadBar::default();
            } else {
                self.chrome.texts.bar.busy = false;
            }
            if fell {
                self.say(words::fallback(name));
            } else {
                self.settle(self.loaded_note.clone());
            }
            if !fell {
                self.queue_box(text);
            }
            self.refresh_chrome(false);
            let t = trace::now();
            if let Some(s) = self.shot.as_mut() {
                s.first_paint = Some(t);
                s.full_paint = Some(t);
            }
            self.maybe_send_trace();
            return false;
        }
        // No picture: the "can't open" state (§6.6); the window's name goes
        // back, and before the first frame that state is the first frame.
        self.open_error = Some(said);
        self.chrome.texts.bar = chrome::LoadBar::default();
        self.say(if fell { words::fallback(name) } else { words::VIEW_HINT.into() });
        self.win.title(&title(None));
        self.loaded = Some(Loaded { decode_done: trace::now(), decode_ms: 0.0 });
        if self.frame_made {
            if !fell {
                self.queue_box(text);
            }
            self.refresh_chrome(false);
            let t = trace::now();
            if let Some(s) = self.shot.as_mut() {
                s.first_paint = Some(t);
                s.full_paint = Some(t);
            }
            self.maybe_send_trace();
            return false;
        }
        // `Can't open {name}:\n` + plain_words, shown once the first frame is up.
        if !fell {
            self.pending_boxes.push(text);
        }
        self.first_frame()
    }

    fn take_seq(&mut self) -> u32 {
        self.next_seq += 1;
        self.next_seq
    }

    /// Bytes the picture on screen holds: its frame and its levels.
    pub(super) fn held_bytes(&self) -> u64 {
        let Some(p) = &self.picture else { return 0 };
        let h = p.store.header();
        let mut n = h.width as u64 * h.height as u64 * 3;
        if let Some(l) = &p.levels {
            // Only what they hold: nothing until wanted (P4-6).
            n += l.bytes();
        }
        n
    }

    /// A picture no longer shown: its load is told to stop (the opener
    /// waits for it before the next open), its level builder too.
    pub(super) fn retire_picture(&mut self, old: Picture) {
        if let Some(b) = &old.builder {
            b.stop();
        }
        self.opener.retire(&old.store);
    }

    /// Put an opened store on screen (the rest of `_show_opened`): title,
    /// `Loading {name}…`, the bar at 0, the warning, the zoom label, fitted.
    fn show_store(
        &mut self,
        l: opener::Loading,
        token: u64,
        req: Option<Request>,
        decode_started: f64,
        read_ms: f64,
        raw: opener::Raw,
    ) -> bool {
        // A RAW's real decode replaces its preview (§12b): fitted if the view
        // was, else the same centre and zoom scaled by the ratio of the widths.
        let mut keep_view = None;
        if raw != opener::Raw::Real {
            // A tool waiting for the picture replaced is not wanted any more.
            self.tool_wait = None;
        }
        if raw == opener::Raw::Real {
            if let Some(old) = self.picture.as_ref().filter(|p| p.raw == opener::Raw::Preview) {
                if !self.view.fitted {
                    let r = l.store.header().width as f64 / old.store.header().width.max(1) as f64;
                    keep_view = Some(View { zoom: self.view.zoom / r, cx: self.view.cx * r, cy: self.view.cy * r, fitted: false });
                }
            }
        }
        if let Some(old) = self.picture.take() {
            self.retire_picture(old);
        }
        let store = l.store;
        let name = base_name(&store.header().path);
        // The waiting preview goes; the preview read for it lies under the
        // rows still to come (`set_store(store, self.pending_preview, colour)`).
        self.waiting = None;
        let preview = self.pending_preview.take();
        let req = req.unwrap_or(Request { token, trigger: Trigger::Open, file: store.header().path.to_string_lossy().into_owned(), at: trace::now() });
        // The real decode's line: trigger `raw`, timed from the request.
        let req = if raw == opener::Raw::Real { Request { trigger: Trigger::Raw, ..req } } else { req };
        let seq = self.take_seq();
        self.shot = Some(Shot {
            seq,
            trigger: req.trigger,
            file: req.file.clone(),
            key_pressed: (req.trigger != Trigger::Argv).then_some(req.at),
            decode_started,
            read_ms,
            first_paint: None,
            full_paint: None,
            error: None,
            sent: false,
            cache_hit: false,
        });
        if raw == opener::Raw::Real {
            // Asked for at the start (argv): the real line has no key either.
            if let (Some(s), Some(r)) = (self.shot.as_mut(), self.request.as_ref()) {
                s.key_pressed = (r.trigger != Trigger::Argv).then_some(r.at);
            }
        }
        self.resets_seen = store.status().resets();
        self.levels_cleared = 0;
        self.loaded = None;
        self.complete = false;
        self.open_error = None;
        self.fail_text = None;
        if self.frame_made {
            self.scale_ms = 0.0;
        }
        self.picture = Some(Picture {
            store,
            frame: l.frame,
            token,
            times: l.times,
            stamp: l.stamp,
            asked_at: req.at,
            levels: None,
            builder: None,
            levels_tried: false,
            first_look: None,
            section: None,
            colour: l.colour,
            preview,
            preview_asked: false,
            raw,
            real_asked: false,
            real_failed: false,
            #[cfg(unix)]
            lost: None,
        });
        self.drop_picture_tools();
        self.opener.set_held(self.held_bytes());
        if raw == opener::Raw::Preview {
            // The last picture's Loaded line is not this one's: a failed real
            // decode puts the line back to the hint, not to another file's line.
            self.loaded_note.clear();
        }
        self.say(if raw == opener::Raw::Preview { words::raw_preview_message(&name) } else { words::loading(&name) });
        self.chrome.texts.bar = chrome::LoadBar { visible: true, busy: false, value: 0, phase: 0, still: false };
        let mut now = false;
        if self.frame_made {
            // The title (set at creation for the picture named at start).
            self.win.title(&title(Some(&self.picture.as_ref().unwrap().store.header().path)));
            if let Some(g) = self.geom() {
                self.view = match keep_view {
                    Some(mut v) => {
                        v.clamp(&g);
                        v
                    }
                    None => View::fitted(&g),
                };
            }
            self.empty_text = None;
            self.redraw();
            if self.after_first_done {
                self.start_levels();
            }
            self.start_bands_timer();
            now = true;
        } else if self.first_due {
            // Opened after the 30 ms: the first band makes the first frame.
            self.start_bands_timer();
        }
        self.refresh_chrome(false);
        if self.picture.as_ref().is_some_and(|p| p.times.get().is_some()) {
            // Its load ended before it was shown: its end now.
            self.win.post(Msg::Loaded { token });
        }
        self.new_picture();
        if self.after_first_done {
            self.picture_tools();
        }
        now
    }

    /// The load of the picture opened as `token` has ended: for the one on screen,
    /// `tick`'s end of a load (2081-2104).
    pub(super) fn on_loaded(&mut self, token: u64) -> bool {
        let Some(p) = &self.picture else { return false };
        if p.token != token || self.loaded.is_some() {
            return false;
        }
        let Some(&(decode_done, decode_ms)) = p.times.get() else { return false };
        let now = self.load_ended(Loaded { decode_done, decode_ms });
        self.tell(News::Loaded);
        now
    }

    fn load_ended(&mut self, l: Loaded) -> bool {
        if self.picture.as_ref().is_some_and(|p| p.raw == opener::Raw::Preview) {
            return self.preview_ended(l);
        }
        // The bar goes; the line says how it went; a failed read also gets a box.
        if let Some(p) = &self.picture {
            let h = p.store.header();
            let name = base_name(&h.path);
            let st = p.store.status();
            let error = match &self.fail_text {
                Some(t) => Some(Error::internal(t.clone())),
                None => st.error(),
            };
            match error {
                Some(e) => {
                    let path = h.path.clone();
                    // A refusal only the load can find (a GIF's LZW is read
                    // at load, P4-9) goes to the Python app, as the same
                    // refusal at open does (§14); its box only if that fails.
                    let fell =
                        self.fail_text.is_none() && handoff::goes_to_python(&e) && self.start_fallback(&path, &name, &e);
                    self.loaded_note = words::read_failed_line(&name);
                    if fell {
                        self.say(words::fallback(&name));
                    } else {
                        self.say(self.loaded_note.clone());
                        let text = words::read_failed_box(&name, &plain_words(&e, Doing::Read));
                        if self.after_first_done {
                            self.queue_box(text);
                        } else {
                            self.pending_boxes.push(text);
                        }
                    }
                }
                None if !st.cancelled() => {
                    // From the open request (for the picture named at start,
                    // main_entered) to the load's end.
                    let took = (l.decode_done - p.asked_at).max(0.0);
                    let note = words::reduced_note(h.top) + &p.colour.as_ref().map_or_else(String::new, |c| words::converted_note(&c.name));
                    self.loaded_note = words::loaded(h.width as u64, h.height as u64, took, &h.how, &note);
                    self.settle(self.loaded_note.clone());
                }
                None => {}
            }
        }
        if self.pending_path.is_none() {
            self.chrome.texts.bar = chrome::LoadBar::default();
        }
        self.loaded = Some(l);
        steps::stamp(steps::Step::Loaded);
        self.note_memory();
        self.stop_bands_timer();
        self.refresh_chrome(false);
        if self.after_first_done {
            // Then, with the picture on screen: its preview for next time,
            // and its neighbours (§3.5 step 5, §9).
            self.write_preview();
            self.start_prefetch();
        }
        if let Some(act) = self.raw_wait.take() {
            // The RAW data is in: what waited for it (§12b).
            self.raw_waits_done += 1;
            self.act(act);
        }
        // C or Ctrl+S pressed while the picture was still coming (§13.1 step 2).
        self.tool_wait_check();
        if !self.frame_made {
            return self.first_frame();
        }
        let changed = self.draw_new_rows();
        self.check_complete();
        if changed.is_none() {
            if self.full_paint_done.is_none() && self.first_paint_done.is_some() {
                self.full_paint_done = self.last_paint;
            }
            if let Some(s) = self.shot.as_mut() {
                if s.full_paint.is_none() && s.first_paint.is_some() {
                    // Every row was on screen already: the last paint that showed rows.
                    s.full_paint = self.last_paint;
                }
            }
        }
        self.present_rows(changed);
        self.maybe_send_trace();
        changed.is_some()
    }

    /// A RAW preview's load has ended (§12b): the line still says the
    /// camera's preview is shown (or what C or Ctrl+S waits for) and the bar
    /// stays busy until the real decode is in; no Loaded line, no cache write.
    fn preview_ended(&mut self, l: Loaded) -> bool {
        self.loaded = Some(l);
        self.chrome.texts.bar = chrome::LoadBar { visible: true, busy: true, value: 0, phase: 0, still: false };
        self.stop_bands_timer();
        self.refresh_chrome(false);
        let first = !self.frame_made && self.first_frame();
        let mut changed = None;
        if !first {
            changed = self.draw_new_rows();
            self.check_complete();
            if changed.is_none() {
                if self.full_paint_done.is_none() && self.first_paint_done.is_some() {
                    self.full_paint_done = self.last_paint;
                }
                if let Some(s) = self.shot.as_mut() {
                    if s.full_paint.is_none() && s.first_paint.is_some() {
                        s.full_paint = self.last_paint;
                    }
                }
            }
            self.present_rows(changed);
            self.maybe_send_trace();
        }
        self.maybe_ask_real();
        first || changed.is_some()
    }

    /// The real decode of the RAW whose preview is on screen starts only
    /// after the preview's first frame (and its load's end): so a CR2's
    /// first frame is made with no COM DLL loaded (§3.2, §12b). Not while
    /// another picture is being opened: `real_again`, if that fails.
    pub(super) fn maybe_ask_real(&mut self) {
        let Some(p) = self.picture.as_mut() else { return };
        if p.raw != opener::Raw::Preview || p.real_asked || self.loaded.is_none() || self.pending_path.is_some() {
            return;
        }
        if self.shot.as_ref().is_none_or(|s| s.first_paint.is_none()) {
            return;
        }
        p.real_asked = true;
        let (token, path) = (self.opener.token(), p.store.header().path.clone());
        if p.token != token {
            // (That one's request is over; this is timed from its own.)
            self.request = Some(Request { token, trigger: Trigger::Raw, file: path.to_string_lossy().into_owned(), at: p.asked_at });
        }
        self.opener.want_real(token, path);
    }

    /// A picture asked for can't be had, so the one on the screen stays. If that
    /// is a RAW's preview, its real decode was given up for the other one: again.
    fn real_again(&mut self) {
        let Some(p) = self.picture.as_mut().filter(|p| p.raw == opener::Raw::Preview && !p.real_failed) else { return };
        p.real_asked = false;
        let name = base_name(&p.store.header().path);
        if self.handoff.is_none() {
            self.say(words::raw_preview_message(&name));
        }
        self.load_bar();
        self.refresh_chrome(false);
        self.maybe_ask_real();
    }

    /// `fail_load` (test only): the current load's error is an Internal
    /// error with `text`; a load that has ended already ends again with it
    /// (the Python test's `store.error = ...; win.loading = True; win.tick()`).
    pub(super) fn fail_load(&mut self, text: String) {
        self.fail_text = Some(text);
        if let (Some(l), true) = (self.loaded, self.picture.is_some()) {
            self.load_ended(l);
        }
    }

    /// A message box: in test mode its text is recorded (the test's
    /// `boxes`), else it is shown once the handler is done (`app_events::after`).
    pub(super) fn queue_box(&mut self, text: String) {
        if self.test_mode {
            self.boxes.push((text, trace::now()));
        } else {
            self.late_boxes.push(text);
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::super::app_start::{pictures, tiff, Viewer};
    use super::super::os::{Ask, Key, Mods};
    use super::*;

    /// A picture shown straight from its file, which another program cuts
    /// short: at the next drawing the file is opened anew. Is the file whole
    /// again by then, what it holds now is shown; else it is said that it is gone.
    #[test]
    fn a_file_cut_short_while_it_is_shown() {
        let (red, blue) = ([200, 0, 0], [0, 0, 200]);
        let dir = pictures("cut", &[("1.tif", 900, 600, red)]);
        let file = dir.join("1.tif");
        let v = Viewer::open(Some(file.clone()), (300, 241));
        v.until_shown("1.tif");
        let (first, line) = v.app(|a| (a.picture.as_ref().unwrap().token, a.chrome.texts.msg.clone()));
        assert!(line.starts_with("Loaded 900"), "{line}");
        let cut = || std::fs::File::options().write(true).open(&file).unwrap().set_len(5000).unwrap();
        let one = || super::super::app_events::key(v.win, Key::Char('1'), Mods { shift: false, ctrl: false }, false);
        // A drawing comes while the file is being written.
        cut();
        v.app(|a| a.redraw());
        std::fs::write(&file, tiff(900, 600, |_, _| blue)).unwrap();
        v.until("the file opened anew", |a| a.picture.as_ref().is_some_and(|p| p.token > first));
        v.until_shown("1.tif");
        assert_eq!((v.colour_at(150, 120), v.app(|a| a.chrome.texts.msg.starts_with("Loaded 900"))), (blue, true));
        assert!(v.win.seen(|s| s.asked.is_empty()));
        // It stays as it is, cut.
        let second = v.app(|a| a.picture.as_ref().unwrap().token);
        cut();
        assert!(one());
        v.until("the answer", |a| a.opener.token() > second && a.pending_path.is_none());
        let asked = v.win.seen(|s| std::mem::take(&mut s.asked));
        let [Ask::Message { text, .. }] = &asked[..] else { panic!("{asked:?}") };
        assert!(text.starts_with("Can't open 1.tif"), "{text}");
        assert_eq!(v.app(|a| a.chrome.texts.msg.clone()), words::cut_short("1.tif"));
        // Once: the next drawings ask nothing.
        assert!(one());
        v.app(|a| a.redraw());
        v.win.run(Duration::from_millis(200), || false);
        assert_eq!(v.app(|a| (a.opener.token(), a.chrome.texts.msg.clone())), (second + 1, words::cut_short("1.tif")));
        v.end(dir);
    }
}
