//! One picture converted into a file (PHASE2_DESIGN §3.4), for `dfv_app convert
//! <in> <out> [options]`, `batch`, the window and the server.
//!
//! 1. A format whose writer isn't built gives exit 3 before anything is opened
//!    (A.3 row 1); a switch that the format has no use for, exit 2.
//! 2. `Store::open_to_save`: an error is `Can't open {name}:` (exit 1).
//! 3. `dfv_engine::export::save` does the rest: which writers there are, which
//!    way the pixels take to them and what a format can't hold are its business.
//! 4. A load error is `Couldn't read {name}:` (exit 1).
//! 5. Saved: the success line and the notes (`Done`). A refusal is
//!    `Couldn't save {name}:` + `plain_words(e, Save)` (exit 1), "not yet"
//!    (exit 3), or cancelled (exit 4).

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicI32;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dfv_engine::export::geometry::is_level;
use dfv_engine::export::{self, anim, extra, formats, pages, Lost, NotYet, Progress, Refusal, Request, Road};
use dfv_engine::meta::Remove;
use dfv_engine::work::stopping;
use dfv_engine::paths::long_path;
use dfv_engine::{identify, messages, plain_words, sizeless, Budget, Doing, Error, ErrorKind, Header, How, Kind, Store};

use crate::ask::{Colour, Convert};
use crate::exit::{EXIT_CANCELLED, EXIT_DONE, EXIT_FAILED, EXIT_NOT_YET, EXIT_USAGE};
use crate::failure::{failure, name_of};
use crate::service::Limits;
use crate::stop::asked;
use crate::trace::{ms, Trace};
use crate::{json, words};

/// The engine's request for these arguments, on `threads` threads: every switch
/// goes over here, but for those that say how the picture is opened (`opening`), and
/// `fit`, for which it has to be open (`fitted`).
pub fn request(c: &Convert, fmt: &'static formats::SaveFormat, threads: usize, many: Option<&OneOfMany>) -> Request {
    let (hs, vs) = c.subsampling.factors();
    Request {
        fmt,
        quality: c.quality.map(|q| q as u8),
        own_quality: c.own_quality,
        lossless: c.lossless,
        subsampling: (hs as u8, vs as u8),
        box_: c.box_,
        out_size: c.size,
        angle: c.angle,
        ppi: c.ppi,
        colour: match c.colour {
            Colour::Auto => export::Colour::Auto,
            Colour::Srgb => export::Colour::Srgb,
        },
        tag: c.tag,
        linear: c.linear,
        threads: c.testing.workers.unwrap_or(threads),
        ram: c.testing.ram,
        bigtiff_from: c.testing.bigtiff_from.unwrap_or(formats::TIFF_CLASSIC_MAX),
        overlap: !c.testing.no_overlap,
        dump_pixels: c.testing.dump_pixels.as_ref().map(PathBuf::from),
        folder_tried: many.is_some_and(|m| m.folder_tried),
        all_or_none: many.is_some_and(|m| m.beside),
        part: many.map(|m| m.part.clone()),
        eight_bits: c.eight_bits,
        remove: Remove { location: c.remove.location, all: c.remove.all },
        progress: None,
        webp_refuse: c.testing.webp_refuse,
        into: None,
        in_memory: None,
    }
}

/// The page to open, of a RAW whether its camera's own JPEG, and the size at which a
/// drawing (SVG, a page of a PDF) is drawn, when the whole of it is saved (a part, or what
/// `fit` makes of it: `anew`). How much of any other will do. (A RAW's own JPEG only for
/// who asks for that: it doesn't look as what is made of the sensor's data. And none where
/// it is made smaller in linear light: the readers average what the file holds.)
pub fn opening(c: &Convert) -> How {
    let size = c.size.filter(|_| c.box_.is_none());
    let raw = || matches!(identify(&long_path(Path::new(&c.input))), Ok(Some(Kind::Raw | Kind::RawMaybe)));
    let enough = c.fit.filter(|_| c.box_.is_none() && !c.linear && (c.raw_preview || !raw()));
    How { page: c.page.unwrap_or(0), camera_preview: c.raw_preview, size, enough, ..How::default() }
}

/// `fit`, if there is one, put into `req`: the part of the picture of `h` that is saved,
/// and its size. Of one that is cropped it is the crop's.
pub fn fitted(c: &Convert, h: &Header, req: &mut Request) {
    let Some(want) = c.fit else { return };
    (req.box_, req.out_size) = match c.box_ {
        None => h.request(&want),
        Some([cx, cy, w, h]) => {
            let crop = (w.round_ties_even().max(1.0) as u32, h.round_ties_even().max(1.0) as u32);
            let (part, size) = want.request(crop, crop);
            let box_ = match part {
                None => [cx, cy, w, h],
                // (The middle of the crop, and of one that isn't turned from a whole pixel on.)
                Some([x, y, w_, h_]) if is_level(c.angle) => [cx - w / 2.0 + x, cy - h / 2.0 + y, w_, h_],
                Some([_, _, w_, h_]) => [cx, cy, w_, h_],
            };
            (Some(box_), size)
        }
    };
}

/// How the words of `within` end.
pub(crate) const TOO_MANY: &str = " aren't taken here.";

/// The size of what `req` makes of the picture of `h`.
pub(crate) fn size_of(h: &Header, req: &Request) -> (u32, u32) {
    let side = |n: f64| n.round_ties_even().max(1.0) as u32;
    req.out_size.or(req.box_.map(|[_, _, w, h]| (side(w), side(h)))).unwrap_or((h.width, h.height))
}

/// Refused, if the picture of `h` or what `req` makes of it has more pixels than
/// `limits` lets through.
pub(crate) fn within(limits: Option<Limits>, h: &Header, req: &Request) -> Result<(), Refusal> {
    let Some(limits) = limits else { return Ok(()) };
    let (full, out) = (h.full.unwrap_or((h.width, h.height)), size_of(h, req));
    // (A drawing has no pixels but those it is drawn with.)
    let read = if h.drawn && req.out_size.is_some() { out } else { full };
    for (what, (w, h), most) in [("This picture", read, limits.pixels), ("The picture asked for", out, limits.out_pixels)] {
        if u64::from(w) * u64::from(h) > most {
            let (w, h) = (words::grouped(w.into(), 0), words::grouped(h.into(), 0));
            return Err(Refusal::Words(Error::value(format!("{what} has {w} x {h} pixels, and more than {}{TOO_MANY}", words::grouped(most as f64, 0)))));
        }
    }
    Ok(())
}

/// `store` opened again if it is a drawing, for the part of it that `req` asks
/// for at another size to be drawn at that size: `req`'s box is then one in that.
/// (With `fit` all of it too, whose size wasn't known before it was open.)
pub(crate) fn anew(c: &Convert, store: Store, input: &Path, budget: Budget, req: &mut Request) -> Result<Store, Error> {
    fitted(c, store.header(), req);
    let (w, h) = (f64::from(store.header().width), f64::from(store.header().height));
    let all = c.fit.map(|_| [w / 2.0, h / 2.0, w, h]);
    let (Some(box_), Some(size)) = (req.box_.or(all), req.out_size) else { return Ok(store) };
    let Some((how, box_)) = sizeless::to_save(store.header(), box_, req.angle, size) else { return Ok(store) };
    drop(store);
    req.box_ = box_;
    Store::open_to_save(input, budget, how)
}

/// A.3's words for a "not yet".
pub fn not_yet_words(n: &NotYet) -> String {
    match n {
        NotYet::Format(name) => words::not_yet_format(name),
    }
}

/// Whose picture it is.
pub enum Who<'a> {
    /// The only one. `stop` is 1 when it is given up, and `join` is called before what
    /// may take long, for that to be heard (Ctrl+C: `console::join`).
    Alone { stop: &'a AtomicI32, join: &'a dyn Fn() },
    OneOfMany(OneOfMany<'a>),
}

/// What `batch` says of a picture that is one of many.
pub struct OneOfMany<'a> {
    /// The file to write, which `batch` puts in its place.
    pub part: PathBuf,
    /// One was saved in the same folder before.
    pub folder_tried: bool,
    /// Others are converted beside it: if it is too big for the memory it was
    /// given, it is to be tried again with all there is.
    pub beside: bool,
    /// `How::cpus` and `How::at`.
    pub cpus: usize,
    pub at: u64,
    /// 1: it is given up (`stop::asked`).
    pub stop: &'a AtomicI32,
}

/// How the conversion of one picture went.
pub struct Done {
    pub exit: i32,
    /// The line about it: saved, or why it isn't.
    pub said: String,
    pub saved: Option<export::Saved>,
    /// The load's warning.
    pub warning: Option<String>,
    /// It failed for want of memory: with more it may go.
    pub memory: bool,
    /// The files that it is saved as: one, or one for each page.
    pub files: usize,
    /// The pages the file has, where only the first is saved.
    pub pages: u32,
    /// What went wrong, and at what, where the engine says that.
    pub why: Option<(Error, Doing)>,
}

impl Done {
    pub fn failed(exit: i32, said: String) -> Done {
        Done { exit, said, saved: None, warning: None, memory: false, files: 1, pages: 1, why: None }
    }

    pub fn error(e: &Error, doing: Doing, name: &str) -> Done {
        let f = failure(e, doing, name);
        Done { memory: short(e), why: Some((e.clone(), doing)), ..Done::failed(f.exit, f.said) }
    }
}

/// Whether more memory would help.
fn short(e: &Error) -> bool {
    matches!(e.kind, ErrorKind::TooBig | ErrorKind::Memory)
}

/// Why no picture can be converted like this, whatever it is: the exit code and
/// the words.
pub fn refused(c: &Convert) -> Option<(i32, String)> {
    let Some(fmt) = formats::save(c.format).filter(|f| extra::ready(f.key)) else {
        return Some((EXIT_NOT_YET, words::not_yet_format(formats::save(c.format).map_or(c.format, |f| f.name()))));
    };
    request(c, fmt, 1, None).no_such_thing().map(|said| (EXIT_USAGE, words::usage(&said)))
}

/// Convert one picture. `budget`: the memory and the threads to open it with, a
/// share of the PC's for one of many at once (`batch`); the export runs on as
/// many threads. What the export takes for free memory is `c.testing.ram`, else
/// all that is free. `opened`: the picture, if it is open already. `progress`:
/// told how far it is.
pub fn convert(
    c: &Convert,
    budget: Budget,
    opened: Option<Store>,
    who: Who,
    progress: Option<Arc<Progress>>,
    trace: &mut Trace,
) -> Done {
    let input = PathBuf::from(&c.input);
    let output = PathBuf::from(&c.output);
    trace.set("in", json::path(&input));
    trace.set("out", json::path(&output));
    trace.set("fmt", json::str(c.format));
    if c.testing.no_overlap {
        trace.set("overlap", json::str("off"));
    }

    // 1. What can't be, before anything is opened.
    if let Some((exit, said)) = refused(c) {
        return Done::failed(exit, said);
    }
    let fmt = formats::save(c.format).expect("`refused` looked it up");
    let (many, stop, join) = match &who {
        Who::Alone { stop, join } => (None, *stop, Some(*join)),
        Who::OneOfMany(many) => (Some(many), many.stop, None),
    };
    let (beside, cpus, at) = many.map_or((false, 0, 0), |m| (m.beside, m.cpus, m.at));
    let mut req = Request { progress, ..request(c, fmt, budget.workers, many) };
    trace.set("threads", req.threads.to_string());
    if asked(stop) {
        return Done::failed(EXIT_CANCELLED, words::CANCELLED_SAVE.into());
    }

    // 2. Open.
    let t0 = Instant::now();
    // (A page is looked for from the first on, which may take long. For Ctrl+C see below.)
    let (early, late) = if c.page.is_some_and(|page| page > 0) { (join, None) } else { (None, join) };
    if let Some(join) = early {
        join();
    }
    let open = |at| stopping(stop, || Store::open_to_save(&input, budget, How { cpus, at, ..opening(c) }));
    let store = match opened.map_or_else(|| open(at), Ok).and_then(|store| anew(c, store, &input, budget, &mut req)) {
        Ok(s) => Arc::new(s),
        Err(e) => {
            trace.set_ms("open_ms", ms(t0, Instant::now()));
            if asked(stop) {
                return Done::failed(EXIT_CANCELLED, words::CANCELLED_SAVE.into());
            }
            return Done::error(&e, Doing::Open, &name_of(&input));
        }
    };
    let t_open = Instant::now();
    trace.set_ms("open_ms", ms(t0, t_open));
    let mut h = store.header().clone();
    trace.set("how", json::str(&h.how));
    let read_name = name_of(&h.path);
    // One that takes a while can be stopped by Ctrl+C also when what it says goes
    // elsewhere. (Joining the console takes 0.4 ms.)
    let several = h.moves || h.pages > 1 || h.more_pages;
    if let Some(join) = late.filter(|_| several || h.width as u64 * h.height as u64 >= 4_000_000) {
        join();
    }
    // (It would go through the disk, for want of memory that others have.)
    let too_big = |store: &Store| beside && store.on_disk();
    if too_big(&store) {
        return Done::error(&Error::memory(""), Doing::Read, &read_name);
    }

    // 3. Load and save.
    let t_load = Instant::now();
    let frames = if c.page.is_none() { anim::moving(&store, fmt.key, &output, budget) } else { Ok(None) };
    let (mut store, warned) = (Some(store), Mutex::new(None));
    // (Pages and frames may be of several sizes.)
    let of_each = |h: &Header| {
        let mut req = req.clone();
        fitted(c, h, &mut req);
        within(c.limits, h, &req)?;
        Ok(req)
    };
    let mut result = match (frames, store.as_ref().expect("put there just now")) {
        (Err(refusal), _) => Err(refusal),
        (Ok(Some(mut frames)), store) => anim::export_many(anim::Source::Frames(store, &mut *frames), &of_each, &output, stop),
        // (`anew` is for one picture that is drawn.)
        (Ok(None), one) if c.page.is_none() && pages::takes(fmt.key) && one.count_pages_until(Duration::MAX, stop).pages > 1 => {
            // (The file may be the one that is written: nobody may have it open.)
            store = None;
            let written = |_: usize, page: &Store, _: Option<Lost>| {
                let mut warned = warned.lock().unwrap_or_else(|p| p.into_inner());
                *warned = warned.take().or_else(|| page.status().warning());
            };
            let files = [pages::Pages { path: input.clone(), how: opening(c), one: false }];
            let list = pages::List { files: &files, budget, written: &written, refused: &|_, _| () };
            anim::export_many(anim::Source::Pages(list), &of_each, &output, stop)
        }
        (Ok(None), store) => export::save(store, &req, &output, stop),
    };
    if matches!(&result, Err(Refusal::Load(e)) if e.reason == messages::CHANGED_MEANWHILE) && store.is_some() {
        // (Its file was replaced after it was opened: what is there now, once. A page
        // is looked for again.)
        req.box_ = c.box_; // (`anew` made it one in what it opened.)
        let again = match open(Default::default()).and_then(|store| anew(c, store, &input, budget, &mut req)) {
            Ok(s) => Arc::new(s),
            Err(e) => return Done::error(&e, Doing::Open, &read_name),
        };
        h = again.header().clone();
        trace.set("how", json::str(&h.how));
        if too_big(&again) {
            return Done::error(&Error::memory(""), Doing::Read, &read_name);
        }
        result = export::save(&again, &req, &output, stop);
        store = Some(again);
    }
    let status = store.as_ref().map(|store| store.status());
    if let Some(s) = status.and_then(|s| s.load_seconds()) {
        trace.set_ms("load_ms", s * 1000.0);
    }
    if let Some(at) = status.and_then(|s| s.first_band_at()) {
        trace.set_ms("first_band_ms", ms(t0, at));
    }

    match result {
        Ok(mut saved) => {
            let p = &saved.phases;
            for (key, v) in [
                ("wait_ms", p.wait_ms),
                ("count_ms", p.count_ms),
                ("resample_ms", p.resample_ms),
                ("colour_ms", p.colour_ms),
                ("encode_ms", p.encode_ms),
                ("replace_ms", p.replace_ms),
            ] {
                if let Some(v) = v {
                    trace.set_ms(key, v);
                }
            }
            if let Some(at) = p.count_start {
                // From the load's start, as load_ms: under load_ms, the
                // counting began before the load ended (§6).
                trace.set_ms("count_start_ms", ms(t_load, at));
            }
            if req.overlap {
                let how = if p.followed {
                    "followed"
                } else if p.redone {
                    "redone"
                } else {
                    "waited"
                };
                trace.set("overlap", json::str(how));
            }
            trace.set("save_s", json::float(Some(saved.seconds)));
            trace.set("bytes", saved.bytes.to_string());
            trace.set("from_ram", saved.from_ram.to_string());
            let road = match p.road {
                Road::Memory => "memory",
                Road::Scratch => "scratch",
                Road::Parts => "parts",
                Road::AsItIs => "as it is",
                Road::Rich => "rich",
            };
            trace.set("road", json::str(road));
            if p.reads > 0 {
                trace.set("reads", p.reads.to_string());
            }
            trace.set("pieces", json::opt_str(p.pieces.as_deref()));
            trace.set("resampler", json::opt_str(saved.resampler));
            let said = words::saved(
                &name_of(&saved.path),
                saved.width,
                saved.height,
                saved.bytes,
                // (From the opening on. `saved.seconds` begins when the picture is
                // in memory, and that is when a save that follows its load is done.)
                t0.elapsed().as_secs_f64(),
                &saved.colour,
            );
            let said = if saved.pictures > 1 { said + &words::with_several(saved.pictures, h.moves) } else { said };
            // (A picture that is read as it is written has no load to warn.)
            let first = c.page.is_none() && saved.pictures == 1;
            let count = store.as_ref().filter(|_| first).map(|store| store.count_pages(Duration::from_secs(1))).filter(|count| count.pages > 1);
            // (Its one page is all that can be read: there may have been more.)
            if first && h.kind == Kind::Tiff && count.is_none() && pages::places(&input).1 {
                saved.lost.push(Lost::Pages(1));
            }
            let of_film = words::one_of_film(&h);
            let one_of = || if first && h.moves { Some(of_film.into()) } else { count.map(words::one_page_of) };
            let warned = warned.into_inner().unwrap_or_else(|p| p.into_inner());
            let warning = warned.or_else(|| status.and_then(|s| s.warning())).or(h.note).or_else(one_of);
            Done { saved: Some(saved), warning, pages: count.map_or(1, |count| count.pages), ..Done::failed(EXIT_DONE, said) }
        }
        Err(refusal) => refusal_of(refusal, &read_name, &output),
    }
}

/// Why the picture `name` isn't saved as `out`.
pub fn refusal_of(refusal: Refusal, name: &str, out: &Path) -> Done {
    match refusal {
        Refusal::Load(e) => Done::error(&e, Doing::Read, name),
        Refusal::Words(e) => {
            let said = words::couldnt_save(&name_of(out), &plain_words(&e, Doing::Save));
            Done { memory: short(&e), why: Some((e, Doing::Save)), ..Done::failed(EXIT_FAILED, said) }
        }
        Refusal::NotYet(n) => Done::failed(EXIT_NOT_YET, not_yet_words(&n)),
        Refusal::Cancelled => Done::failed(EXIT_CANCELLED, words::CANCELLED_SAVE.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ask::{Subsampling, Testing};
    use dfv_engine::fit::{Mode, Want};

    fn asked_of(input: &Path, output: &Path) -> Convert {
        Convert {
            input: input.into(),
            output: output.into(),
            format: "png",
            quality: None,
            own_quality: false,
            lossless: false,
            subsampling: Subsampling::S444,
            size: None,
            fit: None,
            box_: None,
            angle: 0.0,
            ppi: None,
            linear: false,
            colour: Colour::Auto,
            tag: true,
            eight_bits: false,
            page: None,
            raw_preview: false,
            remove: Remove::default(),
            limits: None,
            trace: false,
            testing: Testing::default(),
        }
    }

    /// The picture is the one that its size and its crop, asked for in numbers, give.
    #[test]
    fn a_fit_is_a_size() {
        static STOP: AtomicI32 = AtomicI32::new(0);
        let folder = std::env::temp_dir().join(format!("dfv_jobs_fit_{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let (photo, drawing, out) = (folder.join("a.ppm"), folder.join("a.svg"), folder.join("out.png"));
        let pixels = (0..301u32 * 200 * 3).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8);
        std::fs::write(&photo, b"P6\n301 200\n255\n".iter().copied().chain(pixels).collect::<Vec<_>>()).unwrap();
        std::fs::write(&drawing, r##"<svg xmlns="http://www.w3.org/2000/svg" width="30" height="20"><circle cx="11" cy="10" r="9" fill="#08f"/></svg>"##).unwrap();
        let made = |c: Convert| {
            let who = Who::Alone { stop: &STOP, join: &|| () };
            let done = convert(&c, Budget::now(), None, who, None, &mut Trace::begin());
            assert_eq!(done.exit, EXIT_DONE, "{}", done.said);
            let saved = done.saved.unwrap();
            ((saved.width, saved.height), std::fs::read(&out).unwrap())
        };
        let want = |w, h, mode, enlarge| Some(Want { width: Some(w), height: Some(h), mode, enlarge });
        let crop = Some([100.0, 80.0, 120.0, 60.0]);
        for (input, box_, angle, fit, same_box, same_size) in [
            (&photo, None, 0.0, want(100, 100, Mode::Inside, false), None, Some((100, 66))),
            (&photo, None, 0.0, want(900, 900, Mode::Inside, false), None, None),
            (&photo, None, 0.0, want(50, 50, Mode::Cover, false), Some([150.5, 100.0, 200.0, 200.0]), Some((50, 50))),
            (&photo, None, 0.0, want(200, 200, Mode::Cover, false), Some([150.0, 100.0, 200.0, 200.0]), None),
            (&photo, None, 0.0, want(50, 60, Mode::Stretch, false), None, Some((50, 60))),
            (&photo, crop, 0.0, want(60, 60, Mode::Inside, false), crop, Some((60, 30))),
            (&photo, crop, 0.0, want(30, 30, Mode::Cover, false), Some([100.0, 80.0, 60.0, 60.0]), Some((30, 30))),
            (&photo, crop, 20.0, want(30, 30, Mode::Cover, false), Some([100.0, 80.0, 60.0, 60.0]), Some((30, 30))),
            // A drawing is drawn at that size.
            (&drawing, None, 0.0, want(300, 300, Mode::Inside, true), None, Some((300, 200))),
            (&drawing, None, 0.0, want(300, 300, Mode::Cover, true), Some([15.0, 10.0, 20.0, 20.0]), Some((300, 300))),
        ] {
            let fitted = made(Convert { box_, angle, fit, ..asked_of(input, &out) });
            let same = made(Convert { box_: same_box, angle, size: same_size, ..asked_of(input, &out) });
            assert_eq!(fitted.0, same.0, "{fit:?} of {box_:?}");
            assert!(fitted.1 == same.1, "{fit:?} of {box_:?}: other pixels");
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
