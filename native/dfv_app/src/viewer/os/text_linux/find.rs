//! Which fonts there are: fontconfig's answer for "sans-serif", with the list
//! of those that have the letters it hasn't. The library is loaded when it is
//! wanted, never linked. Without it the usual folders are looked through.
//!
//! Asking takes 5 to 30 ms, reading its settings most of it, so a thread asks
//! (`start`) and the window doesn't wait (`found`).

use std::ffi::{c_char, c_int, c_void, CStr};
use std::fs::File;
use std::os::unix::fs::OpenOptionsExt;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use dfv_engine::sys;
use harfrust::font::NormalizedCoord;
use swash::scale::ScaleContext;
use swash::{FontRef, Setting};

use super::emoji::Strike;

/// How long a font waits for the answer; after that it is a guess (`guess`)
/// until the next one is made. The tests have the answer.
const PATIENCE: Duration = if cfg!(test) { Duration::from_secs(60) } else { Duration::from_millis(5) };

/// So many fonts are kept at most, and so many are tried for the first.
const MOST: usize = 256;
const TRIED: usize = 32;

/// How much of the window's font is asked for at once, and how big a font may be.
const AHEAD: usize = 1 << 20;
const BIGGEST: u64 = 512 << 20;

// -- One font ---------------------------------------------------------------------

/// A font file, mapped.
struct Bytes {
    ptr: *const u8,
    len: usize,
}

// SAFETY: memory that is only read.
unsafe impl Send for Bytes {}
// SAFETY: as above.
unsafe impl Sync for Bytes {}

impl AsRef<[u8]> for Bytes {
    fn as_ref(&self) -> &[u8] {
        self.all()
    }
}

impl Bytes {
    fn open(file: &Path, ahead: usize) -> Option<Bytes> {
        // (A pipe with a font's name isn't waited for.)
        let fh = File::options().read(true).custom_flags(libc::O_NONBLOCK).open(file).ok()?;
        let len = fh.metadata().ok().filter(|m| m.is_file() && m.len() <= BIGGEST)?.len() as usize;
        sys::map_ahead(&fh, len, ahead).map(|ptr| Bytes { ptr, len })
    }

    fn all(&self) -> &[u8] {
        // SAFETY: the mapping, which lives as long as we do. The end of a file
        // cut short reads as zeros (`sys::map`).
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
}

impl Drop for Bytes {
    fn drop(&mut self) {
        // SAFETY: our own mapping, which nothing uses any more.
        unsafe { sys::unmap(self.ptr, self.len) };
    }
}

/// An open font.
pub struct Face {
    bytes: Arc<Bytes>,
    offset: u32,
    key: swash::CacheKey,
    /// Where a variable font stands: the regular one.
    pub coords: Vec<i16>,
    /// The same font for HarfBuzz's rules, and its units to the em.
    pub rules: harfrust::Font,
    pub em: f32,
    /// Its coloured pictures (emoji), if it has some.
    pub strike: Option<Strike>,
}

impl Face {
    pub fn font(&self) -> FontRef<'_> {
        FontRef { data: self.bytes.all(), offset: self.offset, key: self.key }
    }

    /// Whether it can be the window's: it has the plain letters and digits,
    /// those looked at are of a letter's size, and a space is a space (in a
    /// game's copy of Noto Sans CJK it is 65 ems wide).
    fn fit(&self) -> bool {
        let font = self.font();
        let map = font.charmap();
        let plain = || ('A'..='Z').chain('a'..='z').chain('0'..='9');
        let em = font.metrics(&self.coords).units_per_em;
        if !(16..=16384).contains(&em) || plain().any(|c| map.map(c) == 0) {
            return false;
        }
        let mut scale = ScaleContext::with_max_entries(1);
        let mut scaler = scale.builder(font).size(100.0).normalized_coords(&self.coords).build();
        let wide = font.glyph_metrics(&self.coords).scale(100.0);
        if !(10.0..100.0).contains(&wide.advance_width(map.map(' '))) {
            return false;
        }
        "Hn0e".chars().all(|c| {
            let id = map.map(c);
            let size = scaler.scale_outline(id).map(|o| o.bounds()).map(|b| (b.width(), b.height()));
            size.is_some_and(|(w, h)| (10.0..150.0).contains(&w) && (25.0..120.0).contains(&h))
                && (20.0..180.0).contains(&wide.advance_width(id))
        })
    }
}

/// A font that is there, opened when it is wanted.
#[derive(Default)]
pub struct Slot {
    file: PathBuf,
    /// Its place in the file and, from 1, the kind of a variable font (0: none).
    index: u16,
    instance: u16,
    /// `wght=400,wdth=100`, as fontconfig says it.
    vars: String,
    pub hint: bool,
    letters: Option<Letters>,
    face: OnceLock<Option<Face>>,
    fit: OnceLock<bool>,
    /// It made swash panic: left out from then on.
    bad: AtomicBool,
}

impl Slot {
    pub fn at(file: PathBuf) -> Slot {
        Slot { file, hint: true, ..Slot::default() }
    }

    /// Whether it may have `c`: only opening it says it for certain.
    pub fn may_have(&self, c: char) -> bool {
        self.letters.as_ref().is_none_or(|l| l.has(c))
    }

    pub fn leave_out(&self) {
        self.bad.store(true, Ordering::Relaxed);
    }

    /// Whether its file was cut short while we read it: the rest is zeros now.
    pub fn is_cut(&self) -> bool {
        !self.bad.load(Ordering::Relaxed) && self.face.get().and_then(|f| f.as_ref()).is_some_and(|f| sys::broken(f.bytes.ptr))
    }

    pub fn face(&self) -> Option<&Face> {
        self.open(0)
    }

    #[cfg(test)]
    pub fn is_open(&self) -> bool {
        self.face.get().is_some()
    }

    fn open(&self, ahead: usize) -> Option<&Face> {
        if self.bad.load(Ordering::Relaxed) {
            return None;
        }
        self.face.get_or_init(|| self.read(ahead)).as_ref()
    }

    fn read(&self, ahead: usize) -> Option<Face> {
        let bytes = Arc::new(Bytes::open(&self.file, ahead)?);
        catch_unwind(AssertUnwindSafe(|| {
            let font = FontRef::from_index(bytes.all(), self.index as usize)?;
            if !is_whole(font.data, font.offset as usize) {
                return None;
            }
            let mut coords: Vec<i16> = Vec::new();
            if let Some(kind) = (self.instance as usize).checked_sub(1).and_then(|n| font.instances().nth(n)) {
                coords.extend(kind.normalized_coords());
            } else if font.variations().len() > 0 {
                let regular = [Setting::from(("wght", 400.0)), Setting::from(("wdth", 100.0))];
                coords.extend(font.variations().normalized_coords(regular.into_iter().chain(settings(&self.vars))));
            }
            let file: Arc<dyn AsRef<[u8]> + Send + Sync> = bytes.clone();
            let rules = harfrust::Font::new(harfrust::font::Blob::from(file), self.index as u32)?;
            let rules = rules.instance_builder().normalized_coords(coords.iter().map(|c| NormalizedCoord::from_bits(*c))).build();
            let em = font.metrics(&[]).units_per_em.max(1) as f32;
            Some(Face { offset: font.offset, key: font.key, strike: Strike::of(&font), bytes: bytes.clone(), coords, rules, em })
        }))
        .ok()?
    }
}

/// Whether all tables of the font at `head` lie in its file: one cut short is
/// left alone. (Their sums aren't asked for: Google's own Roboto states a wrong
/// one, and nothing here takes long over a wrong number in a table.)
fn is_whole(data: &[u8], head: usize) -> bool {
    let number = |at: usize| data.get(at..at + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize);
    let Some(count) = number(head + 4).map(|n| n >> 16) else { return false };
    (0..count).map(|i| head + 12 + 16 * i).all(|at| {
        let end = number(at + 8).zip(number(at + 12)).map(|(from, len)| from + len);
        end.is_some_and(|end| end <= data.len())
    })
}

/// `wght=400,wdth=100` as swash wants it.
fn settings(vars: &str) -> impl Iterator<Item = Setting<f32>> + '_ {
    vars.split(',').filter_map(|one| {
        let (tag, value) = one.split_once('=')?;
        let value: f32 = value.trim().parse().ok()?;
        (tag.trim().len() == 4 && value.is_finite()).then(|| (tag.trim(), value).into())
    })
}

/// The fonts, in the order in which they are asked for a letter.
#[derive(Default)]
pub struct Found {
    pub slots: Vec<Slot>,
}

impl Found {
    pub fn new(mut slots: Vec<Slot>) -> Found {
        slots.truncate(MOST);
        Found { slots }
    }

    /// The window's font: the first that is fit for it.
    pub fn first(&self) -> Option<usize> {
        self.slots.iter().take(TRIED).position(|s| {
            let fit = |face: &Face| catch_unwind(AssertUnwindSafe(|| face.fit())).unwrap_or(false);
            s.open(AHEAD).is_some_and(|face| *s.fit.get_or_init(|| fit(face)))
        })
    }
}

// -- Asking -----------------------------------------------------------------------

struct Answer {
    asked: bool,
    found: Option<Arc<Found>>,
    /// Somebody didn't wait for it, and has a guess.
    guessed: bool,
}

static ANSWER: Mutex<Answer> = Mutex::new(Answer { asked: false, found: None, guessed: false });
static CAME: Condvar = Condvar::new();

/// What to do when the answer comes after a guess was given out (`warm`).
pub static LATE: OnceLock<fn()> = OnceLock::new();

/// Have a thread ask, if none has yet.
pub fn start() {
    let mut a = ANSWER.lock().unwrap_or_else(PoisonError::into_inner);
    if std::mem::replace(&mut a.asked, true) {
        return;
    }
    drop(a);
    let ask = || {
        let found = catch_unwind(ask).unwrap_or_default();
        let mut a = ANSWER.lock().unwrap_or_else(PoisonError::into_inner);
        a.found = Some(Arc::new(found));
        let guessed = a.guessed;
        drop(a);
        CAME.notify_all();
        if let Some(late) = LATE.get().filter(|_| guessed) {
            late();
        }
    };
    if std::thread::Builder::new().name("fonts".into()).spawn(ask).is_err() {
        ask();
    }
}

/// The fonts, or a guess if the answer isn't there soon.
pub fn found() -> Arc<Found> {
    found_within(PATIENCE)
}

pub fn found_within(patience: Duration) -> Arc<Found> {
    start();
    let a = ANSWER.lock().unwrap_or_else(PoisonError::into_inner);
    let (mut a, _) = CAME.wait_timeout_while(a, patience, |a| a.found.is_none()).unwrap_or_else(PoisonError::into_inner);
    let found = a.found.clone();
    a.guessed |= found.is_none();
    drop(a);
    static GUESS: OnceLock<Arc<Found>> = OnceLock::new();
    found.unwrap_or_else(|| GUESS.get_or_init(|| Arc::new(guess())).clone())
}

/// Whether an answer is there and isn't `old`.
pub fn is_newer(old: &Arc<Found>) -> bool {
    let a = ANSWER.lock().unwrap_or_else(PoisonError::into_inner);
    a.found.as_ref().is_some_and(|new| !Arc::ptr_eq(new, old))
}

fn ask() -> Found {
    let found = Found::new(fontconfig(c"libfontconfig.so.1").unwrap_or_default());
    // Opened here, so that the window needn't.
    if found.first().is_some() {
        return found;
    }
    let mut walked = walk(&folders());
    walked.extend(found.slots);
    let found = Found::new(walked);
    found.first();
    found
}

// -- fontconfig -------------------------------------------------------------------

/// The letters of a font, by fontconfig's list, which stays.
struct Letters {
    list: *const c_void,
    has: unsafe extern "C" fn(*const c_void, u32) -> c_int,
}

// SAFETY: fontconfig's lists don't change, and its library stays loaded.
unsafe impl Send for Letters {}
// SAFETY: as above.
unsafe impl Sync for Letters {}

impl Letters {
    fn has(&self, c: char) -> bool {
        // SAFETY: a list of our own (`FcCharSetCopy`), never given back.
        unsafe { (self.has)(self.list, c as u32) != 0 }
    }
}

#[repr(C)]
struct FontSet {
    n: c_int,
    room: c_int,
    fonts: *const *mut c_void,
}

/// The functions wanted of the library, by its header (fontconfig 2.x).
macro_rules! library {
    ($($field:ident $name:literal ($($arg:ty),*) $(-> $ret:ty)?;)*) => {
        struct Library { $($field: unsafe extern "C" fn($($arg),*) $(-> $ret)?),* }

        impl Library {
            fn load(name: &CStr) -> Option<Library> {
                // SAFETY: the system's own library by its name; it stays loaded.
                let lib = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
                if lib.is_null() {
                    return None;
                }
                Some(Library { $($field: {
                    // SAFETY: the library just loaded.
                    let f = unsafe { libc::dlsym(lib, concat!($name, "\0").as_ptr().cast()) };
                    if f.is_null() {
                        return None;
                    }
                    // SAFETY: the function of that name has this shape.
                    unsafe { std::mem::transmute::<*mut c_void, unsafe extern "C" fn($($arg),*) $(-> $ret)?>(f) }
                }),* })
            }
        }
    };
}

library! {
    load_config "FcInitLoadConfigAndFonts" () -> *mut c_void;
    new_pattern "FcPatternCreate" () -> *mut c_void;
    drop_pattern "FcPatternDestroy" (*mut c_void);
    add_string "FcPatternAddString" (*mut c_void, *const c_char, *const c_char) -> c_int;
    add_number "FcPatternAddDouble" (*mut c_void, *const c_char, f64) -> c_int;
    substitute "FcConfigSubstitute" (*mut c_void, *mut c_void, c_int) -> c_int;
    defaults "FcDefaultSubstitute" (*mut c_void);
    best "FcFontMatch" (*mut c_void, *mut c_void, *mut c_int) -> *mut c_void;
    sorted "FcFontSort" (*mut c_void, *mut c_void, c_int, *mut *mut c_void, *mut c_int) -> *mut FontSet;
    drop_set "FcFontSetDestroy" (*mut FontSet);
    prepare "FcFontRenderPrepare" (*mut c_void, *mut c_void, *mut c_void) -> *mut c_void;
    get_string "FcPatternGetString" (*mut c_void, *const c_char, c_int, *mut *const c_char) -> c_int;
    get_whole "FcPatternGetInteger" (*mut c_void, *const c_char, c_int, *mut c_int) -> c_int;
    get_flag "FcPatternGetBool" (*mut c_void, *const c_char, c_int, *mut c_int) -> c_int;
    get_letters "FcPatternGetCharSet" (*mut c_void, *const c_char, c_int, *mut *mut c_void) -> c_int;
    keep_letters "FcCharSetCopy" (*mut c_void) -> *mut c_void;
    has_letter "FcCharSetHasChar" (*const c_void, u32) -> c_int;
}

/// What fontconfig answers to "sans-serif", the best first; None without it.
fn fontconfig(name: &CStr) -> Option<Vec<Slot>> {
    let fc = Library::load(name)?;
    let mut slots: Vec<Slot> = Vec::new();
    // SAFETY: the library's functions as its manual says: settings of our own,
    // which stay (the lists of letters may lie in them), patterns and a set
    // given back once, and never a null pointer passed on.
    unsafe {
        let config = (fc.load_config)();
        let want = (fc.new_pattern)();
        if config.is_null() || want.is_null() {
            return None;
        }
        (fc.add_string)(want, c"family".as_ptr(), c"sans-serif".as_ptr());
        (fc.add_number)(want, c"pixelsize".as_ptr(), 12.0);
        (fc.substitute)(config, want, 0);
        (fc.defaults)(want);
        let mut how = 0;
        let best = (fc.best)(config, want, &mut how);
        if !best.is_null() {
            slots.extend(fc.slot(best));
            (fc.drop_pattern)(best);
        }
        let set = (fc.sorted)(config, want, 1, std::ptr::null_mut(), &mut how);
        if !set.is_null() {
            for i in 0..((*set).n.max(0) as usize).min(MOST) {
                let full = (fc.prepare)(config, want, *(*set).fonts.add(i));
                if full.is_null() {
                    continue;
                }
                let slot = fc.slot(full);
                (fc.drop_pattern)(full);
                let known = |s: &Slot| slots.iter().any(|o| (&o.file, o.index) == (&s.file, s.index));
                slots.extend(slot.filter(|s| !known(s)));
            }
            (fc.drop_set)(set);
        }
        (fc.drop_pattern)(want);
    }
    Some(slots)
}

impl Library {
    /// The font a pattern of the answer names.
    ///
    /// # Safety
    /// `font` is a live pattern.
    unsafe fn slot(&self, font: *mut c_void) -> Option<Slot> {
        use std::os::unix::ffi::OsStrExt;
        // SAFETY: a live pattern, names that end in a zero, and room for one
        // value; a string is the pattern's own and copied at once.
        unsafe {
            let string = |name: &CStr| {
                let mut s = std::ptr::null();
                let got = (self.get_string)(font, name.as_ptr(), 0, &mut s) == 0 && !s.is_null();
                got.then(|| CStr::from_ptr(s))
            };
            let whole = |name: &CStr, or: c_int| {
                let mut v = or;
                if (self.get_whole)(font, name.as_ptr(), 0, &mut v) == 0 { v } else { or }
            };
            let file = PathBuf::from(std::ffi::OsStr::from_bytes(string(c"file")?.to_bytes()));
            let place = whole(c"index", 0) as u32;
            let mut hinting = 1;
            (self.get_flag)(font, c"hinting".as_ptr(), 0, &mut hinting);
            let mut list = std::ptr::null_mut();
            let listed = (self.get_letters)(font, c"charset".as_ptr(), 0, &mut list) == 0 && !list.is_null();
            let list = if listed { (self.keep_letters)(list) } else { list };
            Some(Slot {
                file,
                index: place as u16,
                // 0x7fff is the variable font itself, not one of its kinds.
                instance: Some((place >> 16) as u16).filter(|i| *i != 0x7fff).unwrap_or(0),
                vars: string(c"fontvariations").and_then(|s| s.to_str().ok()).unwrap_or("").to_string(),
                // None, slight, medium, full: more than slight isn't to be had
                // of swash, which moves letters up and down only.
                hint: hinting != 0 && whole(c"hintstyle", 1) != 0,
                letters: (!list.is_null()).then_some(Letters { list, has: self.has_letter }),
                ..Slot::default()
            })
        }
    }
}

// -- Without it -------------------------------------------------------------------

/// The names of fonts for a window, the best first, then those with the
/// letters they haven't.
const KNOWN: [&str; 24] = [
    "DejaVuSans",
    "NotoSans-Regular",
    "NotoSans[wght]",
    "NotoSans[wdth,wght]",
    "Cantarell-VF",
    "Cantarell-Regular",
    "AdwaitaSans-Regular",
    "Ubuntu-R",
    "Ubuntu[wdth,wght]",
    "UbuntuSans[wdth,wght]",
    "LiberationSans-Regular",
    "OpenSans-Regular",
    "Roboto-Regular",
    "Arimo-Regular",
    "FreeSans",
    "Arial",
    "NotoSansCJK-Regular",
    "NotoSansCJK-VF",
    "DroidSansFallbackFull",
    "wqy-microhei",
    "wqy-zenhei",
    "NotoColorEmoji",
    "NotoSansSymbols-Regular",
    "NotoSansSymbols2-Regular",
];

/// The folders the first of them are in, on Debian and Ubuntu, Fedora, Arch, openSUSE and Alpine.
const USUAL: [&str; 14] = [
    "truetype/dejavu/DejaVuSans",
    "dejavu-sans-fonts/DejaVuSans",
    "TTF/DejaVuSans",
    "dejavu/DejaVuSans",
    "truetype/DejaVuSans",
    "truetype/noto/NotoSans-Regular",
    "google-noto-vf/NotoSans[wght]",
    "google-noto/NotoSans-Regular",
    "noto/NotoSans-Regular",
    "truetype/NotoSans-Regular",
    "truetype/ubuntu/Ubuntu[wdth,wght]",
    "truetype/ubuntu/Ubuntu-R",
    "truetype/liberation/LiberationSans-Regular",
    "liberation-sans-fonts/LiberationSans-Regular",
];

/// A font that is where fonts usually are, without looking around.
fn guess() -> Found {
    let slots = USUAL.iter().map(|name| Path::new("/usr/share/fonts").join(format!("{name}.ttf")));
    let slot = slots.filter(|f| f.is_file()).map(Slot::at).find(|s| s.open(AHEAD).is_some());
    Found::new(slot.into_iter().collect())
}

/// Where fonts lie: the system's folders, then the user's.
fn folders() -> Vec<PathBuf> {
    let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    let mut all: Vec<PathBuf> = Vec::new();
    let mut add = |p: PathBuf| {
        if p.is_absolute() && !all.contains(&p) {
            all.push(p);
        }
    };
    add("/usr/share/fonts".into());
    for dir in var("XDG_DATA_DIRS").unwrap_or("/usr/local/share".into()).split(':') {
        add(Path::new(dir).join("fonts"));
    }
    add("/usr/local/share/fonts".into());
    add("/run/current-system/sw/share/X11/fonts".into());
    add("/run/host/fonts".into());
    let home = var("HOME").map(PathBuf::from);
    if let Some(dir) = var("XDG_DATA_HOME").map(PathBuf::from).or_else(|| Some(home.as_ref()?.join(".local/share"))) {
        add(dir.join("fonts"));
    }
    if let Some(home) = home {
        add(home.join(".fonts"));
    }
    all
}

/// The fonts in `folders`, the best names first.
fn walk(folders: &[PathBuf]) -> Vec<Slot> {
    const DEEP: usize = 6;
    let mut left = 20_000; // Files and folders looked at.
    let mut files: Vec<(usize, PathBuf)> = Vec::new();
    let mut todo: Vec<(usize, PathBuf)> = folders.iter().rev().map(|f| (0, f.clone())).collect();
    while let Some((deep, dir)) = todo.pop() {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            left -= 1;
            if left == 0 {
                todo.clear();
                break;
            }
            let path = entry.path();
            // Its own kind, so that no chain of links leads round in circles.
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                if deep < DEEP {
                    todo.push((deep + 1, path));
                }
            } else if let Some(rank) = rank(&path) {
                files.push((rank, path));
            }
        }
    }
    files.sort();
    files.dedup();
    files.truncate(MOST);
    files.into_iter().map(|(_, file)| Slot::at(file)).collect()
}

/// How good a font's name is, the best 0; None if it's no font file.
fn rank(file: &Path) -> Option<usize> {
    let ext = file.extension()?.to_str()?.to_ascii_lowercase();
    if !["ttf", "otf", "ttc", "otc"].contains(&ext.as_str()) {
        return None;
    }
    let name = file.file_stem()?.to_string_lossy();
    if let Some(i) = KNOWN.iter().position(|k| *k == name) {
        return Some(i);
    }
    let low = name.to_ascii_lowercase();
    let odd = ["bold", "italic", "oblique", "light", "thin", "black", "medium", "condensed", "mono", "serif", "math"];
    let n = KNOWN.len();
    Some(if odd.iter().any(|o| low.contains(o)) {
        n + 2
    } else if low.starts_with("notosans") {
        n
    } else {
        n + 1
    })
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn by_walking(folders: &[PathBuf]) -> Found {
        Found::new(walk(folders))
    }

    /// Fontconfig's answer once more, for a test that wants its own.
    pub fn asked_anew() -> Found {
        super::ask()
    }

    pub fn guessed() -> Found {
        guess()
    }

    pub fn folders_now() -> Vec<PathBuf> {
        folders()
    }

    impl Slot {
        pub fn name(&self) -> String {
            self.file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
        }

        pub fn file(&self) -> &Path {
            &self.file
        }

        /// Not a bold one, or slanted, or the like, by its name.
        pub fn plain(&self) -> bool {
            rank(&self.file).is_some_and(|r| r < KNOWN.len() + 2)
        }
    }

    #[test]
    fn without_the_library() {
        assert!(fontconfig(c"libdfv-no-such.so.1").is_none());
        // One that is there and isn't it.
        assert!(fontconfig(c"libc.so.6").is_none());
    }

    #[test]
    fn names_in_order() {
        let of = |n: &str| rank(Path::new(n));
        assert_eq!(of("/x/DejaVuSans.ttf"), Some(0));
        assert_eq!(of("/x/readme.txt"), None);
        assert_eq!(of("/x/DejaVuSans"), None);
        let order = ["NotoSans-Regular.ttf", "NotoSansCJK-Regular.ttc", "NotoSansArabic-Regular.TTF", "Zed.otf", "DejaVuSans-Bold.ttf"];
        assert!(order.windows(2).all(|w| of(w[0]) < of(w[1])));
    }

    #[test]
    fn settings_of_a_variable_font() {
        let all: Vec<f32> = settings("wght=400, wdth=87.5,bad,xx=3,slnt=nan,opsz=").map(|s| s.value).collect();
        assert_eq!(all, [400.0, 87.5]);
    }

    #[test]
    fn a_walk_ends() {
        let dir = std::env::temp_dir().join(format!("dfv_walk_{}", std::process::id()));
        std::fs::create_dir_all(dir.join("a/b/c/d/e/f/g/h")).unwrap();
        for f in ["a/One.ttf", "a/b/c/Two.otf", "a/b/c/d/e/f/g/h/Deep.ttf", "a/no.txt", "DejaVuSans.ttf"] {
            std::fs::write(dir.join(f), b"").unwrap();
        }
        std::os::unix::fs::symlink(&dir, dir.join("a/round")).unwrap();
        let pipe = std::ffi::CString::new(dir.join("Pipe.ttf").into_os_string().into_encoded_bytes()).unwrap();
        // SAFETY: a name that ends in a zero.
        assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
        let names: Vec<String> = walk(&[dir.clone(), dir.join("not there")]).iter().map(Slot::name).collect();
        assert_eq!(names, ["DejaVuSans.ttf", "Pipe.ttf", "One.ttf", "Two.otf"]);
        assert_eq!(by_walking(&[dir.clone()]).first(), None);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
