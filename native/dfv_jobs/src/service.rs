//! One picture for the server, the C library and the Explorer's thumbnails
//! (ENGINE_DESIGN 7): looked at first, to know what it takes, then made.

use std::io::ErrorKind as ErrorKindIo;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicI32;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use dfv_engine::colour::profile_name;
use dfv_engine::export::extra::ready;
use dfv_engine::export::geometry::{box_extent, is_level, OUTSIDE};
use dfv_engine::export::formats::{check_size, save, SaveFormat};
use dfv_engine::export::target::part_path;
use dfv_engine::export::{self, NotYet, Refusal};
use dfv_engine::kinds::{self, KINDS};
use dfv_engine::named::{self, Named};
use dfv_engine::paths::long_path;
use dfv_engine::rich::More;
use dfv_engine::sniff::{extension, own_extension, RAW_EXTS};
use dfv_engine::work::stopping;
use dfv_engine::{identify, messages, plain_words, zeros, Budget, Doing, Error, ErrorKind, Header, How, Kind, Look, Store};

use crate::ask::{Colour, Convert, Testing};
use crate::convert::{self, OneOfMany, Who, TOO_MANY};
use crate::exit::EXIT_CANCELLED;
use crate::gate::Share;
use crate::info::{json_line, pages};
use crate::json::{self, Obj};
use crate::needs::{needs, Facts, Needs};
use crate::options::{cant_save, Ask, Format, Route};
use crate::stop::asked;
use crate::trace::Trace;
use crate::words::{self, grouped};

/// Why there is no picture: the codes of ENGINE_DESIGN 3.4.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Code {
    BadRequest,
    Unauthorized,
    Forbidden,
    NoSuchAddress,
    BadMethod,
    TooSlow,
    LengthRequired,
    TooLarge,
    Unsupported,
    Damaged,
    TooManyPixels,
    NoSuchPage,
    HeadersTooLarge,
    Crashed,
    NotAvailable,
    Busy,
    Timeout,
    NoMemory,
}

impl Code {
    pub const ALL: [Code; 18] = [
        Code::BadRequest,
        Code::Unauthorized,
        Code::Forbidden,
        Code::NoSuchAddress,
        Code::BadMethod,
        Code::TooSlow,
        Code::LengthRequired,
        Code::TooLarge,
        Code::Unsupported,
        Code::Damaged,
        Code::TooManyPixels,
        Code::NoSuchPage,
        Code::HeadersTooLarge,
        Code::Crashed,
        Code::NotAvailable,
        Code::Busy,
        Code::Timeout,
        Code::NoMemory,
    ];

    fn row(self) -> (u16, &'static str) {
        match self {
            Code::BadRequest => (400, "bad_request"),
            Code::Unauthorized => (401, "unauthorized"),
            Code::Forbidden => (403, "forbidden"),
            Code::NoSuchAddress => (404, "no_such_address"),
            Code::BadMethod => (405, "bad_method"),
            Code::TooSlow => (408, "too_slow"),
            Code::LengthRequired => (411, "length_required"),
            Code::TooLarge => (413, "too_large"),
            Code::Unsupported => (415, "unsupported"),
            Code::Damaged => (422, "damaged"),
            Code::TooManyPixels => (422, "too_many_pixels"),
            Code::NoSuchPage => (422, "no_such_page"),
            Code::HeadersTooLarge => (431, "headers_too_large"),
            Code::Crashed => (500, "crashed"),
            Code::NotAvailable => (501, "not_available"),
            Code::Busy => (503, "busy"),
            Code::Timeout => (504, "timeout"),
            Code::NoMemory => (507, "no_memory"),
        }
    }

    /// HTTP's status; what the C library returns, too.
    pub fn status(self) -> u16 {
        self.row().0
    }

    /// Its name for programs: never changes.
    pub fn name(self) -> &'static str {
        self.row().1
    }

    /// The one of that name.
    pub fn named(name: &str) -> Option<Code> {
        Code::ALL.into_iter().find(|code| code.name() == name)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fault {
    pub code: Code,
    /// For people.
    pub message: String,
}

impl Fault {
    pub fn new(code: Code, message: impl Into<String>) -> Fault {
        Fault { code, message: message.into() }
    }
}

/// What is refused, whatever there is of memory and time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Of the picture in the file.
    pub pixels: u64,
    /// Of the one that is made.
    pub out_pixels: u64,
}

/// What a picture is given of the machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Grant {
    /// Bytes.
    pub memory: u64,
    pub threads: usize,
    /// Others are made beside it: if this is too little, it is to be tried again with all
    /// there is (`OneOfMany::beside`).
    pub beside: bool,
}

/// A picture that has been looked at, but whose pixels haven't been read.
pub struct Looked {
    input: PathBuf,
    ask: Ask,
    limits: Limits,
    /// What there is to be done, as far as `needs` goes by it.
    about: Convert,
    facts: Facts,
    /// The size in the file, if it is read smaller and isn't open yet.
    full: Option<(u32, u32)>,
    /// The picture, and what it was opened for; None: it has to be decoded to be opened.
    opened: Option<(Store, Budget)>,
    /// What it goes by in place of a name that says nothing.
    _named: Option<Named>,
}

/// What was made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Made {
    pub width: u32,
    pub height: u32,
    pub mime: &'static str,
    pub pages: u32,
    /// What was lost, or is to be known of it.
    pub note: Option<String>,
}

/// The pixels of one: upright, sRGB, its rows one after the other.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pixels {
    pub width: u32,
    pub height: u32,
    /// Red, green, blue and opacity, 8 bits each. The colours aren't multiplied by the
    /// opacity.
    pub rgba: Vec<u8>,
    /// What was lost, or is to be known of it.
    pub note: Option<String>,
}

/// Of `Route::Info`'s answer.
const JSON: &str = "application/json";

/// What a look at a picture takes at most, and telling what it is.
const A_LOOK: u64 = 16 << 20;

/// What any picture is given at least. (A TIFF packed with LZMA takes 9 MB, however small it is.)
const LEAST: u64 = 16 << 20;

/// The memory that is asked for to have `bytes` of it: the engine takes 6/10 of what is free.
fn seen(bytes: u64) -> u64 {
    bytes / 6 * 10 + (1 << 20)
}

/// The file `input`, looked at for `ask`: nothing of it is decoded. `budget`: the memory
/// and the threads that there may be for it once it is made, not what looking takes.
pub fn look(input: &Path, ask: &Ask, limits: &Limits, budget: Budget) -> Result<Looked, Fault> {
    caught(|| {
        let named = named(input, ask.ext.as_deref());
        let how = match ask.route {
            Route::Info => How { held: true, facts: true, ..How::default() },
            _ => opening(ask, input),
        };
        let found = Store::look_how(input, budget, how).map_err(|e| fault(&e, Doing::Open, input))?;
        let (facts, full, opened) = match found {
            Look::Opened(store) => (Facts::of(&store), None, Some((*store, budget))),
            Look::Decodes(d) => {
                // (Nobody knows whether it can be seen through: then there is to be memory for that.
                // No JPEG can.)
                let mut facts = Facts::before(&d);
                if !matches!(identify(&long_path(input)), Ok(Some(Kind::Jpeg))) {
                    facts.more.get_or_insert(More { alpha: true, bits: 8, brightened: false, measured: Some(false) });
                }
                (facts, d.full, None)
            }
        };
        let mut looked = Looked { input: input.into(), ask: ask.clone(), limits: *limits, about: ask.convert(input, jpeg()), facts, full, opened, _named: named };
        if ask.route == Route::Info {
            return Ok(looked);
        }
        let header = looked.opened.as_ref().map(|(store, _)| store.header());
        // (Of one that has to be decoded no more is known than its size.)
        let about = match header {
            Some(h) => h.clone(),
            None => {
                let kind = identify(&long_path(input)).ok().flatten().unwrap_or(Kind::Pillow);
                let mut h = Header::new(input, kind);
                (h.width, h.height, h.full) = (looked.facts.width, looked.facts.height, looked.full);
                h.alpha = looked.facts.more.is_some_and(|m| m.alpha);
                h
            }
        };
        let (mut c, size) = looked.todo(&about)?;
        if about.drawn && c.box_.is_none() {
            (looked.facts.width, looked.facts.height) = size;
        }
        let part = c.box_.map_or((looked.facts.width, looked.facts.height), |[_, _, w, h]| (w as u32, h as u32));
        (c.size, c.fit) = (Some(size).filter(|size| *size != part), None);
        looked.about = c;
        Ok(looked)
    })
}

/// Whether a file's name says what it is.
fn says(ext: &str) -> bool {
    KINDS.iter().any(|k| k.exts.contains(&ext))
}

/// What the file `input` is to go by, if its own name doesn't say what it is: `ext`, the ending
/// that was given for it (without its dot); or what its contents say, of a camera RAW.
/// (A camera's file under another picture's name is what it is, too, unless it is a TIFF
/// underneath: as a TIFF that opens in its own way.)
/// (By the file's own name: what it goes by for another call now ends with that one.)
fn named(input: &Path, ext: Option<&str>) -> Option<Named> {
    let own = own_extension(input);
    let given = ext.filter(|_| !says(&own)).and_then(|ext| KINDS.iter().flat_map(|k| k.exts).find(|e| e[1..] == *ext)).copied();
    if RAW_EXTS.contains(&given.unwrap_or(&own)) {
        return given.map(|ext| named::name(input, ext));
    }
    let file = long_path(input);
    let found = if given.is_some() || says(&own) { named::by_mark(&file) } else { named::by_content(&file) };
    found.or(given).map(|ext| named::name(input, ext))
}

/// How the picture `input` is opened for `ask`. Of a RAW a thumbnail is made of the
/// camera's own JPEG, if that is large enough.
fn opening(ask: &Ask, input: &Path) -> How {
    let how = convert::opening(&ask.convert(input, jpeg()));
    match ask.route {
        Route::Thumbnail => How { enough: ask.want.filter(|_| ask.crop.is_none()), ..how },
        _ => how,
    }
}

fn jpeg() -> &'static SaveFormat {
    save("jpeg").expect("JPEG is always there")
}

/// What `ask` has the picture of `h` saved as.
fn format_for(ask: &Ask, h: &Header) -> Result<&'static SaveFormat, Fault> {
    let key = match ask.format {
        Format::Key(key) => key,
        Format::Auto if h.alpha => "png",
        Format::Auto => "jpeg",
        // (Those that Imaginary writes. Nobody who asks it for a small picture of a PDF or
        // of an icon is served with another of those.)
        Format::Same => match h.kind {
            Kind::Png | Kind::Apng => "png",
            Kind::Webp => "webp",
            Kind::Gif => "gif",
            Kind::Tiff => "tiff",
            Kind::Avif => "avif",
            Kind::Heif if ready("heic") => "heic",
            _ => "jpeg",
        },
    };
    save(key).filter(|f| ready(f.key)).ok_or_else(|| cant_save(key))
}

/// What `Format::Same` can come to.
const SAME: [&str; 7] = ["png", "webp", "gif", "tiff", "avif", "heic", "jpeg"];

/// Whether what `ask` asks for can be of the type `mime`.
pub fn may_be(ask: &Ask, mime_: &str) -> bool {
    match ask.format {
        _ if ask.route == Route::Info => mime_ == JSON,
        Format::Key(key) => mime(key) == mime_,
        Format::Auto => ["png", "jpeg"].iter().any(|key| mime(key) == mime_),
        Format::Same => SAME.iter().any(|key| mime(key) == mime_),
    }
}

/// What a format is called on the web.
fn mime(key: &str) -> &'static str {
    KINDS.iter().find(|k| k.saves.contains(&key)).map_or("application/octet-stream", |k| k.mime)
}

impl Looked {
    /// What making it takes, on a machine of `cores` cores, with `others` at work or
    /// waiting: beside others it has one thread.
    pub fn needs(&self, cores: usize, others: usize) -> Needs {
        let (cores, left) = if others > 0 { (1, others.saturating_add(1)) } else { (cores.max(1), 1) };
        if self.ask.route == Route::Info {
            // (Told from the header, unless it has to be decoded for that.)
            let decoded = if self.opened.is_none() { self.facts.decoder + u64::from(self.facts.width) * u64::from(self.facts.height) * 3 } else { 0 };
            let memory = A_LOOK + decoded;
            return Needs { share: Share { memory, sees: seen(memory), cores: 1 }, threads: if decoded > 0 { cores } else { 1 }, saved_on: 1 };
        }
        let Needs { share, threads, saved_on } = needs(&self.about, &self.facts, cores, left, others > 0);
        let share = Share { memory: share.memory.max(LEAST), sees: share.sees.max(seen(LEAST)), ..share };
        Needs { share, threads, saved_on }
    }

    /// What is to be done with the picture of `h`, and the size that it comes to; or why
    /// that is refused.
    fn todo(&self, h: &Header) -> Result<(Convert, (u32, u32)), Fault> {
        let format = format_for(&self.ask, h)?;
        let c = Convert { limits: Some(self.limits), ..self.ask.convert(&self.input, format) };
        let mut req = convert::request(&c, format, 1, None);
        convert::fitted(&c, h, &mut req);
        let refused = |r| self.refusal(r);
        convert::within(c.limits, h, &req).map_err(refused)?;
        self.inside(h)?;
        let size = convert::size_of(h, &req);
        check_size(format, size.0.into(), size.1.into(), Some(c.lossless)).map_err(|e| fault(&e, Doing::Save, &self.input))?;
        Ok((c, size))
    }

    /// A crop that reaches beyond the picture of `h` would come out as another part of it, or
    /// pulled out of its shape. (By half a pixel it may: it is brought to whole ones. One that
    /// is turned has corners outside as a rule, and is filled up there: of that some part has
    /// to be inside.)
    fn inside(&self, h: &Header) -> Result<(), Fault> {
        let Some([x, y, w, h_]) = self.ask.crop else { return Ok(()) };
        let (half_w, half_h) = box_extent(w, h_, self.ask.angle);
        let good = |from: f64, side: f64, half: f64, all: u32| {
            let (all, middle) = (f64::from(all), from + side / 2.0);
            if is_level(self.ask.angle) { from >= -0.5 && from + side <= all + 0.5 } else { middle + half > 0.0 && middle - half < all }
        };
        if good(x, w, half_w, h.width) && good(y, h_, half_h, h.height) {
            return Ok(());
        }
        let (all_w, all_h) = (grouped(h.width.into(), 0), grouped(h.height.into(), 0));
        Err(Fault::new(Code::BadRequest, format!("The crop reaches beyond the picture, which has {all_w} x {all_h} pixels.")))
    }

    fn refusal(&self, refusal: Refusal) -> Fault {
        match refusal {
            Refusal::Load(e) => fault(&e, Doing::Read, &self.input),
            Refusal::Words(e) => fault(&e, Doing::Save, &self.input),
            Refusal::NotYet(NotYet::Format(name)) => Fault::new(Code::NotAvailable, format!("Pictures can't be saved as {name} here.")),
            Refusal::Cancelled => given_up(),
        }
    }

    /// The picture, open for the threads and the memory of `grant`.
    fn open(&mut self, grant: Grant, stop: &AtomicI32) -> Result<(Store, Budget), Fault> {
        let threads = grant.threads.max(1);
        let budget = Budget { ram: grant.memory, workers: threads };
        // (A thread more than it has now does no harm. What was to go through the disk may not
        // have to.)
        let opened = self.opened.take().filter(|(store, had)| {
            (had.workers == threads || (had.workers, threads) == (2, 1)) && (had.ram >= grant.memory || !store.on_disk())
        });
        if let Some((store, _)) = opened {
            return Ok((store, budget));
        }
        let how = How { cpus: if grant.beside { threads } else { 0 }, ..opening(&self.ask, &self.input) };
        let store = stopping(stop, || Store::open_to_save(&self.input, budget, how));
        let store = store.map_err(|e| if asked(stop) { given_up() } else { fault(&e, Doing::Open, &self.input) })?;
        Ok((store, budget))
    }

    /// `c`, done with what was granted.
    fn with(&self, c: Convert, grant: Grant) -> Convert {
        Convert { testing: Testing { ram: Some(grant.memory), workers: Some(grant.threads.max(1)), ..Testing::default() }, ..c }
    }
}

/// The picture that was asked for, as the file `out`. `stop`: 1 when it is given up. What
/// `Route::Info` asks for is the JSON.
pub fn make(mut looked: Looked, out: &Path, grant: Grant, stop: &AtomicI32) -> Result<Made, Fault> {
    caught(|| {
        if looked.ask.route == Route::Info {
            let (json, h) = told(&looked.input)?;
            std::fs::write(out, json).map_err(|e| Fault::new(if e.kind() == ErrorKindIo::StorageFull { Code::NoMemory } else { Code::Crashed }, format!("The answer couldn't be written ({}).", e.kind())))?;
            return Ok(Made { width: h.width, height: h.height, mime: JSON, pages: h.pages, note: None });
        }
        let (store, budget) = looked.open(grant, stop)?;
        let (c, _) = looked.todo(store.header())?;
        let c = looked.with(Convert { output: out.into(), ..c }, grant);
        let pages = store.count_pages_until(Duration::from_millis(200), stop).pages;
        let who = match grant.beside {
            true => Who::OneOfMany(OneOfMany { part: out.into(), folder_tried: true, beside: true, cpus: budget.workers, at: 0, stop }),
            false => Who::Alone { stop, join: &|| () },
        };
        let done = convert::convert(&c, budget, Some(store), who, None, &mut Trace::unread());
        export::give_back();
        let Some(saved) = done.saved else {
            return Err(match done.why {
                _ if asked(stop) => given_up(),
                Some((e, doing)) => fault(&e, doing, &looked.input),
                None if done.exit == EXIT_CANCELLED => given_up(),
                None => Fault::new(Code::Crashed, done.said),
            });
        };
        let note = note(done.warning, saved.lost.iter().map(|l| l.words()));
        Ok(Made { width: saved.width, height: saved.height, mime: mime(c.format), pages, note })
    })
}

fn note(warning: Option<String>, lost: impl Iterator<Item = String>) -> Option<String> {
    let warning = warning.map(|w| w.trim_end_matches(words::ANOTHER_PAGE).to_string());
    let all: Vec<String> = warning.into_iter().chain(lost).map(|words| for_programs(&words)).collect();
    Some(all.join(" ")).filter(|n| !n.is_empty())
}

/// The pixels of the picture that was asked for, in place of a file: of its first page or
/// the one asked for, whatever its format was to be.
pub fn pixels(mut looked: Looked, grant: Grant, stop: &AtomicI32) -> Result<Pixels, Fault> {
    caught(|| {
        let ask = &mut looked.ask;
        (ask.format, ask.quality, ask.lossless, ask.subsampling, ask.ppi) = (Format::Key("pam"), None, false, None, None);
        (ask.colour, ask.eight_bits, ask.page) = (Colour::Srgb, true, ask.page.or(Some(0)));
        ask.remove.all = true;
        let (store, budget) = looked.open(grant, stop)?;
        let (c, _) = looked.todo(store.header())?;
        let c = looked.with(c, grant);
        let format = save(c.format).expect("`todo` looked it up");
        // (A name that nothing has: no file is made.)
        let (nowhere, file) = (part_path(&long_path(&looked.input)), Arc::new(Mutex::new(Vec::new())));
        let mut req = convert::request(&c, format, budget.workers, None);
        (req.part, req.folder_tried, req.in_memory) = (Some(nowhere.clone()), true, Some(Arc::clone(&file)));
        req.all_or_none = grant.beside;
        let store = stopping(stop, || convert::anew(&c, store, &looked.input, budget, &mut req)).map_err(|e| fault(&e, Doing::Open, &looked.input))?;
        let store = Arc::new(store);
        let saved = export::save(&store, &req, &nowhere, stop);
        export::give_back();
        let saved = saved.map_err(|refusal| if asked(stop) { given_up() } else { looked.refusal(refusal) })?;
        let file = std::mem::take(&mut *file.lock().unwrap_or_else(PoisonError::into_inner));
        let rgba = of_pam(file, saved.width, saved.height)?;
        let warning = store.status().warning().or_else(|| store.header().note.clone());
        Ok(Pixels { width: saved.width, height: saved.height, rgba, note: note(warning, saved.lost.iter().map(|l| l.words())) })
    })
}

/// The pixels of a PAM of ours, 8 bits a sample, with their opacity.
fn of_pam(mut file: Vec<u8>, w: u32, h: u32) -> Result<Vec<u8>, Fault> {
    const END: &[u8] = b"ENDHDR\n";
    let wrong = || Fault::new(Code::Crashed, "The pixels aren't as they should be.");
    let start = file.windows(END.len()).position(|w| w == END).ok_or_else(wrong)? + END.len();
    let pixels = w as usize * h as usize;
    match file.len() - start {
        n if n == pixels * 4 => {
            file.drain(..start);
            Ok(file)
        }
        n if n == pixels * 3 => {
            let mut rgba = zeros::<u8>(pixels * 4).map_err(|e| fault(&e, Doing::Save, Path::new("")))?;
            for (to, from) in rgba.chunks_exact_mut(4).zip(file[start..].chunks_exact(3)) {
                to.copy_from_slice(&[from[0], from[1], from[2], 255]);
            }
            Ok(rgba)
        }
        _ => Err(wrong()),
    }
}

/// `info`'s JSON of the file `input`, without its path. `ext`: as `Ask` has it.
pub fn info(input: &Path, ext: Option<&str>) -> Result<String, Fault> {
    caught(|| {
        let _named = named(input, ext);
        told(input).map(|(json, _)| json)
    })
}

fn told(input: &Path) -> Result<(String, Header), Fault> {
    let mut h = Store::facts(input).map_err(|e| fault(&e, Doing::Open, input))?;
    let (count, sizes) = pages(&h);
    let mut o = Obj::new();
    o.put("type", json::str("picture"));
    let line = json_line(o, &h, (count, &sizes), &profile_name(h.icc.as_deref()));
    // (The command line's object, which ends before them, doesn't have these.)
    let line = format!("{},\"alpha\":{},\"moves\":{}}}", line.strip_suffix('}').unwrap_or(&line), h.alpha, h.moves);
    h.pages = count.pages;
    Ok((line, h))
}

impl Grant {
    /// All there is of this machine, for who has one picture to make.
    pub fn all() -> Grant {
        let Budget { ram, workers } = Budget::now();
        Grant { memory: ram, threads: workers, beside: false }
    }
}

/// `work`, whose panic is a fault of it: the program goes on.
fn caught<T>(work: impl FnOnce() -> Result<T, Fault>) -> Result<T, Fault> {
    catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|_| Err(Fault::new(Code::Crashed, "Something in this program went wrong with this picture.")))
}

fn given_up() -> Fault {
    Fault::new(Code::Timeout, "It was given up before it was done.")
}

/// The words of several lines on one.
fn one_line(words: &str) -> String {
    words.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// What the engine's error comes to for the picture `input`.
fn fault(e: &Error, doing: Doing, input: &Path) -> Fault {
    if too_long(&e.reason) {
        return Fault::new(Code::TooManyPixels, TOO_LONG);
    }
    let code = code(e, doing, input);
    let mut words = for_programs(&plain_words(e, doing));
    if matches!(code, Code::Unsupported | Code::Damaged) && !says(&extension(input)) {
        // (What only a name tells: the kinds without a mark, and a camera's TIFF that doesn't say
        // that it is one.)
        match identify(&long_path(input)) {
            Ok(None) => words += " A few kinds are told by their name alone (WBMP, IM and old PICT files, some camera RAW files): if this is one, give its name as well (name=...).",
            Ok(Some(Kind::Tiff)) => words += " If it is a camera RAW file, give its name as well (name=...): without one it is taken for a TIFF.",
            _ => {}
        }
    }
    Fault::new(code, words)
}

/// The engine's words are for who has the viewer in front of them. Here there is none, and the
/// readers' own words, which name libraries that aren't there either, help nobody.
fn for_programs(words: &str) -> String {
    let words = words.split(messages::READERS_SAID).next().unwrap_or_default();
    let words = words.split("\n(What the reader said: ").next().unwrap_or_default();
    // (What can be spared is what it was given: later it is no more.)
    let words = words.replace(" can be spared right now", " may be used for it");
    one_line(&words.replace("this viewer", "this engine").replace("Deep Field Viewer", "the Deep Field engine"))
}

const TOO_LONG: &str = "This picture is too wide or too high: no side may have more than 2,147,483,647 pixels here.";

/// Whether `dfv_core` was given a side that it can't count: "PNG: 2147483768 is too big".
fn too_long(words: &str) -> bool {
    let number = words.strip_suffix(" is too big").and_then(|words| words.rsplit(": ").next());
    number.and_then(|n| n.parse::<u64>().ok()).is_some_and(|n| n > i32::MAX as u64)
}

/// How the words of the PNG writer begin (`dfv_core`) for a picture that is too large for one.
const PNG_LIMITS: [&str; 2] = ["This picture is too wide to be saved as a PNG", "A PNG must be between 1 and "];

fn code(e: &Error, doing: Doing, input: &Path) -> Code {
    let says = |words: &str| e.reason.starts_with(words);
    // (HTTP's 507 is a full disk, too.)
    let full = || plain_words(e, doing) == messages::DISK_FULL;
    match (e.kind, doing) {
        // (They are more than any machine is given for.)
        (ErrorKind::TooBig, _) if says("This SVG drawing") || says(messages::PDF_TOO_MUCH) => Code::Unsupported,
        (ErrorKind::Memory | ErrorKind::TooBig, _) => Code::NoMemory,
        // (A small file may say that it is huge.)
        _ if says(messages::NO_ROOM_TO_UNPACK) => Code::NoMemory,
        (ErrorKind::Cancelled, _) => Code::Timeout,
        (ErrorKind::Value, Doing::Save) if says(messages::NOTHING_TO_SAVE) || says(OUTSIDE) => Code::BadRequest,
        // (The format's own limits, and `Limits`.)
        (ErrorKind::Value, Doing::Save) if e.reason.contains(" can't hold more than ") || e.reason.ends_with(TOO_MANY) => Code::TooManyPixels,
        (ErrorKind::Value, Doing::Save) if PNG_LIMITS.iter().any(|words| says(words)) => Code::TooManyPixels,
        (_, Doing::Save) => if full() { Code::NoMemory } else { Code::Crashed },
        (ErrorKind::FileNotFound | ErrorKind::Permission, _) => Code::BadRequest,
        (ErrorKind::Value, _) if says(messages::FOLDER) => Code::BadRequest,
        (ErrorKind::Value, _) if says("This file has no page ") => Code::NoSuchPage,
        (ErrorKind::Os, _) => Code::Crashed,
        (ErrorKind::Unreadable, _) if unsupported(e, input) => Code::Unsupported,
        _ => Code::Damaged,
    }
}

/// Whether a file that can't be read is of a kind, or a variety of one, that nobody reads
/// here. (Else it is taken for damaged.)
fn unsupported(e: &Error, input: &Path) -> bool {
    let varieties = [messages::VARIETY_CANT_DECODE, messages::PDF_LOCKED, messages::PDF_SEALED];
    if varieties.iter().any(|words| e.reason.starts_with(words)) || e.reason.contains(messages::DROPPED_WORDS) {
        return true;
    }
    match identify(&long_path(input)) {
        Ok(None | Some(Kind::RawMaybe)) => true,
        Ok(Some(kind)) => !kinds::of(kind).is_some_and(|k| k.ready()),
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::options::parse;
    use dfv_engine::export::formats::memory_error;

    #[test]
    fn a_panic_is_a_fault() {
        let fault = caught::<()>(|| panic!("(as this test wants it)")).unwrap_err();
        assert_eq!(fault.code, Code::Crashed);
        assert!(!fault.message.contains("test"), "{}", fault.message);
    }

    #[test]
    fn no_viewer_is_spoken_of() {
        let words = [
            format!("{}{}  Pillow: cannot identify image file", messages::NOT_A_PICTURE, messages::READERS_SAID),
            messages::dropped_kind("Photoshop", "indexed Photoshop"),
            messages::unreadable_kind(Some("PCX")),
            messages::raw_is_preview(false),
            messages::PICT_LEFT_OUT.into(),
            messages::EPS_PREVIEW.into(),
            plain_words(&Error::value("odd"), Doing::Open),
        ];
        for words in words {
            let said = for_programs(&words);
            assert!(said.contains("engine") && !["iewer", "Pillow", "readers said", "\n"].iter().any(|w| said.contains(w)), "{said}");
        }
        assert_eq!(for_programs(messages::DAMAGED_PART), messages::DAMAGED_PART);
        assert!(!for_programs(&messages::damaged_said("bad table")).contains("bad table"));
        let avif = save("avif").unwrap();
        let little = for_programs(&memory_error(avif, 6960, 4640, false, 9.75e8, 14 << 26).reason);
        assert!(little.contains(" MB may be used for it") && !little.contains("right now"), "{little}");
    }

    /// (Found with a changed fax file, 2027-01-02: it was "crashed".)
    #[test]
    fn what_a_file_says_of_its_size_is_no_fault_of_ours() {
        let full = Error { kind: ErrorKind::Os, ..Error::value(messages::no_room_to_unpack(10 << 40)) };
        for doing in [Doing::Read, Doing::Save] {
            assert_eq!(code(&full, doing, Path::new("a.tif")), Code::NoMemory);
        }
        for (words, long) in [("PNG: 2147483768 is too big", true), ("resize: source: 4294967295 is too big", true), ("PNG: 7 is too big", false), ("PNG slab: the slab is too big", false)] {
            let fault = fault(&Error::value(words), Doing::Save, Path::new("a.tif"));
            assert_eq!(fault.code, if long { Code::TooManyPixels } else { Code::Crashed }, "{words}");
        }
        // (That there is no folder for it is for who runs this.)
        let nowhere = Error { kind: ErrorKind::Os, ..Error::value(messages::NO_PLACE_TO_UNPACK) };
        assert_eq!(code(&nowhere, Doing::Read, Path::new("a.tif")), Code::Crashed);
    }

    #[test]
    fn types_that_were_asked_for() {
        let (small, whole) = (|query| parse(Route::Thumbnail, query).unwrap(), |query| parse(Route::Convert, query).unwrap());
        let same = Ask { format: Format::Same, ..Ask::new(Route::Convert) };
        let all = ["image/jpeg", "image/png", "image/webp", "image/tiff", "image/gif", "image/svg+xml", "application/pdf", JSON, ""];
        for (ask, good) in [
            (small("width=9"), &all[..2]),
            (small("width=9&format=jpeg"), &all[..1]),
            (whole("format=pdf"), &all[6..7]),
            (Ask::new(Route::Info), &all[7..8]),
            (same, &all[..5]),
        ] {
            let taken: Vec<_> = all.iter().filter(|mime| may_be(&ask, mime)).collect();
            assert_eq!(taken, good.iter().collect::<Vec<_>>(), "{ask:?}");
        }
        for key in SAME {
            assert_ne!(mime(key), "application/octet-stream", "{key}");
        }
    }

    #[test]
    fn codes_by_their_names() {
        for (n, code) in Code::ALL.into_iter().enumerate() {
            assert_eq!(Code::named(code.name()), Some(code), "{code:?}");
            assert!((400..600).contains(&code.status()), "{code:?}");
            assert!(Code::ALL[..n].iter().all(|other| *other != code && other.status() <= code.status()), "{code:?}");
        }
        assert_eq!(Code::named("teapot"), None);
    }
}
