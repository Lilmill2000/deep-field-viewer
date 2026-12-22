//! The order in which Linux and macOS page through a folder: Explorer's, by
//! a rule of our own (neither system has one for it, and two PCs would show
//! one folder in two orders). It is `StrCmpLogicalW`'s on an English Windows,
//! which the test at the end asks:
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
    const END: u8 = 1;
    const SIGN: u8 = 2;
    const OTHER_SIGN: u8 = 3;
    const NUMBER: u8 = 4;
    const LETTER: u8 = 5;
    const OTHER: u8 = 6;
    let all = weights();
    let mut key = Vec::with_capacity(name.len() * 3 + 8);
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
            // (The one that comes sooner counts more.)
            Weight::Light(at) => light.extend([u8::MAX - (key.len() / 256) as u8, u8::MAX - (key.len() % 256) as u8, at]),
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
        use std::cmp::Ordering;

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
                return eprintln!("this Windows has another language's order: not compared");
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
            for (a, b) in [("²", "3"), ("3", "10"), ("10", "²")] {
                assert_eq!(theirs(a, b), Ordering::Less, "{a} {b}: the circle");
            }
        }
    }
}
