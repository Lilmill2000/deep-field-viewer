//! What the test pipe asks and the trace is told.

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Instant;

use dfv_engine::{plain_words, Doing, Error};
use windows::Win32::Graphics::Gdi::UpdateWindow;
use windows::Win32::UI::WindowsAndMessaging::GetWindowTextW;

use super::opener::Trigger;
use super::render::{BackBuffer, Rect};
use super::trace::Record;
use super::view::View;
use super::{
    cache, chrome, colour, first, folder, fullscreen, lazy, opener, previews, region, render, steps, testctl, text,
    words, App, PREVIEW_MEM_NOW, PREVIEW_MEM_PEAK, PREVIEW_READS, PREVIEW_SKIPS, PREVIEW_TOUCHES, PREVIEW_WRITES,
};

impl App {
    /// The test pipe's `taskbar`: the HRESULTs of §6.10's step and its values.
    fn taskbar_json(&self) -> String {
        use crate::json::{opt_str, str as js, Obj};
        let Some(t) = &self.taskbar else { return "null".into() };
        let hr = |h: Option<i32>| h.map_or_else(|| "null".into(), |h| h.to_string());
        let mut o = Obj::new();
        o.put("first_hr", hr(t.first_hr))
            .put("coinit", hr(t.coinit))
            .put("hr", hr(t.hr))
            .put("set", format!("[{}]", t.set.iter().map(|h| h.to_string()).collect::<Vec<_>>().join(",")))
            .put("commit", hr(t.commit))
            .put("values", format!("[{}]", t.values.iter().map(|v| js(v)).collect::<Vec<_>>().join(",")))
            .put("icon", opt_str(t.icon.as_ref().map(|p| p.to_string_lossy().into_owned()).as_deref()));
        o.line()
    }

    fn window_title(&self) -> String {
        let mut buf = [0u16; 1024];
        // SAFETY: our own window and a buffer to write into.
        let n = unsafe { GetWindowTextW(self.hwnd, &mut buf) }.max(0) as usize;
        String::from_utf16_lossy(&buf[..n.min(buf.len())])
    }

    /// One test-pipe request, answered on the window's thread (§15.1).
    pub(super) fn test_op(&mut self, op: &testctl::Op) -> String {
        use crate::json::{opt_str, str as js, Obj};
        use testctl::{num, rect_json, str_list, Op};
        let c = self.layout.canvas;
        let rect = |r: Rect| rect_json(r.x, r.y, r.w, r.h);
        match op {
            Op::State => {
                let mut o = Obj::new();
                o.put("pid", std::process::id().to_string());
                let store = match &self.picture {
                    Some(p) => {
                        let h = p.store.header();
                        let st = p.store.status();
                        let mut s = Obj::new();
                        s.put("path", js(&h.path.to_string_lossy()))
                            .put("width", h.width.to_string())
                            .put("height", h.height.to_string())
                            .put("how", js(&h.how))
                            .put("warning", opt_str(st.warning().as_deref()))
                            .put("error", opt_str(st.error().map(|e| plain_words(&e, Doing::Read)).as_deref()))
                            .put("top", h.top.to_string())
                            .put("held", format!("[{},{}]", p.frame.width(), p.frame.height()))
                            .put(
                                "region",
                                self.regions
                                    .have
                                    .as_ref()
                                    .filter(|_| self.regions.token() == p.token)
                                    .map_or_else(|| "null".into(), |r| format!("[{},{},{},{}]", r.span.x0, r.span.y0, r.span.x1, r.span.y1)),
                            )
                            .put("region_asked", self.regions.asked().is_some().to_string())
                            .put("region_cant", self.regions.cant().to_string())
                            .put("region_failed", opt_str(self.regions.failed.as_deref()))
                            .put("region_drawn", self.region_drawn.to_string())
                            .put("region_reads", region::READS.load(Ordering::Relaxed).to_string())
                            .put("done", st.done().to_string())
                            .put("version", st.version().to_string())
                            .put("bands", st.bands().to_string())
                            .put("bands_left", st.bands_left().to_string())
                            .put("bands_done", js(&(0..st.bands()).filter(|&b| st.band_done(b)).map(|b| b.to_string()).collect::<Vec<_>>().join(",")))
                            .put("first_pass_in", st.first_pass_in().to_string())
                            .put("grey", h.grey.to_string())
                            .put(
                                "profile",
                                opt_str(dfv_engine::colour::profile_name(h.icc.as_deref()).ok().flatten().as_deref()),
                            );
                        s.line()
                    }
                    None => "null".into(),
                };
                let (cw, ch) = render::client_size(self.hwnd);
                let boxes: Vec<&str> = self.boxes.iter().map(|(t, _)| t.as_str()).collect();
                let at: Vec<String> = self.boxes.iter().map(|(_, t)| num(*t)).collect();
                let time = |t: Option<f64>| t.map_or_else(|| "null".into(), num);
                o.put("store", store)
                    .put("open_error", opt_str(self.open_error.as_deref()))
                    .put(
                        "loading",
                        // A RAW preview's picture is still coming (its real decode, §12b).
                        self.picture
                            .as_ref()
                            .is_some_and(|p| self.loaded.is_none() || (p.raw == opener::Raw::Preview && !p.real_failed))
                            .to_string(),
                    )
                    .put("zoom", num(self.view.zoom))
                    .put("cx", num(self.view.cx))
                    .put("cy", num(self.view.cy))
                    .put("fitted", self.view.fitted.to_string())
                    .put("canvas", rect(c))
                    .put("toolbar", rect(self.layout.toolbar))
                    .put("status", rect(self.layout.status))
                    .put("client", format!("[{cw},{ch}]"))
                    .put("dpi", self.dpi().to_string())
                    .put("title", js(&self.window_title()))
                    .put("frame_made", self.frame_made.to_string())
                    .put("first_by", js(if self.first_adopted { "thread" } else { "window" }))
                    .put("first_miss", js(self.first_miss))
                    .put("show_variant", js(&first::variant_name()))
                    .put("first_on_screen", first::check_json())
                    .put("activate_pending", self.activate_pending.to_string())
                    .put("cloaked", self.cloaked.to_string())
                    .put("complete", self.complete.to_string())
                    .put("window_shown", num(self.startup.window_shown))
                    .put("first_paint_done", time(self.first_paint_done))
                    .put("full_paint_done", time(self.full_paint_done))
                    .put("test_size", self.test_size.map_or_else(|| "null".into(), |(w, h)| format!("[{w},{h}]")))
                    .put("boxes", str_list(boxes))
                    .put("boxes_at", format!("[{}]", at.join(",")));
                // The view's drawing (P3-3).
                let levels = self.picture.as_ref().and_then(|p| p.levels.as_ref());
                let k = self.level();
                let t = self.view.zoom * (1u64 << k) as f64;
                let filter = match render::filter_for(t) {
                    render::Filter::Box => "box",
                    render::Filter::Bilinear => "bilinear",
                    render::Filter::Nearest => "nearest",
                };
                let pans: Vec<String> = self.pan_log.iter().map(|(a, b)| format!("[{},{}]", num(*a), num(*b))).collect();
                let drawn = self.drawn.iter().filter(|d| d.load(Ordering::Relaxed)).count();
                o.put("level", k.to_string())
                    .put("deepest", self.picture.as_ref().map_or(0, |p| p.store.header().deepest).to_string())
                    .put("levels_built", levels.map_or(0, |l| l.built()).to_string())
                    .put("levels_units", levels.map_or(0, |l| l.units()).to_string())
                    .put("filter", js(filter))
                    .put("progress", num(self.picture.as_ref().map_or(0.0, |p| p.store.status().progress())))
                    .put("drawn_rows", drawn.to_string())
                    .put("dragging", self.drag.is_some().to_string())
                    .put("full_draws", self.full_draws.to_string())
                    .put("shifts", self.shifts.to_string())
                    .put("fallback_rows", self.fallback_rows.to_string())
                    .put("fallback_now", self.fallback.iter().filter(|f| **f).count().to_string())
                    .put("pan_log", format!("[{}]", pans.join(",")));
                // The strips (P3-4).
                let ch = &self.chrome;
                let t = &ch.texts;
                let opt_rect = |r: Option<Rect>| r.map_or_else(|| "null".into(), rect);
                let buttons: Vec<String> = words::TOOLBAR
                    .iter()
                    .enumerate()
                    .map(|(i, tool)| {
                        let mut b = Obj::new();
                        b.put("text", opt_str(tool.text))
                            .put("shown", opt_str(tool.text.map(words::shown)))
                            .put("tip", js(tool.tip))
                            .put("keys", str_list(tool.keys.iter().copied()))
                            .put("checkable", tool.checkable.to_string())
                            .put("rect", opt_rect(ch.buttons.get(i).copied()))
                            .put("hot", (t.hot == Some(i)).to_string())
                            .put("down", (t.down == Some(i)).to_string());
                        b.line()
                    })
                    .collect();
                let mut bar = Obj::new();
                bar.put("visible", t.bar.visible.to_string())
                    .put("busy", t.bar.busy.to_string())
                    .put("value", t.bar.value.to_string())
                    .put("rect", opt_rect(ch.status.bar));
                let mut rects = Obj::new();
                rects
                    .put("warn", opt_rect(ch.status.warn))
                    .put("msg", rect(ch.status.msg))
                    .put("bar", opt_rect(ch.status.bar))
                    .put("pixel", rect(ch.status.pixel))
                    .put("zoom", rect(ch.status.zoom));
                o.put("text_ready", self.text_ready.to_string())
                    .put("font", ch.font.as_ref().map_or_else(|| "null".into(), |f| format!("{{\"face\":{},\"points\":{},\"dpi\":{},\"lf_height\":{}}}", js(text::FACE), text::POINTS, f.dpi, text::lf_height(f.dpi))))
                    .put("msg", js(&t.msg))
                    .put("msg_shown", js(&ch.msg_shown))
                    .put("msg_tip", js(&chrome::tip_text(ch, chrome::TIP_MSG)))
                    .put("warn", js(&t.warn))
                    .put("warn_visible", ch.status.warn.is_some().to_string())
                    .put("warn_shown", js(&ch.warn_shown))
                    .put("warn_tip", js(&chrome::tip_text(ch, chrome::TIP_WARN)))
                    .put("pixel", js(&t.pixel))
                    .put("hovers", self.hovers.to_string())
                    .put("zoom_label", js(&t.zoom))
                    .put("load_bar", bar.line())
                    .put("status_rects", rects.line())
                    .put("buttons", format!("[{}]", buttons.join(",")))
                    .put("maximised", ch.maximised.to_string())
                    .put("tooltips", ch.tips.is_some().to_string())
                    .put("comctl32", lazy::COMCTL32.loaded().to_string())
                    .put("empty_text", opt_rect(self.empty_text));
                // Opening and paging (P3-5).
                let path_js = |p: &Option<PathBuf>| opt_str(p.as_ref().map(|p| p.to_string_lossy().into_owned()).as_deref());
                let n = self.opener.counts();
                let mut op = Obj::new();
                op.put("opens", n.opens.to_string())
                    .put("made", n.made.to_string())
                    .put("most_at_once", n.most.to_string())
                    .put("problems", str_list(n.problems.iter().map(|s| s.as_str())))
                    .put("running", n.running.to_string())
                    .put("retiring", n.retiring.to_string())
                    .put("hold", n.hold.to_string())
                    .put("hold_raw", n.hold_raw.to_string())
                    .put("wanted", n.wanted.to_string())
                    .put("token", self.opener.token().to_string());
                let rects = self.arrow_rects();
                let arrows: Vec<String> = (0..2)
                    .map(|i| {
                        let a = &self.arrows[i];
                        let mut b = Obj::new();
                        b.put("step", a.step.to_string())
                            .put("visible", a.visible.to_string())
                            .put("opacity", num(a.opacity))
                            .put("rect", rect(rects[i]))
                            .put("hot", (self.arrow_hot == Some(i)).to_string())
                            .put("down", (self.arrow_down == Some(i)).to_string())
                            .put("tip", js(if a.step > 0 { words::ARROW_NEXT_TIP } else { words::ARROW_PREV_TIP }));
                        b.line()
                    })
                    .collect();
                o.put("pending_path", path_js(&self.pending_path))
                    .put("paging_from", path_js(&self.paging_from))
                    .put("loaded_note", js(&self.loaded_note))
                    .put("cancelled", self.picture.as_ref().is_some_and(|p| p.store.status().cancelled()).to_string())
                    .put("opener", op.line())
                    .put("arrows", format!("[{}]", arrows.join(",")))
                    .put("arrow_tips", format!("[{}]", self.chrome.arrow_tips.iter().map(|r| rect(*r)).collect::<Vec<_>>().join(",")))
                    .put("ole32", lazy::OLE32.loaded().to_string())
                    .put("shell32", lazy::SHELL32.loaded().to_string())
                    .put("drop", self.drop_on.to_string())
                    .put("taskbar", self.taskbar_json())
                    .put("icons", format!("[{},{}]", self.icons[0], self.icons[1]))
                    .put("trigger", opt_str(self.shot.as_ref().map(|s| s.trigger.name())))
                    .put("seq", self.shot.as_ref().map_or(0, |s| s.seq).to_string());
                // Colour and the preview cache (P3-6).
                let colour = match self.screen() {
                    Some(s) => {
                        let mut c = Obj::new();
                        c.put("means", js(s.means.name())).put("note", js(&s.note())).put("name", js(&s.name));
                        c.line()
                    }
                    None => "null".into(),
                };
                let size = |p: &Option<Arc<previews::Preview>>| p.as_ref().map_or_else(|| "null".into(), |p| format!("[{},{}]", p.w, p.h));
                o.put("colour", colour)
                    .put("colour_override", self.colour_override.is_some().to_string())
                    .put("waiting_preview", size(&self.waiting))
                    .put("pending_preview", size(&self.pending_preview))
                    .put("preview", size(&self.picture.as_ref().and_then(|p| p.preview.clone())))
                    .put("preview_rows", self.preview_rows.iter().filter(|r| **r).count().to_string())
                    .put("filled_rows", self.filled_rows().to_string())
                    .put("spread", self.picture.as_ref().is_some_and(|p| p.store.status().spread()).to_string())
                    .put("coarse", self.picture.as_ref().is_some_and(|p| p.store.status().coarse().is_some()).to_string())
                    .put("coarse_drawn", self.picture.as_ref().is_some_and(|p| self.coarse_for == Some(p.token)).to_string())
                    .put("preview_reads", PREVIEW_READS.load(Ordering::Relaxed).to_string())
                    .put("preview_writes", PREVIEW_WRITES.load(Ordering::Relaxed).to_string())
                    .put("preview_touches", PREVIEW_TOUCHES.load(Ordering::Relaxed).to_string())
                    .put("preview_skips", PREVIEW_SKIPS.load(Ordering::Relaxed).to_string())
                    .put("preview_asked", self.picture.as_ref().is_some_and(|p| p.preview_asked).to_string())
                    .put("cache_dir", js(&previews::cache_dir().to_string_lossy()));
                // The RAW preview (P3-9).
                let raw = match self.picture.as_ref().map(|p| p.raw) {
                    Some(opener::Raw::Preview) => "preview",
                    Some(opener::Raw::Real) => "real",
                    _ => "none",
                };
                o.put("preview_tag", self.chrome.texts.chip.to_string())
                    .put("raw", js(raw))
                    .put("real_asked", self.picture.as_ref().is_some_and(|p| p.real_asked).to_string())
                    .put("raw_wait", opt_str(self.raw_wait.map(|a| if a == words::Act::Crop { "crop" } else { "save_as" })))
                    .put("raw_waits_done", self.raw_waits_done.to_string())
                    .put("handoff", self.handoff_json());
                // Full screen, Remote Desktop, DPI changes (P3-7).
                let b = &self.bar;
                let items: Vec<String> = b
                    .items
                    .iter()
                    .enumerate()
                    .map(|(i, r)| {
                        let mut e = Obj::new();
                        e.put("text", opt_str(fullscreen::entry_text(i)))
                            .put("shown", opt_str(fullscreen::entry_shown(i)))
                            .put("tip", js(fullscreen::entry_tip(i)))
                            .put("rect", rect(*r))
                            .put("hot", (b.hot == Some(i)).to_string())
                            .put("down", (b.down == Some(i)).to_string());
                        e.line()
                    })
                    .collect();
                let mut bar = Obj::new();
                bar.put("built", b.built.to_string())
                    .put("visible", b.visible.to_string())
                    .put("y", b.y.to_string())
                    .put("width", b.w.to_string())
                    .put("height", b.h.to_string())
                    .put("dpi", b.dpi.to_string())
                    .put("down", b.down().to_string())
                    .put("sliding", b.sliding().to_string())
                    .put("buttons", format!("[{}]", items.join(",")))
                    .put("ys", format!("[{}]", b.ys.iter().map(|y| y.to_string()).collect::<Vec<_>>().join(",")))
                    .put("tips", format!("[{}]", self.chrome.bar_tips.iter().map(|r| rect(*r)).collect::<Vec<_>>().join(",")));
                let presents: Vec<String> = self.row_presents.iter().map(|t| num(*t)).collect();
                o.put("full_screen", self.full.is_some().to_string())
                    .put("bar", bar.line())
                    .put("toolbar_visible", (self.full.is_none() && self.layout.toolbar.h > 0).to_string())
                    .put("status_visible", (self.full.is_none() && self.layout.status.h > 0).to_string())
                    .put("watching", self.watch_timer.to_string())
                    .put("foreground", self.is_foreground().to_string())
                    .put("remote", self.remote.on.to_string())
                    .put("remote_forced", self.remote.forced.to_string())
                    .put("remote_checks", self.remote.checks.to_string())
                    .put("scrolls", self.scrolls.to_string())
                    .put("row_presents", format!("[{}]", presents.join(",")))
                    .put("busy_timer", self.busy_timer.to_string())
                    .put("fade_timer", self.fade_timer.to_string())
                    .put("dpi_seen", self.dpi_seen.map_or_else(|| "null".into(), |d| d.to_string()))
                    .put("dpi_changes", self.dpi_changes.to_string());
                o.line()
            }
            Op::Foreground { on } => {
                self.foreground_override = *on;
                "{\"ok\":true}".into()
            }
            Op::PreviewName { path } => {
                let p = std::path::Path::new(path);
                let mut o = Obj::new();
                match (previews::cache_path(p), previews::cache_key(p)) {
                    (Ok(c), Ok(k)) => o.put("path", js(&c.to_string_lossy())).put("key", js(&k)),
                    (Err(e), _) | (_, Err(e)) => o.put("path", "null".into()).put("refused", js(&e.to_string())),
                };
                o.line()
            }
            Op::Colour { mode } => {
                self.colour_override = match mode.as_str() {
                    "none" => Some(None),
                    "identity" => Some(Some(colour::Screen::identity())),
                    _ => None,
                };
                self.redraw();
                // SAFETY: our own window.
                unsafe {
                    let _ = UpdateWindow(self.hwnd);
                }
                "{\"ok\":true}".into()
            }
            Op::SetView { fit, zoom, pan } => {
                let (fit, zoom, pan) = (*fit, *zoom, *pan);
                self.change_view(|v, g| {
                    if fit {
                        *v = View::fitted(g);
                    }
                    if let Some(z) = zoom {
                        v.set_zoom(z, None, g);
                    }
                    if pan != (0.0, 0.0) {
                        v.pan_by(pan.0, pan.1, g);
                    }
                });
                // SAFETY: our own window.
                unsafe {
                    let _ = UpdateWindow(self.hwnd);
                }
                "{\"ok\":true}".into()
            }
            Op::ColourTime { w, h, reps } => {
                let Some(screen) = self.screen() else { return "{\"error\":\"no conversion for this picture\"}".into() };
                let (w, h) = (*w as usize, *h as usize);
                let mut px = vec![0u8; w * h * 4];
                let mut seed = 1u32;
                for b in px.iter_mut() {
                    seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                    *b = (seed >> 16) as u8;
                }
                let stride = w * 4;
                let rows = 8;
                let chunks = h.div_ceil(rows);
                let workers = dfv_engine::worker_count().clamp(1, chunks.max(1));
                let time_pool = |px: &mut [u8]| {
                    let base = px.as_mut_ptr() as usize;
                    let next = std::sync::atomic::AtomicUsize::new(0);
                    let s: &colour::Screen = &screen;
                    let work = || loop {
                        let c = next.fetch_add(1, Ordering::Relaxed);
                        if c >= chunks {
                            break;
                        }
                        for y in c * rows..((c + 1) * rows).min(h) {
                            // SAFETY: each row is handed out once, inside the buffer.
                            let row = unsafe { std::slice::from_raw_parts_mut((base + y * stride) as *mut u8, stride) };
                            s.bgrx(row);
                        }
                    };
                    let t = Instant::now();
                    dfv_core::api::pool_for(workers - 1).in_place_scope(|sc| {
                        for _ in 1..workers {
                            sc.spawn(|_| work());
                        }
                        work();
                    });
                    t.elapsed().as_secs_f64() * 1e3
                };
                let pool: Vec<String> = (0..*reps).map(|_| num(time_pool(&mut px))).collect();
                let t = Instant::now();
                screen.bgrx(&mut px);
                let one = t.elapsed().as_secs_f64() * 1e3;
                format!(
                    "{{\"w\":{w},\"h\":{h},\"workers\":{workers},\"pool_ms\":[{}],\"one_thread_ms\":{},\"means\":{}}}",
                    pool.join(","),
                    num(one),
                    js(screen.means.name())
                )
            }
            Op::Words => {
                let mut o = Obj::new();
                for (k, v) in words::samples() {
                    o.put(k, js(&v));
                }
                let zooms: Vec<String> = words::ZOOM_SAMPLES.iter().map(|(k, z)| format!("[{},{}]", js(k), num(*z))).collect();
                o.put("zoom_samples", format!("[{}]", zooms.join(",")));
                o.line()
            }
            Op::ClearPanLog => {
                self.pan_log.clear();
                "{\"ok\":true}".into()
            }
            Op::Open { path, trigger } => {
                let t = match trigger.as_str() {
                    "drop" => Trigger::Drop,
                    "key" => Trigger::Key,
                    "arrow" => Trigger::Arrow,
                    _ => Trigger::Open,
                };
                self.open_path(PathBuf::from(path), t);
                "{\"ok\":true}".into()
            }
            Op::Section { make } => self.section_json(*make),
            Op::Memory => self.memory_json(),
            Op::Modifiers { ctrl } => {
                self.ctrl_override = *ctrl;
                "{\"ok\":true}".into()
            }
            Op::Cache => {
                let r = self.cache.report();
                let st = &r.stats;
                let entries: Vec<String> = r
                    .entries
                    .iter()
                    .map(|(path, bytes, view)| {
                        let mut e = Obj::new();
                        e.put("path", js(path))
                            .put("bytes", bytes.to_string())
                            .put("view", view.map_or_else(|| "null".into(), |c| format!("[{},{},{}]", c.w, c.h, c.dpi)));
                        e.line()
                    })
                    .collect();
                let mut o = Obj::new();
                o.put("on", r.on.to_string())
                    .put("running", r.running.to_string())
                    .put("current", opt_str(r.current.as_deref()))
                    .put("entries", format!("[{}]", entries.join(",")))
                    .put("count", r.entries.len().to_string())
                    .put("bytes", r.bytes.to_string())
                    .put("inflight", opt_str(r.inflight.as_ref().map(|(p, _)| p.as_str())))
                    .put("decoding", r.inflight.as_ref().is_some_and(|(_, d)| *d).to_string())
                    .put("limit", st.limit.to_string())
                    .put("available", dfv_engine::available_ram().to_string())
                    .put("max_pictures", cache::MAX_PICTURES.to_string())
                    .put("ram_part", cache::RAM_PART.to_string())
                    .put("workers", cache::workers().to_string())
                    .put("weak", r.weak.to_string())
                    .put("only", r.only.map_or_else(|| "null".into(), |s| s.to_string()))
                    .put("background", r.background.to_string())
                    .put("usable_cpus", dfv_engine::budget::usable_cpus().map_or_else(|| "null".into(), |n| n.to_string()))
                    .put("size_skipped", st.size_skipped.to_string())
                    .put("weak_skipped", st.weak_skipped.to_string())
                    .put("made", st.made.to_string())
                    .put("hits", st.hits.to_string())
                    .put("drops", st.drops.to_string())
                    .put("over_budget", st.over_budget.to_string())
                    .put("kinds_skipped", st.kinds_skipped.to_string())
                    .put("refused", st.refused.to_string())
                    .put("cancelled", st.cancelled.to_string())
                    .put("remade", st.remade.to_string())
                    .put("stale", st.stale.to_string())
                    .put("peak_count", st.peak_count.to_string())
                    .put("peak_bytes", st.peak_bytes.to_string())
                    .put("violations", st.violations.to_string())
                    .put("alloc_failures", st.alloc_failures.to_string())
                    .put("canvas", format!("[{},{},{}]", self.cache_canvas().w, self.cache_canvas().h, self.cache_canvas().dpi));
                o.line()
            }
            Op::Prefetch { keep_running, delay_ms, reset } => {
                if let Some(k) = keep_running {
                    self.cache.set_keep_running(*k);
                }
                if let Some(d) = delay_ms {
                    self.cache.set_delay(*d);
                }
                if *reset {
                    self.cache.reset_stats();
                }
                "{\"ok\":true}".into()
            }
            Op::Neighbour { path, step } => {
                format!("{{\"path\":{}}}", opt_str(folder::neighbour(path, *step, &folder::READ_EXTS).as_deref()))
            }
            Op::ReadExts => format!("{{\"exts\":{}}}", str_list(folder::READ_EXTS)),
            Op::HoldOpen { on } => {
                self.opener.set_hold(*on);
                "{\"ok\":true}".into()
            }
            Op::HoldRaw { on } => {
                self.opener.set_hold_raw(*on);
                "{\"ok\":true}".into()
            }
            Op::Linger { ms, open_delay_ms } => {
                self.opener.set_linger(*ms, *open_delay_ms);
                "{\"ok\":true}".into()
            }
            Op::FailLoad { text } => {
                self.fail_load(text.clone());
                "{\"ok\":true}".into()
            }
            Op::Pointer { at, real } => {
                self.pointer_override = *at;
                self.pointer_real = *real;
                "{\"ok\":true}".into()
            }
            Op::Boxes => format!("{{\"boxes\":{}}}", str_list(self.boxes.iter().map(|(t, _)| t.as_str()))),
            Op::ToWidget { x, y } => {
                // Device px from the canvas's top-left (Canvas.to_widget x devicePixelRatio).
                let (px, py) = self.view.to_widget(*x, *y, c.w as f64, c.h as f64);
                format!("{{\"x\":{},\"y\":{}}}", num(px), num(py))
            }
            Op::Dump { overlay } => {
                let overlays = if *overlay { self.overlays() } else { Vec::new() };
                let Some(buf) = self.buf.as_mut() else {
                    return "{\"error\":\"no frame yet\"}".into();
                };
                self.dumps += 1;
                let path = std::env::temp_dir().join(format!("dfv-dump-{}-{}.bgrx", std::process::id(), self.dumps));
                let (w, h) = (buf.w, buf.h);
                let stride = buf.stride();
                let mut pixels = buf.pixels().to_vec();
                for (r, px) in &overlays {
                    for j in 0..r.h as usize {
                        let at = (r.y as usize + j) * stride + r.x as usize * 4;
                        pixels[at..at + r.w as usize * 4].copy_from_slice(&px[j * r.w as usize * 4..(j + 1) * r.w as usize * 4]);
                    }
                }
                if let Err(e) = std::fs::write(&path, &pixels) {
                    return format!("{{\"error\":{}}}", js(&e.to_string()));
                }
                let mut o = Obj::new();
                o.put("path", js(&path.to_string_lossy()))
                    .put("width", w.to_string())
                    .put("height", h.to_string())
                    .put("canvas", rect(c));
                o.line()
            }
        }
    }

    /// What each owner holds now, bytes (P4-1, PHASE4_DESIGN 3.1). `private`:
    /// whether its bytes are the process's own (counted in private bytes):
    /// the section's pages, and the back buffers (GDI DIB sections), are not.
    fn owners(&self) -> Vec<(String, u64, bool)> {
        let mut v: Vec<(String, u64, bool)> = Vec::new();
        if let Some(p) = &self.picture {
            // A picture shown from its file's mapping (P4-8): its bytes are
            // the file cache's, not the process's own.
            v.push(("frame".into(), p.frame.width() as u64 * p.frame.height() as u64 * 3, !p.frame.is_view()));
            if let Some(l) = &p.levels {
                // What each level holds now: 0 until the levels are wanted (P4-6).
                let top = p.store.header().top as u32;
                for k in 1..=l.deepest {
                    v.push((format!("level{}", k + top), l.level_bytes(k), true));
                }
            }
            // The hand-off's section (a copy of the frame and levels; P4-6:
            // made only when a hand-off is asked for), or the one the tools have.
            let sec = p.section.as_ref().or(self.handoff.as_ref().and_then(|c| c.section.as_ref()));
            v.push(("section".into(), sec.map_or(0, |s| s.size()), false));
            // The engine plan's figure for its working memory (not measured).
            v.push(("decoder_scratch_planned".into(), u64::try_from(p.store.scratch()).unwrap_or(u64::MAX), true));
        }
        let bb = |b: &Option<BackBuffer>| b.as_ref().map_or(0, |b| b.w.max(0) as u64 * b.h.max(0) as u64 * 4);
        v.push(("back_buffer".into(), bb(&self.buf), false));
        v.push(("spare".into(), bb(&self.spare), false));
        v
    }

    /// Keep the largest bytes seen per owner (at the start-up steps and at
    /// every `memory` request).
    pub(super) fn note_memory(&mut self) {
        for (name, now, _) in self.owners() {
            match self.mem_peak.iter_mut().find(|(n, _)| *n == name) {
                Some(e) => e.1 = e.1.max(now),
                None => self.mem_peak.push((name, now)),
            }
        }
    }

    /// The pipe's `memory` (P4-1): bytes now and at peak by owner, the
    /// process's counters, and the rest (private bytes less the owners'
    /// private bytes; working set less every owner).
    fn memory_json(&mut self) -> String {
        use crate::json::Obj;
        self.note_memory();
        let mut owners: Vec<String> = Vec::new();
        let (mut own_private, mut own_all) = (0u64, 0u64);
        let item = |now: u64, peak: u64, private: bool| {
            let mut o = Obj::new();
            o.put("now", now.to_string()).put("peak", peak.to_string()).put("private", private.to_string());
            o.line()
        };
        for (name, now, private) in self.owners() {
            let peak = self.mem_peak.iter().find(|(n, _)| *n == name).map_or(now, |e| e.1);
            if name != "decoder_scratch_planned" {
                if private {
                    own_private += now;
                }
                own_all += now;
            }
            owners.push(format!("{}:{}", crate::json::str(&name), item(now, peak, private)));
        }
        // The cache's pictures: memory of their own (P4-6: never in sections).
        let r = self.cache.report();
        own_private += r.bytes;
        own_all += r.bytes;
        owners.push(format!("\"cache\":{}", item(r.bytes, r.stats.peak_bytes, true)));
        let pv = PREVIEW_MEM_NOW.load(Ordering::Relaxed);
        own_private += pv;
        own_all += pv;
        owners.push(format!("\"preview_writer\":{}", item(pv, PREVIEW_MEM_PEAK.load(Ordering::Relaxed), true)));
        let (faults, private, ws, peak_ws, peak_private) = steps::memory();
        let mut o = Obj::new();
        o.put("owners", format!("{{{}}}", owners.join(",")))
            // (P4-6: never; the section is a copy made at a hand-off.)
            .put("frame_in_section", "false".to_string())
            // (P4-8: level 0 is the file's mapping, PHASE4_DESIGN 6.1.)
            .put("frame_view", self.picture.as_ref().is_some_and(|p| p.frame.is_view()).to_string())
            .put("private", private.to_string())
            .put("peak_private", peak_private.to_string())
            .put("ws", ws.to_string())
            .put("peak_ws", peak_ws.to_string())
            .put("faults", faults.to_string())
            .put("rest_private", (private as i64 - own_private as i64).to_string())
            .put("rest_ws", (ws as i64 - own_all as i64).to_string());
        o.line()
    }

    /// The trace line of the picture on screen (or of the open that
    /// failed), once its first paint is done and its load has ended and its
    /// last rows are painted.
    pub(super) fn maybe_send_trace(&mut self) {
        if self.tracer.is_none() {
            return;
        }
        let Some(s) = &self.shot else { return };
        if s.sent {
            return;
        }
        let (Some(first), Some(full)) = (s.first_paint, s.full_paint) else { return };
        let loaded = match (&self.picture, s.error.is_some()) {
            (_, true) => None,
            (Some(_), false) => match self.loaded {
                Some(l) => Some(l),
                None => return,
            },
            (None, false) => return,
        };
        let (width, height, orientation, workers, first_band, error) = match (&self.picture, &s.error) {
            (Some(p), None) => {
                let h = p.store.header();
                let st = p.store.status();
                let error = match &self.fail_text {
                    Some(t) => Some(plain_words(&Error::internal(t.clone()), Doing::Read)),
                    None => st.error().map(|e| plain_words(&e, Doing::Read)),
                };
                (h.width, h.height, h.turn, Some(p.store.workers()), st.first_band_at().map(|t| self.clock.unix(t)), error)
            }
            (_, e) => (0, 0, 1, None, None, e.clone()),
        };
        let r = Record {
            seq: s.seq,
            trigger: s.trigger.name(),
            file: s.file.clone(),
            width,
            height,
            orientation,
            error,
            process_created: self.startup.process_created,
            main_entered: self.startup.main_entered,
            key_pressed: s.key_pressed,
            decode_started: s.decode_started,
            decode_done: loaded.map(|l| l.decode_done),
            window_created: self.startup.window_created,
            window_shown: self.startup.window_shown,
            first_paint_done: first,
            read_ms: Some(s.read_ms),
            decode_ms: loaded.map(|l| l.decode_ms),
            scale_ms: self.scale_ms,
            first_band,
            preview: self.picture.as_ref().is_some_and(|p| p.raw == opener::Raw::Preview) && s.error.is_none(),
            cache_hit: s.cache_hit,
            fade: if self.fade_off { "off" } else { "windows" },
            modules_at_first_frame: self.modules.clone(),
            workers,
            full_paint_done: Some(full),
            steps: Some(steps::json(&steps::list())),
            show_messages: Some(steps::show_messages_json()),
            modules_before_show: self.modules_before_show.clone(),
        };
        if let Some(s) = self.shot.as_mut() {
            s.sent = true;
        }
        if let Some(t) = self.tracer.as_mut() {
            t.line(r);
        }
    }
}
