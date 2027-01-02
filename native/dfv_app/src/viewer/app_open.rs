//! Opening and paging: from a path asked for to its picture on screen, its
//! load's end, its preview and the next-picture cache.

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dfv_engine::{plain_words, Doing, Error, ErrorKind};

use super::opener::{Sensor, Trigger};
use super::os::{self, Msg};
use super::tools::pages::{Pages, Turn};
use super::tools::slot::News;
use super::view::View;
use super::{
    base_name, cache, chrome, folder, opener, preview_min_ms, previews, steps, title, trace, words, App,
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

    /// Page `page` (from 0) of the file whose picture is on the screen, if it is known
    /// to have it.
    pub(super) fn open_page(&mut self, page: u32) {
        let p = self.picture.as_ref().filter(|p| page < p.store.pages().pages);
        if let Some(path) = p.map(|p| p.store.header().path.clone()) {
            self.open(path, Trigger::Key, page);
        }
    }

    /// Where the next key for a page steps from: the page asked for last, though it
    /// couldn't be opened (as `paging_here`). None: the file has one picture, or
    /// another file is on its way.
    pub(super) fn pages_here(&self) -> Option<Pages> {
        let p = self.picture.as_ref()?;
        let h = p.store.header();
        let shown = Pages::in_file(h, p.store.pages())?;
        if self.paging_from.as_ref() == Some(&h.path) {
            return Some(Pages { page: self.page_asked, ..shown });
        }
        self.pending_path.is_none().then_some(shown)
    }

    /// To another page of the file. False: it has one picture.
    pub(super) fn turn_page(&mut self, turn: Turn) -> bool {
        // (While they are counted there may be more.)
        if self.picture.as_ref().map(|p| p.store.pages()).is_none_or(|of| of.pages < 2 && !of.more) {
            return false;
        }
        if let Some(page) = self.pages_here().and_then(|p| p.turn(turn)) {
            self.open_page(page);
        }
        true
    }

    fn open(&mut self, path: PathBuf, trigger: Trigger, page: u32) {
        if self.tools.busy() {
            // Nothing else is opened while a file is saved, and nothing said (1.1.0).
            return;
        }
        let at = trace::now();
        let path = std::path::absolute(&path).unwrap_or(path);
        let another = self.picture.as_ref().is_none_or(|p| p.store.header().path != path);
        if another || self.pending_path.as_ref().is_some_and(|p| *p != path) {
            // Anything opened that is not a cache entry drops the cache (§9),
            // before the opener budgets the picture with the memory there is.
            // (Another page of the same file has the same files beside it.)
            self.cache.drop_all();
            // Not a page key (`open_neighbour` sets it again after this).
            self.page_key = None;
        }
        if self.picture.as_ref().is_some_and(|p| p.levels.as_ref().is_some_and(|l| l.bytes() > 0)) && opener::short_for(self.held_bytes()) {
            self.give_levels_back();
        }
        let same = self.picture.as_ref().filter(|p| p.store.header().path == path);
        let known = same.and_then(|p| p.stamp.zip(Some(p.store.pages()).filter(|of| !of.more)));
        let token = self.opener.want_page(path.clone(), opener::Page { page, known });
        self.page_asked = page;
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
            let Some(cache) = previews::kept(&path) else { return };
            if token != opener.token() {
                return; // (another picture has been asked for since)
            }
            if opener::preview_in(&path, dfv_engine::available_ram()).is_some_and(|p| p.width.max(p.height) >= previews::PREVIEW_MAX) {
                return; // (a RAW file's own is there as soon, in the camera's colours)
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
        let own = p.raw == opener::Raw::Preview || matches!(p.sensor.get(), Some(Sensor::Rests(..)));
        if p.preview_asked || self.fail_text.is_some() || own || p.store.header().asked.page > 0 {
            // (A RAW shown by the JPEG in it needs none; one whose JPEG is a small
            // one gets the real picture's. Of a file with pages it is the first.)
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
            /// The picture may be waited for: it goes at the speed of any other work.
            struct Goes;
            impl Drop for Goes {
                fn drop(&mut self) {
                    os::come_first(false);
                }
            }
            os::give_way();
            // (What a thread was given goes after its own.)
            let goes = Goes;
            let Some(cache) = previews::path_to_keep(&store) else { return };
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
            // (Of a file whose drive went away meanwhile it would be black, for ever.)
            if frame.kept().is_err() {
                return;
            }
            drop(goes);
            drop((frame, levels));
            os::give_way();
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

    /// After a drawing, and after a pixel is read for the pointer: a picture shown
    /// straight from its file is black where another program has cut the file short
    /// since. (On Windows none can, while it is shown.)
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
    /// hit): its load ended whole, its levels are built, nothing was made to
    /// fail it. A RAW's real decode is not kept: coming back, its preview is shown.
    fn cacheable(&self, p: &Picture) -> bool {
        let st = p.store.status();
        // (Coming back to a file shows its first page.)
        p.store.header().asked.page == 0
            && st.done()
            && !st.cancelled()
            && st.error().is_none()
            && st.warning().is_none()
            && (p.raw == opener::Raw::No || p.raw == opener::Raw::Preview && p.at_rest && !p.real_failed)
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
        self.page_asked = 0;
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
            colour: e.colour,
            preview: None,
            again: false,
            preview_asked: false,
            raw: e.raw,
            sensor: e.sensor,
            look_asked: true,
            at_rest: e.raw == opener::Raw::Preview,
            real_wanted: false,
            real_asked: false,
            real_failed: false,
            #[cfg(unix)]
            lost: None,
        });
        self.drop_picture_tools();
        self.forget_smoothing();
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
        self.regions.stop();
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
        // (Its frame may have been drawn for a window of another size.)
        self.want_sharp();
        if let Some(p) = &self.picture {
            let h = p.store.header();
            self.win.title(&title(Some(&h.path)));
            self.loaded_note = self.loaded_line(0.0);
            self.settle(self.loaded_note.clone());
        }
        self.chrome.texts.bar = chrome::LoadBar::default();
        self.refresh_chrome(false);
        let from = self.paging_from.clone();
        if let (Some(o), Some(op), Some(from)) = (old.filter(|o| o.store.header().top == 0), old_path, from) {
            let bytes = cache::bytes_of(o.store.header(), o.levels.as_ref().map_or(0, |l| if l.wanted() { l.deepest } else { 0 }));
            let entry = cache::Entry {
                path: op,
                stamp: o.stamp,
                store: o.store.clone(),
                frame: o.frame.clone(),
                levels: o.levels.clone(),
                colour: o.colour.clone(),
                times: o.times.clone(),
                raw: o.raw,
                sensor: o.sensor.clone(),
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
        if p.real_comes() || st.error().is_some() || st.cancelled() || self.fail_text.is_some() {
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
        self.sensor_known();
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
        if o.raw != opener::Raw::Real && matches!(&o.result, Err(e) if e.kind == ErrorKind::Memory) && self.give_levels_back() {
            // What the picture on screen can do without goes, and then once more.
            self.opener.again(o.token, o.path, self.page_asked);

            return false;
        }
        let awaited = self.pending_path.take().is_some();
        if o.result.is_err() && self.picture.as_ref().is_some_and(|p| p.again && p.token == o.token) {
            // (What came of it the first time stays, with the word of that.)
            return self.refused_again();
        }
        self.opened = Some((o.decode_started, o.read_ms));
        let req = self.request.clone().filter(|r| r.token == o.token);
        let name = base_name(&o.path);
        match o.result {
            Err(e) => {
                let mut req = req;
                if o.raw == opener::Raw::Real {
                    // The preview stays (with its chip), and the line speaks of it.
                    if let Some(p) = self.picture.as_mut() {
                        p.real_failed = true;
                        self.loaded_note = self.loaded_line(self.took());
                    }
                    // The real decode's line: trigger `raw`, as when it succeeds.
                    req = req.map(|r| Request { trigger: Trigger::Raw, ..r });
                }
                let now = self.open_failed(&name, &e, req, o.decode_started, o.read_ms);
                if awaited {
                    self.real_again();
                }
                let now = now | self.refused_again();
                self.tell(if awaited { News::Opening } else { News::StandIn });
                now
            }
            Ok(l) => self.show_store(l, o.token, req, o.decode_started, o.read_ms, o.raw),
        }
    }

    /// The picture on screen was to be opened once more and can't be, or another was
    /// asked for meanwhile that can't: its load ends now as it did.
    fn refused_again(&mut self) -> bool {
        let Some(p) = self.picture.as_mut().filter(|p| p.again) else { return false };
        p.again = false;
        let Some(&(decode_done, decode_ms)) = p.times.get() else { return false };
        let now = self.load_ended(Loaded { decode_done, decode_ms });
        self.tell(News::Loaded);
        now
    }

    /// A picture that could not be opened: the one on screen stays (or the
    /// "can't open" state when there is none), the line goes back, and the
    /// box `Can't open {name}:` (2033-2047).
    fn open_failed(&mut self, name: &str, e: &Error, req: Option<Request>, decode_started: f64, read_ms: f64) -> bool {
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
            self.settle(self.loaded_note.clone());
            self.queue_box(text);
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
        self.say(words::VIEW_HINT.into());
        self.win.title(&title(None));
        self.loaded = Some(Loaded { decode_done: trace::now(), decode_ms: 0.0 });
        if self.frame_made {
            self.queue_box(text);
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
        self.pending_boxes.push(text);
        self.first_frame()
    }

    fn take_seq(&mut self) -> u32 {
        self.next_seq += 1;
        self.next_seq
    }

    /// Bytes the picture on screen holds: its frame and its levels.
    pub(super) fn held_bytes(&self) -> u64 {
        let Some(p) = &self.picture else { return 0 };
        let mut n = cache::bytes_of(p.store.header(), 0);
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
        self.regions.stop();
        self.opener.leaves(old.frame.gone(), old.frame.stride() as u64 * old.frame.height() as u64);
        if let Some(l) = &old.levels {
            self.opener.leaves(l.gone(), l.bytes());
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
        // A RAW's real decode replaces its preview (§12b): what is seen stays
        // where it is (`View::carried`).
        let mut instead = None;
        if let Some(old) = self.picture.take() {
            if raw == opener::Raw::Real && old.raw == opener::Raw::Preview {
                let (h, new) = (old.store.header(), l.store.header());
                if new.note.is_none() {
                    // (Unless it was looked up before: a tool was quicker, or the JPEG is damaged.)
                    let _ = old.sensor.set(opener::Sensor::beside((new.width, new.height), (h.width, h.height)));
                }
                instead = Some(((h.width, h.height), old.sensor.clone()));
            }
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
            colour: l.colour,
            preview,
            again: false,
            preview_asked: false,
            raw,
            sensor: instead.as_ref().map_or(l.sensor, |(_, s)| s.clone()),
            look_asked: false,
            at_rest: false,
            real_wanted: false,
            real_asked: false,
            real_failed: false,
            #[cfg(unix)]
            lost: None,
        });
        self.drop_picture_tools();
        self.forget_smoothing();
        self.opener.set_held(self.held_bytes());
        if raw == opener::Raw::Preview {
            // The last picture's Loaded line is not this one's: a failed real
            // decode puts the line back to the hint, not to another file's line.
            self.loaded_note.clear();
        }
        self.say(if raw == opener::Raw::Preview { words::raw_preview_message(&name) } else { words::loading(&name) });
        self.chrome.texts.bar = chrome::LoadBar { visible: true, busy: false, value: 0, phase: 0, still: false };
        self.goes_first();
        let mut now = false;
        if self.frame_made {
            // The title (set at creation for the picture named at start).
            self.win.title(&title(Some(&self.picture.as_ref().unwrap().store.header().path)));
            if let Some(g) = self.geom() {
                self.view = match instead {
                    Some((from, _)) => self.view.carried(from, (g.w, g.h), &g),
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
        match self.picture.as_ref().and_then(|p| p.times.get()) {
            // It came whole, for a whole one: nothing in between is to be seen.
            Some(&(decode_done, decode_ms)) if raw == opener::Raw::Real => {
                self.load_ended(Loaded { decode_done, decode_ms });
            }
            // Its load ended before it was shown: its end now.
            Some(_) => {
                self.refresh_chrome(false);
                self.win.post(Msg::Loaded { token });
            }
            None => self.refresh_chrome(false),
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
        if p.token != token || p.again {
            return false;
        }
        if self.loaded.is_some() {
            // Told once more: its pages are counted.
            if self.pages_here().is_some() && !self.loaded_note.is_empty() && !self.loaded_note.ends_with(words::PAGE_KEYS) {
                let stands = self.chrome.texts.msg == self.loaded_note;
                self.loaded_note += words::PAGE_KEYS;
                if stands {
                    self.settle(self.loaded_note.clone());
                }
            }
            self.refresh_chrome(false);
            return false;
        }
        let Some(&(decode_done, decode_ms)) = p.times.get() else { return false };
        let now = self.load_ended(Loaded { decode_done, decode_ms });
        if self.picture.as_ref().is_none_or(|p| !p.again) {
            self.tell(News::Loaded);
        }
        now
    }

    /// The picture on screen, whose load was refused memory, is opened once more where
    /// that may have come free. (Not before the first frame, which waits for nothing.)
    fn load_again(&mut self) -> bool {
        let given = self.give_levels_back();
        let Some(p) = self.picture.as_mut().filter(|_| self.frame_made && self.pending_path.is_none()) else { return false };
        if !self.opener.load_again(p.token, given) {
            return false;
        }
        p.again = true;
        let h = p.store.header();
        let (token, path, page) = (p.token, h.path.clone(), h.asked.page);
        self.pending_path = Some(path.clone());
        self.stop_bands_timer();
        self.chrome.texts.bar = chrome::LoadBar { visible: true, busy: true, value: 0, phase: 0, still: false };
        self.refresh_chrome(false);
        self.opener.again(token, path, page);
        true
    }

    fn load_ended(&mut self, l: Loaded) -> bool {
        if self.picture.as_ref().is_some_and(|p| p.raw == opener::Raw::Preview) {
            return self.preview_ended(l);
        }
        let refused = |p: &Picture| p.store.status().error().is_some_and(|e| opener::for_memory(&e));
        if self.fail_text.is_none() && self.picture.as_ref().is_some_and(refused) {
            if let Some(p) = self.picture.as_mut().filter(|_| self.frame_made && self.pending_path.is_some()) {
                // Another was asked for meanwhile: nothing is said of this one, unless that
                // one can't be opened (`refused_again`).
                p.again = true;
                return false;
            }
            if self.load_again() {
                return false;
            }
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
                    self.loaded_note = words::read_failed_line(&name);
                    self.say(self.loaded_note.clone());
                    let text = words::read_failed_box(&name, &plain_words(&e, Doing::Read));
                    if self.after_first_done {
                        self.queue_box(text);
                    } else {
                        self.pending_boxes.push(text);
                    }
                }
                None if !st.cancelled() => {
                    // From the open request (for the picture named at start,
                    // main_entered) to the load's end.
                    self.loaded_note = self.loaded_line((l.decode_done - p.asked_at).max(0.0));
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

    /// A picture shown straight from its file (`Plan::View`) was sound when its load
    /// ended, as nothing had been read of it. When a part turns out to be gone, by then
    /// or once it is looked at, that is told as of a load that failed, once: then this gives true.
    /// (Not on Linux and macOS: there the file is opened anew, and only if that fails is there a
    /// word of it: `look_for_loss`. Told here as well, a file written anew had a box beside it.)
    pub(super) fn tell_lost(&mut self) -> bool {
        let Some(p) = self.picture.as_ref().filter(|p| cfg!(windows) && p.frame.is_view()) else { return false };
        if self.loaded.is_none() || self.fail_text.is_some() {
            return false;
        }
        let Err(e) = p.frame.kept() else { return false };
        let name = base_name(&p.store.header().path);
        self.loaded_note = words::read_failed_line(&name);
        self.say(self.loaded_note.clone());
        let text = words::read_failed_box(&name, &plain_words(&e, Doing::Read));
        if self.after_first_done {
            self.queue_box(text);
        } else {
            self.pending_boxes.push(text);
        }
        self.fail_text = Some(e.reason);
        true
    }

    /// Seconds from the request for the picture shown to the end of its load.
    fn took(&self) -> f64 {
        self.picture.as_ref().zip(self.loaded).map_or(0.0, |(p, l)| (l.decode_done - p.asked_at).max(0.0))
    }

    /// The line for the picture shown, whose load has ended in `took` seconds. Of a
    /// RAW it says which of its two pictures it is.
    fn loaded_line(&self, took: f64) -> String {
        let Some(p) = &self.picture else { return String::new() };
        let h = p.store.header();
        let mut note = words::reduced_note(h.top) + &p.colour.as_ref().map_or_else(String::new, |c| words::converted_note(&c.name));
        let mut how = h.how.clone();
        match (p.raw, p.sensor.get()) {
            (opener::Raw::Preview, sensor) => {
                how = words::raw_preview_how(&how);
                match sensor {
                    _ if p.real_failed => {}
                    Some(s @ &Sensor::Rests(w, hh)) if s.smaller((h.width, h.height)) => note += &words::raw_is_smaller(w as u64, hh as u64),
                    _ => note += words::RAW_RESTS,
                }
            }
            // (With a warning it may be the JPEG again.)
            (opener::Raw::Real, Some(Sensor::Rests(..))) if p.store.status().warning().is_none() => note += words::RAW_DEVELOPED,
            _ => {}
        }
        if Pages::in_file(h, p.store.pages()).is_some() {
            note += words::PAGE_KEYS;
        }
        words::loaded(h.width as u64, h.height as u64, took, &how, &note)
    }

    /// A RAW preview's load has ended (§12b): whether it stays is known a moment
    /// later (`sensor_known`), and until then line and bar are as they were.
    fn preview_ended(&mut self, l: Loaded) -> bool {
        self.loaded = Some(l);
        self.load_bar();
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
        self.sensor_known();
        self.maybe_ask_real();
        first || changed.is_some()
    }

    /// The RAW's preview is in, and what else its file has is known (PHASE6_DESIGN
    /// 5.2): the preview stays, a picture whose load has ended like any other; or the
    /// real decode follows at once. So it does for a damaged preview, whatever else is
    /// known: the sensor data may be sound.
    fn sensor_known(&mut self) {
        let Some(p) = self.picture.as_mut().filter(|p| p.raw == opener::Raw::Preview && !p.at_rest && !p.real_wanted) else { return };
        if self.loaded.is_none() || self.pending_path.is_some() {
            return;
        }
        let sensor = if p.damaged() { Some(&Sensor::AtOnce) } else { p.sensor.get() };
        match sensor {
            None => {}
            Some(Sensor::AtOnce) => {
                p.real_wanted = true;
                self.maybe_ask_real();
            }
            Some(Sensor::Rests(..)) => {
                p.at_rest = true;
                self.loaded_note = self.loaded_line(self.took());
                self.settle(self.loaded_note.clone());
                self.load_bar();
                steps::stamp(steps::Step::Loaded);
                self.note_memory();
                self.refresh_chrome(false);
                if self.after_first_done {
                    self.start_prefetch();
                }
                self.zoomed_in();
            }
        }
    }

    /// The view is another. Past 100% there is more to see than a RAW's preview has,
    /// but in the real decode, unless that is the smaller of the two.
    pub(super) fn zoomed_in(&mut self) {
        let Some(p) = self.picture.as_ref().filter(|p| p.raw == opener::Raw::Preview && p.at_rest && self.view.zoom > 1.0 + 1e-9) else { return };
        let h = p.store.header();
        if self.pending_path.is_none() && p.sensor.get().is_some_and(|s| !s.smaller((h.width, h.height))) {
            self.want_real();
        }
    }

    /// Something needs the real decode of the RAW whose preview is on screen: line
    /// and bar say that it is read, and it takes the preview's place.
    pub(super) fn want_real(&mut self) {
        let Some(p) = self.picture.as_mut().filter(|p| p.raw == opener::Raw::Preview && !p.real_wanted && !p.real_failed) else { return };
        p.real_wanted = true;
        let name = base_name(&p.store.header().path);
        if self.loaded.is_some() && self.pending_path.is_none() {
            self.settle(words::raw_preview_message(&name));
            self.load_bar();
            self.refresh_chrome(false);
            self.maybe_ask_real();
        }
    }

    /// What the RAW whose preview is on screen has besides is looked up, and its real
    /// decode starts, only after the preview's first frame (and its load's end): so a
    /// CR2's first frame is made with no COM DLL loaded (§3.2, §12b). Not while
    /// another picture is being opened: `real_again`, if that fails.
    pub(super) fn maybe_ask_real(&mut self) {
        let Some(p) = self.picture.as_mut() else { return };
        let due = if p.real_wanted { !p.real_asked } else { !p.look_asked };
        if p.raw != opener::Raw::Preview || !due || self.loaded.is_none() || self.pending_path.is_some() {
            return;
        }
        if self.shot.as_ref().is_none_or(|s| s.first_paint.is_none()) {
            return;
        }
        let h = p.store.header();
        let (token, path) = (self.opener.token(), h.path.clone());
        if !p.real_wanted {
            p.look_asked = true;
            self.opener.want_look(token, path, (h.width, h.height), p.sensor.clone());
            return;
        }
        p.real_asked = true;
        if p.at_rest || p.token != token {
            // (Timed from now; or, where it follows at once, from the file's own request.)
            let at = if p.at_rest { trace::now() } else { p.asked_at };
            self.request = Some(Request { token, trigger: Trigger::Raw, file: path.to_string_lossy().into_owned(), at });
        }
        self.opener.want_real(token, path);
    }

    /// A picture asked for can't be had, so the one on the screen stays. If that
    /// is a RAW's preview, its real decode, or the look at its file, was given up for
    /// the other one: again.
    fn real_again(&mut self) {
        let Some(p) = self.picture.as_mut().filter(|p| p.raw == opener::Raw::Preview && !p.real_failed) else { return };
        (p.real_asked, p.look_asked) = (false, p.sensor.get().is_some());
        if !p.real_comes() {
            return self.zoomed_in();
        }
        let name = base_name(&p.store.header().path);
        self.say(words::raw_preview_message(&name));
        self.load_bar();
        self.refresh_chrome(false);
        self.sensor_known();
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
        assert!(v.win.seen(|s| s.asked.is_empty()), "{:?}", v.win.seen(|s| std::mem::take(&mut s.asked)));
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

    /// The pointer finds it before any drawing does: no value is said that isn't the
    /// picture's, and the file is opened anew.
    #[test]
    fn the_pointer_over_a_file_cut_short() {
        let dir = pictures("cut-pointer", &[("1.tif", 900, 600, [200, 0, 0])]);
        let file = dir.join("1.tif");
        let v = Viewer::open(Some(file.clone()), (300, 241));
        v.until_shown("1.tif");
        let first = v.app(|a| a.picture.as_ref().unwrap().token);
        let hover = || {
            v.app(|a| {
                let c = a.layout.canvas;
                a.hover(c.x + c.w / 2, c.y + c.h / 2);
                a.chrome.texts.pixel.clone()
            })
        };
        assert!(hover().contains("200"), "{}", hover());
        std::fs::File::options().write(true).open(&file).unwrap().set_len(5000).unwrap();
        let said = hover();
        assert!(!said.is_empty() && !said.contains("RGB"), "{said}");
        std::fs::write(&file, tiff(900, 600, |_, _| [0, 0, 200])).unwrap();
        v.until("the file opened anew", |a| a.picture.as_ref().is_some_and(|p| p.token > first));
        v.end(dir);
    }
}
