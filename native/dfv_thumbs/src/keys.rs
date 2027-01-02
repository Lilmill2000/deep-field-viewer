//! Who makes the Explorer's small pictures of a type of file: DFV's entries in the
//! registry, how they are made and how each is given back (docs/EXPLORER_THUMBNAILS.md).
//! The program does that (`thumbnails missing|all|off`, its file `cmd_thumbnails.rs`, which
//! takes this one in); the DLL only asks here who made a type's pictures before.
//!
//! - A type belongs to the class under `.ext\ShellEx\{e357fccd-...}`, if nobody stands
//!   before it. Who does is never worked out from the keys: Windows is asked (`World::ask`).
//! - Before anything is written it is put down what was there: a record under
//!   `Software\DeepFieldViewer.Thumbnails`. So giving back works after any interruption.
//! - A value that somebody else has changed since is theirs, and stays.
//! - Every change begins with giving back all: what was there before is then asked of the
//!   registry as it is without us, and no order of switching leaves anything behind.
//! - An entry of ours without a record is damage (somebody deleted the records): it goes, too.
//! - A key that Windows lets nobody write to holds up no other.
//!
//! Nothing here is linked at start-up: advapi32.dll and shlwapi.dll are loaded on first use.

use std::ffi::c_void;
use std::path::Path;
use std::sync::OnceLock;

use windows::core::{PCSTR, PCWSTR};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};

/// The class in dfv_thumbs.dll. Never another one: it stands in people's registries.
pub const CLASS: &str = "{409607BC-907D-4FB2-89CB-37ADFFFEF8F7}";
/// `IThumbnailProvider`: under this name in `ShellEx` stands who makes the pictures,
const MAKER: &str = "{e357fccd-a995-4576-b01f-234630154e96}";
/// and under this one a maker of Windows XP's kind (`IExtractImage`).
const OLD_MAKER: &str = "{BB2E617C-0920-11d1-9A0B-00C04FC2D6C1}";
/// Windows' own: "Photo Thumbnail Provider".
pub const WINDOWS: &str = "{C7657C4A-9F68-40fa-A4DF-96BC08EB3551}";

/// Where the records are, one for each key that was written to. (Not in
/// `Software\DeepFieldViewer`: the uninstallers of 1.1.0 and 2.0.0 delete that, also where
/// they have been installed over this one.)
const OURS: &str = r"Software\DeepFieldViewer.Thumbnails";
const CLASSES: &str = r"Software\Classes";
/// What a 32-bit program sees for `CLSID`. It can't load our DLL: there our class stands
/// for Windows' own, or its "Open" dialog would show no photo.
const CLASSES_32: &str = r"Software\Classes\Wow6432Node\CLSID";

// ------------------------------------------------------------------ the registry

/// The user's part of the registry, and everybody's.
pub const USER: usize = 0x8000_0001_u32 as i32 as isize as usize;
pub const MACHINE: usize = 0x8000_0002_u32 as i32 as isize as usize;

const READ: u32 = 0x2_0019;
const READ_WRITE: u32 = 0x2_001F;
const DELETE: u32 = 0x1_0000;
const TEXT: u32 = 1;
const NUMBER: u32 = 4;

type Wide = PCWSTR;
type OpenKey = unsafe extern "system" fn(usize, Wide, u32, u32, *mut usize) -> u32;
type CreateKey = unsafe extern "system" fn(usize, Wide, u32, Wide, u32, u32, *const c_void, *mut usize, *mut u32) -> u32;
type CloseKey = unsafe extern "system" fn(usize) -> u32;
type QueryValue = unsafe extern "system" fn(usize, Wide, *const u32, *mut u32, *mut u8, *mut u32) -> u32;
type SetValue = unsafe extern "system" fn(usize, Wide, u32, u32, *const u8, u32) -> u32;
type DeleteValue = unsafe extern "system" fn(usize, Wide) -> u32;
type DeleteKey = unsafe extern "system" fn(usize, Wide) -> u32;
type EnumKey = unsafe extern "system" fn(usize, u32, *mut u16, *mut u32, *const u32, *mut u16, *mut u32, *mut c_void) -> u32;
type Count = *mut u32;
type KeyInfo = unsafe extern "system" fn(usize, *mut u16, Count, *const u32, Count, Count, Count, Count, Count, Count, Count, *mut c_void) -> u32;
type AssocString = unsafe extern "system" fn(u32, i32, Wide, Wide, *mut u16, *mut u32) -> i32;

struct Calls {
    open: OpenKey,
    create: CreateKey,
    close: CloseKey,
    query: QueryValue,
    set: SetValue,
    delete_value: DeleteValue,
    delete_key: DeleteKey,
    enum_key: EnumKey,
    info: KeyInfo,
}

/// A function of one of Windows' own DLLs.
pub fn proc(dll: &str, name: &'static std::ffi::CStr) -> Option<unsafe extern "system" fn() -> isize> {
    let dll = wide(dll);
    // SAFETY: names that end in a NUL; the DLL stays loaded for good.
    unsafe {
        let module = LoadLibraryExW(PCWSTR(dll.as_ptr()), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
        GetProcAddress(module, PCSTR(name.as_ptr().cast()))
    }
}

fn calls() -> Option<&'static Calls> {
    static CALLS: OnceLock<Option<Calls>> = OnceLock::new();
    macro_rules! of {
        ($name:literal, $form:ty) => {
            // SAFETY: the documented form of that function.
            unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, $form>(proc("advapi32.dll", $name)?) }
        };
    }
    fn load() -> Option<Calls> {
        Some(Calls {
            open: of!(c"RegOpenKeyExW", OpenKey),
            create: of!(c"RegCreateKeyExW", CreateKey),
            close: of!(c"RegCloseKey", CloseKey),
            query: of!(c"RegQueryValueExW", QueryValue),
            set: of!(c"RegSetValueExW", SetValue),
            delete_value: of!(c"RegDeleteValueW", DeleteValue),
            delete_key: of!(c"RegDeleteKeyW", DeleteKey),
            enum_key: of!(c"RegEnumKeyExW", EnumKey),
            info: of!(c"RegQueryInfoKeyW", KeyInfo),
        })
    }
    CALLS.get_or_init(load).as_ref()
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

/// A value as it lies there: its type and its bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Value {
    kind: u32,
    bytes: Vec<u8>,
}

impl Value {
    fn text(text: &str) -> Value {
        Value { kind: TEXT, bytes: wide(text).iter().flat_map(|u| u.to_le_bytes()).collect() }
    }

    fn number(n: u32) -> Value {
        Value { kind: NUMBER, bytes: n.to_le_bytes().to_vec() }
    }

    fn as_text(&self) -> String {
        let units: Vec<u16> = self.bytes.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).take_while(|u| *u != 0).collect();
        String::from_utf16_lossy(&units)
    }

    fn as_number(&self) -> Option<u32> {
        (self.kind == NUMBER).then(|| self.bytes.as_slice().try_into().ok().map(u32::from_le_bytes)).flatten()
    }

    fn is_ours(&self) -> bool {
        self.as_text().eq_ignore_ascii_case(CLASS)
    }
}

/// An open key.
struct Key(usize);

impl Drop for Key {
    fn drop(&mut self) {
        if let Some(c) = calls() {
            // SAFETY: opened by `Key`, and closed once.
            unsafe { (c.close)(self.0) };
        }
    }
}

/// Windows' number for what went wrong.
type Went<T> = Result<T, u32>;
const NOT_THERE: u32 = 2;
const DENIES: u32 = 5;
const NO_CALLS: u32 = 127;

/// For the tests: after so many writes none works any more, as when the PC goes off.
#[cfg(test)]
pub static WRITES_LEFT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(u32::MAX);

fn writes() -> Went<()> {
    #[cfg(test)]
    {
        use std::sync::atomic::Ordering::SeqCst;
        let left = WRITES_LEFT.load(SeqCst);
        if left != u32::MAX {
            WRITES_LEFT.store(left.saturating_sub(1), SeqCst);
            return if left == 0 { Err(1) } else { Ok(()) };
        }
    }
    Ok(())
}

/// For the tests: no key whose path has this in it can be written to.
#[cfg(test)]
pub static DENIED: std::sync::Mutex<Option<&str>> = std::sync::Mutex::new(None);

fn allowed(_path: &str) -> Went<()> {
    #[cfg(test)]
    if DENIED.lock().is_ok_and(|denied| denied.is_some_and(|part| _path.contains(part))) {
        return Err(DENIES);
    }
    Ok(())
}

fn went(error: u32) -> Went<()> {
    if error == 0 { Ok(()) } else { Err(error) }
}

impl Key {
    fn open(root: usize, path: &str, access: u32) -> Went<Key> {
        if access != READ {
            allowed(path)?;
        }
        let (c, path, mut key) = (calls().ok_or(NO_CALLS)?, wide(path), 0);
        // SAFETY: a name that ends in a NUL, and a place for the key; so for all below.
        went(unsafe { (c.open)(root, PCWSTR(path.as_ptr()), 0, access, &mut key) })?;
        Ok(Key(key))
    }

    fn create(root: usize, path: &str) -> Went<Key> {
        allowed(path)?;
        let (c, path, mut key) = (calls().ok_or(NO_CALLS)?, wide(path), 0);
        let none = std::ptr::null();
        writes()?;
        went(unsafe { (c.create)(root, PCWSTR(path.as_ptr()), 0, PCWSTR::null(), 0, READ_WRITE, none, &mut key, std::ptr::null_mut()) })?;
        Ok(Key(key))
    }

    /// None: there is no such value.
    fn get(&self, name: &str) -> Went<Option<Value>> {
        let (c, name) = (calls().ok_or(NO_CALLS)?, wide(name));
        let mut value = Value { kind: 0, bytes: vec![0; 256] };
        loop {
            let mut n = value.bytes.len() as u32;
            let error = unsafe { (c.query)(self.0, PCWSTR(name.as_ptr()), std::ptr::null(), &mut value.kind, value.bytes.as_mut_ptr(), &mut n) };
            value.bytes.resize(n as usize, 0);
            match error {
                0 => return Ok(Some(value)),
                NOT_THERE => return Ok(None),
                // (More than there was room for.)
                234 => {}
                _ => return Err(error),
            }
        }
    }

    fn set(&self, name: &str, value: &Value) -> Went<()> {
        let (c, name) = (calls().ok_or(NO_CALLS)?, wide(name));
        writes()?;
        went(unsafe { (c.set)(self.0, PCWSTR(name.as_ptr()), 0, value.kind, value.bytes.as_ptr(), value.bytes.len() as u32) })
    }

    fn unset(&self, name: &str) -> Went<()> {
        let (c, name) = (calls().ok_or(NO_CALLS)?, wide(name));
        writes()?;
        match unsafe { (c.delete_value)(self.0, PCWSTR(name.as_ptr())) } {
            NOT_THERE => Ok(()),
            error => went(error),
        }
    }

    /// Nothing in it, neither a key nor a value.
    fn is_empty(&self) -> bool {
        let Some(c) = calls() else { return false };
        let (mut keys, mut values, no) = (0u32, 0u32, std::ptr::null_mut());
        let error = unsafe { (c.info)(self.0, no, no.cast(), std::ptr::null(), &mut keys, no.cast(), no.cast(), &mut values, no.cast(), no.cast(), no.cast(), no.cast()) };
        error == 0 && keys == 0 && values == 0
    }

    /// The names of the keys in it.
    fn keys(&self) -> Vec<String> {
        let (Some(c), mut all) = (calls(), Vec::new()) else { return Vec::new() };
        loop {
            let (mut name, mut n) = ([0u16; 256], 256);
            let error = unsafe {
                (c.enum_key)(self.0, all.len() as u32, name.as_mut_ptr(), &mut n, std::ptr::null(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut())
            };
            if error != 0 {
                return all;
            }
            all.push(String::from_utf16_lossy(&name[..n as usize]));
        }
    }
}

/// Delete the key `path` if there is nothing in it. True: it is gone.
fn delete_if_empty(root: usize, path: &str) -> bool {
    match Key::open(root, path, READ) {
        Err(NOT_THERE) => true,
        Ok(key) if key.is_empty() => delete(root, path),
        _ => false,
    }
}

/// Delete the key `path`, in which there is no other key.
fn delete(root: usize, path: &str) -> bool {
    let (Some(c), path) = (calls(), wide(path)) else { return false };
    writes().is_ok() && matches!(unsafe { (c.delete_key)(root, PCWSTR(path.as_ptr())) }, 0 | NOT_THERE)
}

fn text_at(root: usize, path: &str, name: &str) -> Option<String> {
    Key::open(root, path, READ).ok()?.get(name).ok()?.map(|v| v.as_text())
}

// -------------------------------------------------------------------- what is asked

/// What is switched on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Off,
    /// The types that nobody makes a picture of.
    Missing,
    /// Every type that DFV opens.
    All,
}

impl Mode {
    pub const WORDS: [(&'static str, Mode); 3] = [("missing", Mode::Missing), ("all", Mode::All), ("off", Mode::Off)];

    pub fn word(self) -> &'static str {
        Mode::WORDS.iter().find(|w| w.1 == self).expect("each has one").0
    }

    pub fn of(word: &str) -> Option<Mode> {
        Mode::WORDS.iter().find(|w| w.0 == word).map(|w| w.1)
    }
}

/// What was last asked for in this part of the registry; None: nothing ever was.
pub fn mode(root: usize) -> Option<Mode> {
    Mode::of(&text_at(root, OURS, "Mode")?)
}

/// Whether there is anything of ours in this part of the registry, be it what a first switch
/// left that was interrupted, or what is left without its records.
pub fn anything(root: usize) -> bool {
    let there = |path: &str| !matches!(Key::open(root, path, READ), Err(NOT_THERE));
    there(OURS) || there(&class_keys()[0]) || !without_record(root).is_empty()
}

/// Who made the pictures of `.ext` before us: whom the DLL asks when it can't.
pub fn before(ext: &str) -> Option<String> {
    another(recorded(&[USER, MACHINE], ext, &ask_windows)?)
}

fn another(class: String) -> Option<String> {
    Some(class).filter(|class| !class.is_empty() && !class.eq_ignore_ascii_case(CLASS))
}

/// Who made its pictures before, as the records in `roots` have it ("": nobody). A type that
/// has none may be ours by its program's key, which it shares with one that has.
fn recorded(roots: &[usize], ext: &str, ask: &dyn Fn(&str, Of) -> Option<String>) -> Option<String> {
    let of = |name: &str| roots.iter().find_map(|root| text_at(*root, &format!(r"{OURS}\{name}"), "Before"));
    of(ext).or_else(|| of(&ask(ext, Of::Program).filter(|p| a_key(p))?))
}

/// Whether a program's name is that of a key.
fn a_key(program: &str) -> bool {
    !program.is_empty() && !program.contains('\\')
}

/// What of a type Windows is asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Of {
    /// Who makes its pictures, of either kind.
    Maker,
    OldMaker,
    /// The program it belongs to ("ProgID").
    Program,
}

/// What there is besides the registry we write to.
pub struct World<'a> {
    /// Windows' answer for `.ext`; None: nobody, or none.
    pub ask: &'a dyn Fn(&str, Of) -> Option<String>,
    /// Whether Windows' own maker can read files of this type at all. (JPEG XL has one
    /// that makes nothing as long as the codec isn't installed.)
    pub windows_reads: &'a dyn Fn(&str) -> bool,
    /// Where everybody's are switched: the keys of the user who does it. His stand before
    /// them, and Windows' answer is for him alone.
    pub user: Option<usize>,
}

/// `World::ask` of the real one.
pub fn ask_windows(ext: &str, of: Of) -> Option<String> {
    static ASK: OnceLock<Option<AssocString>> = OnceLock::new();
    // SAFETY: the documented form of that function.
    let ask = (*ASK.get_or_init(|| proc("shlwapi.dll", c"AssocQueryStringW").map(|p| unsafe { std::mem::transmute(p) })))?;
    let (what, more) = match of {
        Of::Maker => (16, Some(MAKER)),
        Of::OldMaker => (16, Some(OLD_MAKER)),
        Of::Program => (20, None),
    };
    let (ext, more) = (wide(ext), more.map(wide));
    let (mut out, mut n) = ([0u16; 520], 520);
    let extra = more.as_ref().map_or(PCWSTR::null(), |m| PCWSTR(m.as_ptr()));
    // SAFETY: names that end in a NUL, and room for `n` letters.
    let result = unsafe { ask(0, what, PCWSTR(ext.as_ptr()), extra, out.as_mut_ptr(), &mut n) };
    let said = String::from_utf16_lossy(&out).split('\0').next().unwrap_or_default().to_string();
    (result == 0 && !said.is_empty()).then_some(said)
}

// ------------------------------------------------------------------- giving back

/// Three keys for a name under `Software\Classes`: its own, and the two in it.
fn steps(name: &str) -> [String; 3] {
    let own = format!(r"{CLASSES}\{name}");
    let shell = format!(r"{own}\ShellEx");
    let maker = format!(r"{shell}\{MAKER}");
    [own, shell, maker]
}

/// Put down what is there, then write ours. `before`: who made its pictures until now.
/// False: that was done already.
fn take(root: usize, name: &str, before: Option<&str>) -> Went<bool> {
    let steps = steps(name);
    if Key::open(root, &format!(r"{OURS}\{name}"), READ).is_ok() {
        // (What is there now may be ourselves: that is nothing to give back.)
        return Ok(false);
    }
    let there = match Key::open(root, &steps[2], READ) {
        Ok(key) => key.get("")?,
        Err(NOT_THERE) => None,
        Err(e) => return Err(e),
    };
    let made = steps.iter().filter(|s| matches!(Key::open(root, s, READ), Err(NOT_THERE))).count();
    let record = Key::create(root, &format!(r"{OURS}\{name}"))?;
    record.set("Before", &Value::text(before.unwrap_or_default()))?;
    record.set("Made", &Value::number(made as u32))?;
    if let Some(old) = &there {
        record.set("Old", old)?;
    }
    // (Last: without it the record was never finished, and nothing was written.)
    record.set("Had", &Value::number(there.is_some() as u32))?;
    Key::create(root, &steps[2])?.set("", &Value::text(CLASS))?;
    Ok(true)
}

/// What the record of `name` says is put back, then the record goes.
fn give_back(root: usize, name: &str) -> Went<()> {
    let (place, steps) = (format!(r"{OURS}\{name}"), steps(name));
    let record = Key::open(root, &place, READ)?;
    if let Some(had) = record.get("Had")?.and_then(|v| v.as_number()) {
        // (Another's value by now: theirs, and so it stays. It may be in a key that isn't
        // ours to write to.)
        if is_ours_at(root, name)? {
            let key = Key::open(root, &steps[2], READ_WRITE)?;
            match record.get("Old")? {
                Some(old) if had != 0 => key.set("", &old)?,
                _ => key.unset("")?,
            }
        }
        let made = record.get("Made")?.and_then(|v| v.as_number()).unwrap_or(0).min(3) as usize;
        // (The innermost first; one that isn't empty keeps those around it, too.)
        for step in steps.iter().rev().take(made) {
            if !delete_if_empty(root, step) {
                break;
            }
        }
    }
    drop(record);
    if delete(root, &place) { Ok(()) } else { Err(DENIES) }
}

/// Everything that is written down, and what of ours isn't. Gives the names of those that
/// Windows let nobody give back.
fn give_all_back(root: usize) -> Went<Vec<String>> {
    let records = Key::open(root, OURS, READ)?.keys();
    let mut stuck: Vec<String> = records.into_iter().filter(|name| give_back(root, name).is_err()).collect();
    stuck.extend(without_record(root).into_iter().filter(|name| remove(root, name).is_err()));
    Ok(stuck)
}

/// Whether the key of `name` names us.
fn is_ours_at(root: usize, name: &str) -> Went<bool> {
    match Key::open(root, &steps(name)[2], READ) {
        Ok(key) => Ok(key.get("")?.is_some_and(|v| v.is_ours())),
        Err(NOT_THERE) => Ok(false),
        Err(e) => Err(e),
    }
}

/// The types and programs that name us and have no record: whoever deleted it (an uninstaller
/// whose `thumbnails off` didn't run) has left them. All are looked at, as it may have been a
/// program that nobody knows of any more.
fn without_record(root: usize) -> Vec<String> {
    let Ok(classes) = Key::open(root, CLASSES, READ) else { return Vec::new() };
    let recorded = |name: &str| Key::open(root, &format!(r"{OURS}\{name}"), READ).is_ok();
    classes.keys().into_iter().filter(|name| is_ours_at(root, name) == Ok(true) && !recorded(name)).collect()
}

/// An entry of which nobody knows what it had before. What everybody has shows again under a
/// user's.
fn remove(root: usize, name: &str) -> Went<()> {
    let steps = steps(name);
    Key::open(root, &steps[2], READ_WRITE)?.unset("")?;
    let _ = steps.iter().rev().all(|step| delete_if_empty(root, step));
    Ok(())
}

// ----------------------------------------------------------------- the class itself

/// The keys of the class, in both halves: those in it come after it.
fn class_keys() -> [String; 4] {
    let (own, other) = (format!(r"{CLASSES}\CLSID\{CLASS}"), format!(r"{CLASSES_32}\{CLASS}"));
    [own.clone(), format!(r"{own}\InprocServer32"), other.clone(), format!(r"{other}\TreatAs")]
}

fn write_class(root: usize, dll: &Path) -> Went<()> {
    let [own, server, other, treat] = class_keys();
    // (Keys that a new account may lack: put down which, to take them away again.)
    let around = [format!(r"{CLASSES}\CLSID"), format!(r"{CLASSES}\Wow6432Node"), CLASSES_32.to_string()];
    let ours = Key::create(root, OURS)?;
    if ours.get("Around")?.is_none() {
        let lacks: u32 = around.iter().enumerate().filter(|(_, k)| matches!(Key::open(root, k, READ), Err(NOT_THERE))).map(|(i, _)| 1 << i).sum();
        ours.set("Around", &Value::number(lacks))?;
    }
    let name = Value::text("Deep Field Viewer thumbnails");
    Key::create(root, &own)?.set("", &name)?;
    let server = Key::create(root, &server)?;
    server.set("", &Value::text(&dll.to_string_lossy()))?;
    server.set("ThreadingModel", &Value::text("Apartment"))?;
    Key::create(root, &other)?.set("", &name)?;
    Key::create(root, &treat)?.set("", &Value::text(WINDOWS))
}

fn remove_class(root: usize) {
    for key in class_keys().iter().rev() {
        delete(root, key);
    }
    let lacked = Key::open(root, OURS, READ).ok().and_then(|k| k.get("Around").ok()?).and_then(|v| v.as_number()).unwrap_or(0);
    for (i, key) in [format!(r"{CLASSES}\CLSID"), format!(r"{CLASSES}\Wow6432Node"), CLASSES_32.to_string()].iter().enumerate().rev() {
        if lacked & 1 << i != 0 {
            delete_if_empty(root, key);
        }
    }
    if let Ok(key) = Key::open(root, OURS, READ_WRITE) {
        let _ = key.unset("Around");
    }
}

// ------------------------------------------------------------------------ switching

/// What came of it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Done {
    /// The types whose pictures DFV makes now.
    pub taken: Vec<String>,
    /// Those that were to be DFV's and aren't, as something stands before it.
    pub left: Vec<String>,
    /// Those that were to be given back (a type, or the key of a program), and Windows didn't
    /// let us.
    pub stuck: Vec<String>,
}

/// Switch to `mode` in `root`, `USER` or `MACHINE`. `exts`: all types that DFV opens, with
/// their dots. `dll`: the DLL with the class.
pub fn switch(root: usize, mode: Mode, dll: &Path, exts: &[&str], world: &World) -> Result<Done, u32> {
    // (To be refused before anything is touched, where it isn't ours to write.)
    drop(Key::create(root, OURS)?);
    let stuck = give_all_back(root)?;
    let none = stuck.is_empty();
    let done = if mode == Mode::Off { Ok(Done { stuck, ..Done::default() }) } else { take_all(root, mode, dll, exts, world, stuck) };
    let now = if done.is_ok() { mode } else { Mode::Off };
    // (What is still named has to be there.)
    if now == Mode::Off && none {
        remove_class(root);
    }
    Key::create(root, OURS)?.set("Mode", &Value::text(now.word()))?;
    done
}

fn is_ours(class: &Option<String>) -> bool {
    class.as_ref().is_some_and(|c| c.eq_ignore_ascii_case(CLASS))
}

/// The program that `.ext` belongs to, and who makes its pictures, by the keys in `root`
/// alone: for everybody's entries where one of the user's own stands before them, so that
/// Windows' answer says nothing of other users.
fn for_others(root: usize, ext: &str) -> (Option<String>, Option<String>) {
    let program = text_at(root, &format!(r"{CLASSES}\{ext}"), "").filter(|p| a_key(p));
    let maker = |name: &str| text_at(root, &steps(name)[2], "").filter(|c| !c.is_empty());
    let made = program.as_deref().and_then(maker).or_else(|| maker(ext)).or_else(|| maker(&format!(r"SystemFileAssociations\{ext}")));
    (program, made)
}

fn take_all(root: usize, mode: Mode, dll: &Path, exts: &[&str], world: &World, mut stuck: Vec<String>) -> Went<Done> {
    let records: Vec<usize> = Some(root).into_iter().chain(world.user).collect();
    // All are asked before the first is taken: two types may share a program's key.
    let mut wanted = Vec::new();
    for ext in exts {
        let asked = (world.ask)(ext, Of::Maker);
        // (One that couldn't be given back, or is the user's own beside everybody's.)
        let hidden = is_ours(&asked);
        let maker = match (hidden, recorded(&records, ext, world.ask)) {
            (false, _) => asked,
            (true, Some(was)) => another(was),
            (true, None) if world.user.is_some() => for_others(root, ext).1,
            // (Everybody's entries have it already.)
            (true, None) => continue,
        };
        let wants = match &maker {
            // (One of the old kind can't be asked when ours fails: its types stay its own.)
            None => (world.ask)(ext, Of::OldMaker).is_none(),
            Some(class) => mode == Mode::All || class.eq_ignore_ascii_case(WINDOWS) && !(world.windows_reads)(ext),
        };
        if wants {
            wanted.push((*ext, maker, hidden && world.user.is_some()));
        }
    }
    // (The class first: a type must never name one that isn't there.)
    write_class(root, dll)?;
    let mut done = Done::default();
    for (ext, maker, hidden) in wanted {
        let ours = || is_ours(&if hidden { for_others(root, ext).1 } else { (world.ask)(ext, Of::Maker) });
        let mut tried = take(root, ext, maker.as_deref());
        if tried.is_ok() && !ours() {
            // A maker of the program's that the type belongs to stands before it.
            let program = if hidden { for_others(root, ext).0 } else { (world.ask)(ext, Of::Program) };
            if let Some(program) = program.filter(|p| a_key(p)) {
                tried = take(root, &program, maker.as_deref());
                if tried != Ok(false) && !ours() {
                    let _ = give_back(root, &program);
                }
            }
        }
        if tried.is_ok() && ours() {
            stuck.retain(|name| name != ext);
            done.taken.push(ext.into());
        } else {
            let _ = give_back(root, ext);
            done.left.push(ext.into());
        }
    }
    Ok(Done { stuck, ..done })
}
