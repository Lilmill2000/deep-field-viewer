//! The order of a folder's names on every system: Explorer's, by a rule of
//! our own (`key`; Linux and macOS have none for it, and two PCs would show one
//! folder in two orders). It is `StrCmpLogicalW`'s on an English Windows,
//! which the tests at the end ask:
//!
//! - signs before digits before letters, Latin before Greek before Cyrillic;
//!   capitals count like small letters;
//! - a number by its value, one with zeros in front before the same without
//!   (`a01b`, `a1a`, `a1b`, `a2`, `a10`);
//! - accents only where the names are the same without them; hyphens and
//!   apostrophes only where they are the same without those, too: `co-op` is
//!   beside `coop`, not among the signs.
//!
//! What isn't in the tables below comes by its number in Unicode: signs
//! before the digits, letters after Cyrillic. There Windows' order is another:
//! hiragana and katakana of one sound together, rare signs and letters (IPA,
//! Vietnamese's are in), digits of other scripts by their value. So it is
//! where Windows is set to a language that has its own order (`ä` after `z`
//! in Swedish).
//!
//! **On Windows** (P6-F22) a folder is therefore ordered by Windows' own keys
//! (`system`), as Explorer there shows it, unless all its names are plain ASCII and the
//! language is ordered as English is: then `key` gives the same in a fraction of the
//! time. One folder is always ordered by one of the two. Where Explorer is told to take
//! digits one by one (`Digits`), so do we: `IMG_10` before `IMG_9`.

use std::cmp::Ordering;
use std::sync::OnceLock;

/// The signs, in order.
const SIGNS: &str = " \u{a0}!\"#$%&()*,./:;?@[\\]^_`{|}~¡¦¨¯´¸¿‘’‚“”„‹›¢£¤¥€+<=>±«»×÷§©¬®°µ¶·…†‡•";
/// Those that count only between names that are the same without them.
const LIGHT: &str = "'-\u{2212}\u{2010}\u{2011}\u{2012}–—―";
/// What comes after the numbers, in order.
const LETTERS: &str = "¼½¾¹²³abcdefghijklmn№ŋopqrsſt™ŧuvwxyzαβγδεζηθικλμνξοπρστυφχψω\
                       абвгґдђеєжзѕиіјклљмнњопрстћуфхцчџшщъыьэюя";
/// The accents and their weights: the lighter first.
const MARKS: [(char, u8); 17] = [
    ('\u{301}', 0x0c), // ´
    ('\u{300}', 0x0d), // `
    ('\u{307}', 0x0e), // a dot above
    ('\u{302}', 0x10), // ^
    ('\u{308}', 0x11), // two dots
    ('\u{30c}', 0x12), // a caron
    ('\u{306}', 0x13), // a breve
    ('\u{304}', 0x15), // a line above
    ('\u{303}', 0x17), // ~
    ('\u{30a}', 0x18), // a ring
    ('\u{328}', 0x19), // an ogonek
    ('\u{327}', 0x1a), // a cedilla
    ('\u{30b}', 0x1b), // two acutes
    ('\u{309}', 0x3f), // a hook above
    ('\u{31b}', 0x4e), // a horn
    ('\u{323}', 0x56), // a dot below
    ('\u{326}', 0x59), // a comma below
];
/// A letter, and what it is with each of `MARKS` (`.`: there is none).
const ACCENTED: [(char, &str); 41] = [
    ('a', "áàȧâäǎăāãåą..ả.ạ"),
    ('c', "ć.ċĉ.č.....ç"),
    ('d', "..ḋ..ď.....ḑ...ḍ"),
    ('e', "éèėêëěĕēẽ.ęȩ.ẻ.ẹ"),
    ('g', "ǵ.ġĝ.ǧğḡ...ģ"),
    ('h', "..ḣĥḧȟ.....ḩ...ḥ"),
    ('i', "íì.îïǐĭīĩ.į..ỉ.ị"),
    ('j', "...ĵ.ǰ"),
    ('k', "ḱ....ǩ.....ķ...ḳ"),
    ('l', "ĺ....ľ.....ļ...ḷ"),
    ('m', "ḿ.ṁ............ṃ"),
    ('n', "ńǹṅ..ň..ñ..ņ...ṇ"),
    ('o', "óòȯôöǒŏōõ.ǫ.őỏơọ"),
    ('p', "ṕ.ṗ"),
    ('r', "ŕ.ṙ..ř.....ŗ...ṛ"),
    ('s', "ś.ṡŝ.š.....ş...ṣș"),
    ('t', "..ṫ.ẗť.....ţ...ṭț"),
    ('u', "úù.ûüǔŭūũůų.űủưụ"),
    ('w', "ẃẁẇŵẅ....ẘ.....ẉ"),
    ('y', "ýỳẏŷÿ..ȳỹẙ...ỷ.ỵ"),
    ('z', "ź.żẑ.ž.........ẓ"),
    ('â', "ấầ......ẫ....ẩ.ậ"),
    ('ă', "ắằ......ẵ....ẳ.ặ"),
    ('ê', "ếề......ễ....ể.ệ"),
    ('ô', "ốồ......ỗ....ổ.ộ"),
    ('ơ', "ớờ......ỡ....ở.ợ"),
    ('ư', "ứừ......ữ....ử.ự"),
    ('ü', "ǘǜ...ǚ.ǖ"),
    ('α', "ά"),
    ('ε', "έ"),
    ('η', "ή"),
    ('ι', "ί...ϊ"),
    ('ο', "ό"),
    ('υ', "ύ...ϋ"),
    ('ω', "ώ"),
    ('г', "ѓ"),
    ('е', ".ѐ..ё"),
    ('и', ".ѝ..ӥ.йӣ"),
    ('і', "....ї"),
    ('к', "ќ"),
    ('у', "......ў"),
];
/// Letters with something no accent is, and the weight of it.
const CHANGED: [(char, char, u8); 13] = [
    ('ς', 'σ', 0),
    ('ª', 'a', 1),
    ('º', 'o', 1),
    ('ı', 'i', 2),
    ('ĸ', 'k', 2),
    ('ŀ', 'l', 0x0f),
    ('đ', 'd', 0x1c),
    ('ħ', 'h', 0x1c),
    ('ł', 'l', 0x1d),
    ('ø', 'o', 0x1f),
    ('ǿ', 'o', 0x2b),
    ('ŉ', 'n', 0x46),
    ('ð', 'd', 0x66),
];
/// Two letters in one sign.
const PAIRS: [(char, [char; 2]); 5] = [('ß', ['s', 's']), ('æ', ['a', 'e']), ('œ', ['o', 'e']), ('þ', ['t', 'h']), ('ĳ', ['i', 'j'])];

/// What a character counts for.
#[derive(Clone, Copy)]
enum Weight {
    /// It isn't in the tables.
    Unknown,
    Nothing,
    Sign(u8),
    Light(u8),
    /// Its place in `LETTERS`, and the weight of its accents.
    Letter(u8, u8),
    /// An accent of its own, put on the letter before it (a Mac writes `é` so).
    Mark(u8),
    /// The place in `PAIRS`.
    Pair(u8),
}

/// The characters of the tables, all below this one.
const KNOWN: usize = 0x2213;

fn weights() -> &'static [Weight] {
    static ALL: OnceLock<Vec<Weight>> = OnceLock::new();
    ALL.get_or_init(|| {
        let mut all = vec![Weight::Unknown; KNOWN];
        for (i, c) in SIGNS.chars().enumerate() {
            all[c as usize] = Weight::Sign(i as u8);
        }
        for (i, c) in LIGHT.chars().enumerate() {
            all[c as usize] = Weight::Light(i as u8);
        }
        for (i, c) in LETTERS.chars().enumerate() {
            all[c as usize] = Weight::Letter(i as u8, 0);
        }
        // (`â` is there when `ấ` asks for it.)
        for (base, with) in ACCENTED {
            for (c, (_, mark)) in with.chars().zip(MARKS).filter(|(c, _)| *c != '.') {
                if let Weight::Letter(at, had) = all[base as usize] {
                    all[c as usize] = Weight::Letter(at, had + mark);
                }
            }
        }
        for (c, base, more) in CHANGED {
            if let Weight::Letter(at, _) = all[base as usize] {
                all[c as usize] = Weight::Letter(at, more);
            }
        }
        for (c, weight) in MARKS {
            all[c as usize] = Weight::Mark(weight);
        }
        for (i, (c, _)) in PAIRS.iter().enumerate() {
            all[*c as usize] = Weight::Pair(i as u8);
        }
        all['\u{ad}' as usize] = Weight::Nothing;
        all
    })
}

// The parts of a key. (Every kind is above the end of a part.)
const END: u8 = 1;
const SIGN: u8 = 2;
const OTHER_SIGN: u8 = 3;
const NUMBER: u8 = 4;
const LETTER: u8 = 5;
const OTHER: u8 = 6;

/// The most digits Windows reads as one number, zeros in front among them; the
/// next are one of their own.
const DIGITS: usize = 19;

/// What `name` is sorted by: names whose keys are equal differ only in
/// capitals (or in what counts for nothing).
///
/// The letters and signs first, one after the other: a byte for the kind,
/// which is above every end of a part, and what tells it from others of its kind.
/// Then the accents, a byte for each of those, then the light signs with their places.
pub fn key(name: &str) -> Vec<u8> {
    let mut key = Vec::with_capacity(name.len() * 3 + 8);
    if plain(name) {
        plain_key(name, &mut key);
        return key;
    }
    let all = weights();
    let mut accents: Vec<u8> = Vec::with_capacity(name.len());
    let mut light: Vec<u8> = Vec::new();
    let mut rest = name.chars().flat_map(char::to_lowercase).peekable();
    while let Some(c) = rest.next() {
        if c.is_ascii_digit() {
            let at = key.len();
            key.extend([NUMBER, 0]);
            let mut zeros = 0u8;
            let mut digits = 1;
            let mut next = Some(c);
            while let Some(d) = next {
                if d == '0' && key.len() == at + 2 {
                    zeros += 1;
                } else {
                    key.push(d as u8);
                }
                next = if digits < DIGITS { rest.next_if(char::is_ascii_digit) } else { None };
                digits += 1;
            }
            key[at + 1] = (key.len() - at - 2) as u8;
            key.push(u8::MAX - zeros);
            accents.push(END + 1);
            continue;
        }
        match all.get(c as usize).copied().unwrap_or(Weight::Unknown) {
            Weight::Nothing => {}
            Weight::Sign(at) => {
                key.extend([SIGN, at]);
                accents.push(END + 1);
            }
            Weight::Letter(at, more) => {
                key.extend([LETTER, at]);
                accents.push(END + 1 + more);
            }
            Weight::Pair(i) => {
                for c in PAIRS[i as usize].1 {
                    if let Weight::Letter(at, _) = all[c as usize] {
                        key.extend([LETTER, at]);
                    }
                    accents.push(END + 1);
                }
            }
            Weight::Mark(more) => {
                if let Some(a) = accents.last_mut() {
                    *a = a.saturating_add(more);
                }
            }
            Weight::Light(at) => light.extend(light_at(key.len(), at)),
            Weight::Unknown => {
                let sign = (c as u32) < 0x3000 && !c.is_alphanumeric();
                key.push(if sign { OTHER_SIGN } else { OTHER });
                key.extend(&(c as u32).to_be_bytes()[1..]);
                accents.push(END + 1);
            }
        }
    }
    while accents.last() == Some(&(END + 1)) {
        accents.pop();
    }
    key.push(END);
    key.extend(accents);
    key.push(END);
    key.extend(light);
    key
}

/// The light sign number `at` with its place: the one that comes sooner counts more.
fn light_at(place: usize, at: u8) -> [u8; 3] {
    [u8::MAX - (place / 256) as u8, u8::MAX - (place % 256) as u8, at]
}

/// Nothing but ASCII that can be seen.
fn plain(name: &str) -> bool {
    name.bytes().all(|b| (b' '..=b'~').contains(&b))
}

/// `key` of a `plain` name, as nearly all are, put behind `key`: the same in a
/// quarter of the time (a folder of 20,000 is waited for).
fn plain_key(name: &str, key: &mut Vec<u8>) {
    /// The two bytes of each; a light sign has 0 and its number.
    static ALL: OnceLock<[[u8; 2]; 128]> = OnceLock::new();
    let all = ALL.get_or_init(|| {
        std::array::from_fn(|c| match weights()[(c as u8).to_ascii_lowercase() as usize] {
            Weight::Sign(at) => [SIGN, at],
            Weight::Letter(at, _) => [LETTER, at],
            Weight::Light(at) => [0, at],
            _ => [0, 0],
        })
    });
    let name = name.as_bytes();
    let from = key.len();
    let mut light: Vec<u8> = Vec::new();
    let mut i = 0;
    while i < name.len() {
        if !name[i].is_ascii_digit() {
            match all[(name[i] & 127) as usize] {
                [0, at] => light.extend(light_at(key.len() - from, at)),
                two => key.extend(two),
            }
            i += 1;
            continue;
        }
        let digits = name[i..].iter().take(DIGITS).take_while(|b| b.is_ascii_digit()).count();
        let zeros = name[i..i + digits].iter().take_while(|b| **b == b'0').count();
        key.extend([NUMBER, (digits - zeros) as u8]);
        key.extend(&name[i + zeros..i + digits]);
        key.push(u8::MAX - zeros as u8);
        i += digits;
    }
    key.extend([END, END]);
    key.extend(light);
}

/// How the digits in a name are read.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Digits {
    /// Together, by their value: `9` before `10`.
    Numbers,
    /// Like letters: `10` before `9`. So Explorer has them where the policy "Turn
    /// off numerical sorting in File Explorer" is on.
    #[cfg_attr(not(windows), allow(dead_code))]
    OneByOne,
}

impl Digits {
    /// As Explorer on this PC reads them, asked once: the first time names are ordered.
    fn explorers() -> Digits {
        #[cfg(windows)]
        return system::explorers_digits();
        #[cfg(not(windows))]
        Digits::Numbers
    }
}

/// `them` in a list. None: there is no memory for so many (a folder of 100,000 takes
/// megabytes in one piece).
pub fn all_of<T>(them: impl Iterator<Item = T>) -> Option<Vec<T>> {
    let mut all = Vec::new();
    all.try_reserve(them.size_hint().0).ok()?;
    for one in them {
        all.try_reserve(1).ok()?;
        all.push(one);
    }
    Some(all)
}

/// What the names of a folder are sorted by, one behind the other.
#[derive(Default)]
struct Keys {
    all: Vec<u8>,
    ends: Vec<usize>,
}

impl Keys {
    /// None: there is no memory for them.
    fn of<'a>(names: impl Iterator<Item = &'a str> + Clone, _digits: Digits) -> Option<Keys> {
        #[cfg(windows)]
        if _digits == Digits::OneByOne || !(names.clone().all(plain) && system::has_our_order()) {
            if let Some(keys) = Keys::of_system(&all_of(names.clone())?, _digits) {
                return Some(keys);
            }
        }
        let mut keys = Keys::default();
        for name in names {
            // (No key is longer than this.)
            keys.room(8 * name.len() + 16)?;
            if plain(name) {
                plain_key(name, &mut keys.all);
            } else {
                keys.all.extend(key(name));
            }
            keys.ends.push(keys.all.len());
        }
        Some(keys)
    }

    /// Room for one more, of `long` bytes.
    fn room(&mut self, long: usize) -> Option<()> {
        self.all.try_reserve(long).ok()?;
        self.ends.try_reserve(1).ok()
    }

    /// By Windows' own order. 20,000 keys take it 5 ms: a big folder's are made by
    /// up to four threads.
    #[cfg(windows)]
    fn of_system(names: &[&str], digits: Digits) -> Option<Keys> {
        const ALONE: usize = 2048;
        let some = |names: &[&str]| {
            let mut keys = Keys::default();
            for name in names {
                // (What `system::key` asks for at first.)
                keys.room(12 * name.len() + 64)?;
                system::key(name, digits, &mut keys.all)?;
                keys.ends.push(keys.all.len());
            }
            Some(keys)
        };
        let threads = dfv_engine::worker_count().min(4).min(names.len() / ALONE);
        if threads < 2 {
            return some(names);
        }
        let mut parts = names.chunks(names.len().div_ceil(threads));
        let mine = parts.next()?;
        std::thread::scope(|s| {
            // (Where no thread can be made, it is done here.)
            let others: Vec<_> = parts.map(|part| (part, std::thread::Builder::new().spawn_scoped(s, move || some(part)))).collect();
            let mut keys = some(mine)?;
            for (part, other) in others {
                let more = match other {
                    Ok(thread) => thread.join().ok()??,
                    Err(_) => some(part)?,
                };
                let from = keys.all.len();
                keys.all.try_reserve(more.all.len()).ok()?;
                keys.ends.try_reserve(more.ends.len()).ok()?;
                keys.all.extend(more.all);
                keys.ends.extend(more.ends.iter().map(|end| from + end));
            }
            Some(keys)
        })
    }

    fn get(&self, i: usize) -> &[u8] {
        &self.all[i.checked_sub(1).map_or(0, |i| self.ends[i])..self.ends[i]]
    }
}

/// The numbers of `names`, those of one folder, in their order; `same` decides between two
/// that differ only in capitals. None: there is no memory for it.
pub fn in_order<'a>(names: impl Iterator<Item = &'a str> + Clone, same: impl Fn(usize, usize) -> Ordering) -> Option<Vec<usize>> {
    in_order_of(names, Digits::explorers(), same)
}

fn in_order_of<'a>(names: impl Iterator<Item = &'a str> + Clone, digits: Digits, same: impl Fn(usize, usize) -> Ordering) -> Option<Vec<usize>> {
    let keys = Keys::of(names, digits)?;
    // Most folders' names begin alike ("Holiday 2026 ("): the 16 bytes after that tell
    // nearly all of them apart, and stand here side by side.
    let n = keys.ends.len();
    let first = if n > 0 { keys.get(0) } else { &[] };
    let alike = (1..n).fold(first.len(), |l, i| first[..l].iter().zip(keys.get(i)).take_while(|(a, b)| a == b).count());
    let head = |i: usize| {
        let after = &keys.get(i)[alike..];
        let mut head = [0; 16];
        let l = after.len().min(16);
        head[..l].copy_from_slice(&after[..l]);
        u128::from_be_bytes(head)
    };
    let mut all: Vec<(u128, usize)> = all_of((0..n).map(|i| (head(i), i)))?;
    all.sort_unstable_by(|&(x, a), &(y, b)| x.cmp(&y).then_with(|| keys.get(a).cmp(keys.get(b))).then_with(|| same(a, b)));
    all_of(all.iter().map(|(_, i)| *i))
}

/// `a` against `b` as Explorer has them; those that differ only in capitals
/// by their characters.
#[cfg(windows)]
pub fn compare(a: &str, b: &str) -> Ordering {
    compare_of(a, b, Digits::explorers())
}

#[cfg(windows)]
fn compare_of(a: &str, b: &str, digits: Digits) -> Ordering {
    system::compare(a, b, digits).then_with(|| a.cmp(b))
}

/// Windows' own order. `StrCmpLogicalW` is `CompareStringEx` with these flags
/// (the test holds the two together); it would do, but takes three times as long for
/// a folder as the keys do, and where it goes round in a circle no sort
/// can use it. (kernel32 is there anyway: nothing more is loaded.)
#[cfg(windows)]
mod system {
    use std::cmp::Ordering;
    use std::ptr::null;
    use std::sync::OnceLock;

    use super::Digits;
    use crate::viewer::lazy::Lib;

    #[link(name = "kernel32", kind = "raw-dylib")]
    extern "system" {
        fn CompareStringEx(locale: *const u16, flags: u32, a: *const u16, a_len: i32, b: *const u16, b_len: i32, version: *const u8, reserved: *const u8, param: isize) -> i32;
        fn LCMapStringEx(locale: *const u16, flags: u32, from: *const u16, len: i32, to: *mut u8, room: i32, version: *const u8, reserved: *const u8, param: isize) -> i32;
        fn GetNLSVersionEx(function: u32, locale: *const u16, version: *mut NlsVersion) -> i32;
    }

    const IGNORE_CASE: u32 = 0x1;
    const DIGITS_AS_NUMBERS: u32 = 0x8;
    const SORT_KEY: u32 = 0x400;
    const COMPARE_STRING: u32 = 1;

    fn flags(digits: Digits) -> u32 {
        match digits {
            Digits::Numbers => IGNORE_CASE | DIGITS_AS_NUMBERS,
            Digits::OneByOne => IGNORE_CASE,
        }
    }

    /// Explorer's policy `NoStrCmpLogical`. (`StrCmpLogicalW` itself doesn't look at it.)
    pub fn explorers_digits() -> Digits {
        static FOUND: OnceLock<Digits> = OnceLock::new();
        *FOUND.get_or_init(|| by_policy(policy))
    }

    /// The PC's word goes before the user's, as in Explorer's other policies.
    pub fn by_policy(policy: impl Fn(isize) -> Option<u32>) -> Digits {
        const OF_THE_USER: isize = 0x8000_0001u32 as i32 as isize; // HKEY_CURRENT_USER
        const OF_THE_PC: isize = 0x8000_0002u32 as i32 as isize; // HKEY_LOCAL_MACHINE
        match policy(OF_THE_PC).or_else(|| policy(OF_THE_USER)) {
            None | Some(0) => Digits::Numbers,
            Some(_) => Digits::OneByOne,
        }
    }

    fn policy(root: isize) -> Option<u32> {
        number(root, r"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer", "NoStrCmpLogical")
    }

    /// A number in the registry. (advapi32 isn't there at start-up: it is loaded here.)
    pub fn number(root: isize, key: &str, name: &str) -> Option<u32> {
        static ADVAPI32: Lib = Lib::new("advapi32.dll");
        type RegGetValueW = unsafe extern "system" fn(isize, *const u16, *const u16, u32, *mut u32, *mut u32, *mut u32) -> i32;
        const ONLY_A_DWORD: u32 = 0x10;
        let get = ADVAPI32.proc(b"RegGetValueW\0")?;
        let [key, name] = [key, name].map(|s| s.encode_utf16().chain([0]).collect::<Vec<u16>>());
        let (mut value, mut size) = (0u32, 4u32);
        // SAFETY: the function's documented form; two texts that end in a zero, and a
        // number with its size.
        let failed = unsafe {
            let get: RegGetValueW = std::mem::transmute(get);
            get(root, key.as_ptr(), name.as_ptr(), ONLY_A_DWORD, std::ptr::null_mut(), &mut value, &mut size)
        };
        (failed == 0).then_some(value)
    }

    /// `NLSVERSIONINFOEX`.
    #[repr(C)]
    #[derive(Default)]
    struct NlsVersion {
        size: u32,
        version: u32,
        defined: u32,
        locale: u32,
        /// Which order it is: many languages have the same.
        order: [u32; 4],
    }

    fn order_of(locale: *const u16) -> Option<[u32; 4]> {
        let mut v = NlsVersion { size: size_of::<NlsVersion>() as u32, ..Default::default() };
        // SAFETY: a name that ends in a zero (none: the user's), and the structure with its size.
        (unsafe { GetNLSVersionEx(COMPARE_STRING, locale, &mut v) } != 0).then_some(v.order)
    }

    /// Whether the user's language is ordered as English is (German, Italian and
    /// some 590 of Windows' 930 are): then `super::key` holds.
    pub fn has_our_order() -> bool {
        let english: Vec<u16> = "en-US\0".encode_utf16().collect();
        order_of(null()).is_some_and(|o| Some(o) == order_of(english.as_ptr()))
    }

    pub fn compare(a: &str, b: &str, digits: Digits) -> Ordering {
        let [a, b] = [a, b].map(|s| s.encode_utf16().collect::<Vec<u16>>());
        // SAFETY: two texts with their lengths; no locale is the user's.
        let c = unsafe { CompareStringEx(null(), flags(digits), a.as_ptr(), a.len() as i32, b.as_ptr(), b.len() as i32, null(), null(), 0) };
        // (1 less, 2 equal, 3 greater.)
        c.cmp(&2)
    }

    /// The key of `name`, put behind `to`. None: Windows has none for it.
    pub fn key(name: &str, digits: Digits, to: &mut Vec<u8>) -> Option<()> {
        // (No name on a disk has more than 255; a longer one is asked for all the same.)
        let mut short = [0u16; 256];
        let long: Vec<u16>;
        let mut n = 0;
        let mut wide = name.encode_utf16();
        for (to, c) in short.iter_mut().zip(&mut wide) {
            *to = c;
            n += 1;
        }
        let wide = if wide.next().is_none() { &short[..n] } else {
            long = name.encode_utf16().collect();
            &long[..]
        };
        let from = to.len();
        let mut room = 12 * wide.len() + 64;
        for _ in 0..2 {
            to.resize(from + room, 0);
            let key = &mut to[from..];
            // SAFETY: a text and room for its key, each with its length.
            let n = unsafe { LCMapStringEx(null(), SORT_KEY | flags(digits), wide.as_ptr(), wide.len() as i32, key.as_mut_ptr(), key.len() as i32, null(), null(), 0) };
            if n > 0 {
                to.truncate(from + n as usize);
                return Some(());
            }
            room *= 16;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sorted(names: &[&'static str]) -> Vec<&'static str> {
        let mut names = names.to_vec();
        names.sort_by_key(|n| key(n));
        names
    }

    #[test]
    fn numbers_accents_hyphens_and_capitals() {
        let order = [
            "_1.jpg", "1.jpg", "1½.jpg", "9.jpg", "10.jpg", "a.jpg", "a01b.jpg", "a1.jpg", "a1b.jpg", "a2.jpg", "a10.jpg", "coop.jpg", "co-op.jpg",
            "coopa.jpg", "Eva.jpg", "Éva.jpg", "evb.jpg", "Straße.jpg", "strassf.jpg", "z.jpg", "Ωmega.jpg", "ёж.jpg", "жук.jpg", "日本.jpg",
        ];
        let mut mixed = order;
        mixed.reverse();
        mixed.swap(3, 11);
        assert_eq!(sorted(&mixed), order);
        assert_eq!(key("IMG_1.JPG"), key("img_1.jpg"));
        // A Mac's two characters for one letter.
        for (one, two) in [("é", "e\u{301}"), ("ấ", "a\u{302}\u{301}"), ("й", "и\u{306}"), ("İ", "I\u{307}"), ("Å", "A\u{30a}")] {
            assert_eq!(key(one), key(two), "{one}");
        }
        assert_eq!(key(""), key("\u{ad}"));
    }

    /// A whole folder's order is that of its names' keys, whatever they begin
    /// with and wherever they end.
    #[test]
    fn a_folder_is_sorted_by_its_keys() {
        assert!(in_order([].into_iter(), |_, _| unreachable!()).unwrap().is_empty());
        for begin in ["", "IMG_", "Holiday 2026 (", "a much longer name than sixteen bytes "] {
            let mut names: Vec<String> = (0..300).map(|i| format!("{begin}{}{}", i * 7919 % 331, ["", ".jpg", ".JPG", "-b.jpg"][i % 4])).collect();
            names.extend([begin.into(), format!("{begin}{}", "x".repeat(40)), format!("{begin}{}y", "x".repeat(40)), begin.to_uppercase()]);
            let ours = in_order(names.iter().map(|n| n.as_str()), |a, b| names[a].cmp(&names[b])).unwrap();
            let mut want: Vec<usize> = (0..names.len()).collect();
            want.sort_by_key(|&i| (key(&names[i]), names[i].clone()));
            assert_eq!(ours.iter().map(|&i| &names[i]).collect::<Vec<_>>(), want.iter().map(|&i| &names[i]).collect::<Vec<_>>());
        }
    }

    /// Every character of the tables is there once, and below `KNOWN`.
    #[test]
    fn the_tables_hold_together() {
        let mut seen = std::collections::HashSet::new();
        let accented = ACCENTED.iter().flat_map(|(_, w)| w.chars()).filter(|c| *c != '.');
        let all = SIGNS.chars().chain(LIGHT.chars()).chain(LETTERS.chars()).chain(accented);
        for c in all.chain(CHANGED.map(|c| c.0)).chain(MARKS.map(|m| m.0)).chain(PAIRS.map(|p| p.0)) {
            assert!(seen.insert(c), "{c} twice");
            assert!((c as usize) < KNOWN && c.to_lowercase().eq([c]), "{c}");
        }
        for (base, with) in ACCENTED {
            assert!(with.chars().count() <= MARKS.len(), "{base}");
        }
        assert!(LETTERS.chars().count() < 250);
    }

    #[cfg(windows)]
    mod windows {
        use super::super::*;

        /// A big folder's keys are made in parts, and are the same.
        #[test]
        fn a_big_folder_by_windows_own_keys() {
            for n in [0, 1, 4095, 4096, 4097, 9_001] {
                let names: Vec<String> = (0..n).map(|i| format!("\u{306d}{}.jpg", i * 7919 % 9973)).collect();
                let names: Vec<&str> = names.iter().map(|n| n.as_str()).collect();
                let keys = Keys::of(names.iter().copied(), Digits::Numbers).unwrap();
                assert_eq!(keys.ends.len(), n);
                for (i, name) in names.iter().enumerate() {
                    let mut one = Vec::new();
                    system::key(name, Digits::Numbers, &mut one).unwrap();
                    assert_eq!(keys.get(i), one, "{name}");
                }
            }
        }

        #[link(name = "shlwapi", kind = "raw-dylib")]
        extern "system" {
            fn StrCmpLogicalW(a: *const u16, b: *const u16) -> i32;
        }

        fn theirs(a: &str, b: &str) -> Ordering {
            let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
            // SAFETY: two texts that end in a zero.
            unsafe { StrCmpLogicalW(wide(a).as_ptr(), wide(b).as_ptr()) }.cmp(&0)
        }

        /// (Another language's Windows has another order, which is right there.)
        fn english() -> bool {
            theirs("ä", "z").is_lt() && theirs("ch", "d").is_lt() && theirs("ñ", "nz").is_lt() && theirs("i", "ı").is_lt()
        }

        /// Whether the tables have all of `name`, and no `¼½¾¹²³` is in it, for which
        /// Windows' order goes round in a circle, nor an accent that is a character of its own.
        fn known(name: &str) -> bool {
            let all = weights();
            let circle = |at: u8| at < 6; // the first of `LETTERS`
            plain(name)
                || name.chars().flat_map(char::to_lowercase).all(|c| match all.get(c as usize) {
                    None | Some(Weight::Unknown | Weight::Mark(_)) => c.is_ascii_digit(),
                    Some(Weight::Letter(at, _)) => !circle(*at),
                    Some(_) => true,
                })
        }

        struct Random(u64);

        impl Random {
            fn below(&mut self, n: usize) -> usize {
                self.0 ^= self.0 << 13;
                self.0 ^= self.0 >> 7;
                self.0 ^= self.0 << 17;
                (self.0 % n as u64) as usize
            }
        }

        /// What Windows has no order for that another could follow: these signs
        /// beside a digit, where it goes round in a circle (the test below), and an
        /// accent that has no letter: the first character, or after a hyphen.
        fn odd(name: &str) -> bool {
            let mut letter = false;
            for c in name.chars() {
                if !MARKS.iter().any(|m| m.0 == c) {
                    letter = !LIGHT.contains(c);
                } else if !letter {
                    return true;
                }
            }
            name.contains(['¼', '½', '¾', '¹', '²', '³'])
        }

        /// Pairs of names over `of`, half of them one name changed in a place or
        /// two: those that Windows puts the other way round.
        fn differ(of: &[char], pairs: usize, seed: u64) -> Vec<String> {
            let mut r = Random(seed);
            let mut out = Vec::new();
            for _ in 0..pairs {
                let longest = [4, 9, 24, 60][r.below(4)];
                let name = |r: &mut Random| (0..r.below(longest)).map(|_| of[r.below(of.len())]).collect::<Vec<char>>();
                let a = name(&mut r);
                let mut b = if r.below(2) == 0 { name(&mut r) } else { a.clone() };
                for _ in 0..r.below(3) {
                    let at = r.below(b.len() + 1);
                    match r.below(3) {
                        0 => b.insert(at, of[r.below(of.len())]),
                        1 if at < b.len() => b[at] = of[r.below(of.len())],
                        _ if at < b.len() => drop(b.remove(at)),
                        _ => {}
                    }
                }
                let (a, b): (String, String) = (a.into_iter().collect(), b.into_iter().collect());
                let (ours, theirs) = (key(&a).cmp(&key(&b)), theirs(&a, &b));
                if ours != theirs && !odd(&a) && !odd(&b) {
                    out.push(format!("{a:?} {b:?}: {ours:?}, Windows {theirs:?}"));
                }
            }
            out
        }

        fn chars(more: &str) -> Vec<char> {
            (' '..='~').chain(more.chars()).collect()
        }

        #[test]
        fn the_order_is_explorers() {
            if !english() {
                return eprintln!("this Windows has another language's order: skipped");
            }
            let latin: String = ('\u{a0}'..='\u{ff}').chain('\u{100}'..='\u{17f}').collect();
            let all: String = [SIGNS, LIGHT, LETTERS].concat() + &ACCENTED.map(|(_, w)| w.replace('.', "")).concat();
            let capitals: String = all.chars().flat_map(char::to_uppercase).collect();
            let few = "0011299 --''__..aAbBéÉ(";
            for (what, of, pairs) in [
                ("ASCII", chars(""), 100_000),
                ("few", few.chars().collect(), 100_000),
                ("long numbers", "000000000123a".chars().collect(), 100_000),
                ("Latin", chars(&latin), 100_000),
                ("the tables", chars(&(all + &capitals)), 100_000),
            ] {
                let out = differ(&of, pairs, 0x9E37_79B9_7F4A_7C15);
                assert!(out.is_empty(), "{what}: {} of {pairs}\n{}", out.len(), out[..out.len().min(40)].join("\n"));
            }
            for (a, b) in [("²", "3"), ("3", "10"), ("10", "²"), ("⚃", "5"), ("5", "10"), ("10", "⚃")] {
                assert_eq!(theirs(a, b), Ordering::Less, "{a} {b}: the circle");
            }
        }

        /// Pairs as a folder of the two orders them, against `StrCmpLogicalW`,
        /// whatever the language of this Windows: those that it puts the other way round.
        fn folders_differ(of: &[char], pairs: usize, seed: u64) -> Vec<String> {
            let mut r = Random(seed);
            let ascii: Vec<char> = (' '..='~').collect();
            let one = |r: &mut Random| {
                let from = if r.below(2) == 0 { &ascii[..] } else { of };
                from[r.below(from.len())]
            };
            let mut out = Vec::new();
            for _ in 0..pairs {
                let longest = [4, 9, 24, 60][r.below(4)];
                let name = |r: &mut Random| (0..1 + r.below(longest)).map(|_| one(r)).collect::<Vec<char>>();
                let a = name(&mut r);
                let mut b = if r.below(2) == 0 { name(&mut r) } else { a.clone() };
                for _ in 0..r.below(3) {
                    let at = r.below(b.len());
                    match r.below(3) {
                        0 => b.insert(at, one(&mut r)),
                        1 => b[at] = one(&mut r),
                        _ if b.len() > 1 => drop(b.remove(at)),
                        _ => {}
                    }
                }
                let (a, b): (String, String) = (a.into_iter().collect(), b.into_iter().collect());
                let k = Keys::of([a.as_str(), b.as_str()].into_iter(), Digits::Numbers).unwrap();
                let (ours, theirs) = (k.get(0).cmp(k.get(1)), theirs(&a, &b));
                assert_eq!(system::compare(&a, &b, Digits::Numbers), theirs, "{a:?} {b:?}: Windows itself");
                if ours != theirs {
                    out.push(format!("{a:?} {b:?}: {ours:?}, Windows {theirs:?}"));
                }
            }
            out
        }

        /// F22's mark: 100,000 pairs of each kind of name, in this Windows' own language.
        /// (Left out: signs with a number's value that no number is made of, `²`, `½` and the
        /// dice, which Windows has in a circle; what Unicode has no use for; the two kana
        /// that stand for two; accents by themselves in scripts beyond our tables.)
        #[test]
        fn a_folder_is_in_explorers_order() {
            let range = |of: &[(u32, u32)]| of.iter().flat_map(|&(a, b)| (a..=b).filter_map(char::from_u32)).collect::<Vec<char>>();
            let known: Vec<char> = range(&[(0x20, 0xffff)]).into_iter().filter(|c| known(c.encode_utf8(&mut [0; 4]))).collect();
            assert!(known.len() > 600 && known.contains(&'Ệ') && !known.contains(&'²'), "{}", known.len());
            for (what, of) in [
                ("digits", "0000001234567899 _-aA".chars().collect()),
                ("few", "0011299 --''__..aAbBéÉ(".chars().collect()),
                ("the tables", known),
                ("Latin, Greek and Cyrillic", range(&[(0xa1, 0xb1), (0xba, 0xbb), (0xbf, 0x1ba), (0x1c4, 0x24f), (0x386, 0x386), (0x388, 0x38a), (0x391, 0x3a1), (0x3a3, 0x3ff), (0x400, 0x481)])),
                ("Hebrew, Arabic, Hindi, Thai", range(&[(0x5d0, 0x5ea), (0x620, 0x63a), (0x641, 0x64a), (0x660, 0x669), (0x671, 0x6d3), (0x6f0, 0x6f9), (0x905, 0x939), (0x966, 0x96f), (0xe01, 0xe2e), (0xe50, 0xe59)])),
                ("Chinese, Japanese, Korean", range(&[(0x3041, 0x3094), (0x30a1, 0x30fa), (0x4e00, 0x9fa5), (0xac00, 0xd7a3), (0xff01, 0xff9d)])),
                ("signs and emoji", range(&[(0x2010, 0x2027), (0x2030, 0x205e), (0x20a0, 0x20bf), (0x2190, 0x22ff), (0x2600, 0x267f), (0x2690, 0x26ff), (0x1f300, 0x1f64f)])),
            ] {
                let out = folders_differ(&of, 100_000, 0x9E37_79B9_7F4A_7C15);
                assert!(out.is_empty(), "{what}: {} of 100,000\n{}", out.len(), out[..out.len().min(40)].join("\n"));
            }
        }

        /// Where Explorer's numerical sorting is turned off: Windows' order of plain texts
        /// (`StrCmpIW`), and the search for a name that isn't there goes by the same.
        #[test]
        fn digits_one_by_one() {
            #[link(name = "shlwapi", kind = "raw-dylib")]
            extern "system" {
                fn StrCmpIW(a: *const u16, b: *const u16) -> i32;
            }
            let mut names = ["IMG_9.jpg", "IMG_111.jpg", "img_22.jpg", "IMG_3.jpg", "IMG_10.jpg", "IMG_009.jpg", "Éva 2.jpg", "eva 10.jpg"];
            let by = |names: &[&'static str], digits| {
                in_order_of(names.iter().copied(), digits, |a, b| names[a].cmp(names[b])).unwrap().into_iter().map(|i| names[i]).collect::<Vec<_>>()
            };
            for _ in 0..2 {
                let order = by(&names, Digits::OneByOne);
                assert_eq!(order, ["eva 10.jpg", "Éva 2.jpg", "IMG_009.jpg", "IMG_10.jpg", "IMG_111.jpg", "img_22.jpg", "IMG_3.jpg", "IMG_9.jpg"]);
                assert!(order.windows(2).all(|two| compare_of(two[0], two[1], Digits::OneByOne).is_lt()));
                names.reverse();
            }
            assert_eq!(by(&["111", "22", "3"], Digits::OneByOne), ["111", "22", "3"]); // the policy's own example
            assert_eq!(by(&["111", "22", "3"], Digits::Numbers), ["3", "22", "111"]);

            let of: Vec<char> = (' '..='~').chain("0011299--''__éÉöñßжЯねコ日".chars()).collect();
            let mut r = Random(0x9E37_79B9_7F4A_7C15);
            for _ in 0..100_000 {
                let [a, b] = [(); 2].map(|_| (0..1 + r.below(9)).map(|_| of[r.below(of.len())]).collect::<String>());
                let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
                // SAFETY: two texts that end in a zero.
                let theirs = unsafe { StrCmpIW(wide(&a).as_ptr(), wide(&b).as_ptr()) }.cmp(&0);
                let k = Keys::of([a.as_str(), b.as_str()].into_iter(), Digits::OneByOne).unwrap();
                assert_eq!((k.get(0).cmp(k.get(1)), system::compare(&a, &b, Digits::OneByOne)), (theirs, theirs), "{a:?} {b:?}");
            }
        }

        #[test]
        fn explorers_policy() {
            const USER: isize = 0x8000_0001u32 as i32 as isize;
            for (pc, user, digits) in [
                (None, None, Digits::Numbers),
                (None, Some(1), Digits::OneByOne),
                (Some(1), None, Digits::OneByOne),
                (Some(0), Some(1), Digits::Numbers),
                (Some(1), Some(0), Digits::OneByOne),
            ] {
                assert_eq!(system::by_policy(|root| if root == USER { user } else { pc }), digits, "{pc:?} {user:?}");
            }
            // The registry is read at all: a number every Windows has, and one none has.
            let pc = 0x8000_0002u32 as i32 as isize;
            let version = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
            assert!(system::number(pc, version, "CurrentMajorVersionNumber").is_some_and(|v| v >= 10));
            assert_eq!(system::number(pc, version, "NoSuchNumberDfv"), None);
            assert_eq!(system::number(pc, version, "CurrentBuild"), None, "a text is no number");
        }

        /// A folder's names all at once, by our keys and by Windows', which
        /// has to be asked as soon as one name isn't in the tables.
        #[test]
        fn a_name_we_do_not_know_changes_nothing_for_the_others() {
            if !system::has_our_order() {
                return eprintln!("this Windows has another language's order: skipped");
            }
            let mut names: Vec<&str> = ["IMG_10.jpg", "IMG_9.jpg", "img_009.jpg", "Éva.jpg", "eva 2.jpg", "co-op.jpg", "coop.jpg", "_1.png", "ёж.png", "Ω.png"].into();
            let sorted = |names: &[&'static str]| {
                in_order_of(names.iter().copied(), Digits::Numbers, |a, b| names[a].cmp(names[b])).unwrap().into_iter().map(|i| names[i]).collect::<Vec<_>>()
            };
            assert!(names.iter().all(|n| known(n)));
            let mut ours = names.clone();
            ours.sort_by_key(|n| (key(n), *n));
            assert_eq!(ours, ["_1.png", "coop.jpg", "co-op.jpg", "eva 2.jpg", "Éva.jpg", "img_009.jpg", "IMG_9.jpg", "IMG_10.jpg", "Ω.png", "ёж.png"]);
            names.insert(3, "ねこ.jpg");
            assert!(!known("ねこ.jpg") && !known("m².jpg") && !known("e\u{301}.jpg"));
            let theirs = sorted(&names);
            assert_eq!(theirs.iter().filter(|n| **n != "ねこ.jpg").collect::<Vec<_>>(), ours.iter().collect::<Vec<_>>());
            assert_eq!(theirs.last(), Some(&"ねこ.jpg"));
        }
    }
}
