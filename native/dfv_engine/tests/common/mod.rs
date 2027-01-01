//! What the fixture tests share: a small JSON reader (the crate has no JSON
//! dependency) and SHA-256 for the digests in `expect.json`. Copied from
//! `jpeg.rs`, which keeps its own.

#![allow(dead_code)]

use std::collections::BTreeMap;

/// Windows on Arm, which translates this x86-64 program. It counts with 53 bits
/// where an x86 processor has 64 for its own sine, cosine and logarithm, so the
/// C library's are off by the last bit now and then, as on Linux and macOS.
pub fn translated() -> bool {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetCurrentProcess() -> isize;
            fn IsWow64Process2(process: isize, runs_as: *mut u16, machine: *mut u16) -> i32;
        }
        const ARM64: u16 = 0xAA64;
        let (mut runs_as, mut machine) = (0, 0);
        // SAFETY: this process, and two places to write to.
        let arm = unsafe { IsWow64Process2(GetCurrentProcess(), &mut runs_as, &mut machine) } != 0 && machine == ARM64;
        return arm && cfg!(target_arch = "x86_64");
    }
    #[cfg(not(windows))]
    false
}

// -- A small JSON reader (the crate has no JSON dependency) -----------------------

#[derive(Clone, Debug, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    List(Vec<Json>),
    Map(BTreeMap<String, Json>),
}

impl Json {
    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Map(m) => m.get(key),
            _ => None,
        }
    }
    pub fn at(&self, key: &str) -> &Json {
        self.get(key).unwrap_or_else(|| panic!("no key {key:?}"))
    }
    pub fn num(&self) -> Option<f64> {
        match self {
            Json::Num(n) => Some(*n),
            _ => None,
        }
    }
    pub fn str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }
    pub fn is_null(&self) -> bool {
        matches!(self, Json::Null)
    }
}

pub struct Parser<'a> {
    s: &'a [u8],
    i: usize,
}

impl Parser<'_> {
    pub fn parse(text: &str) -> Json {
        let mut p = Parser { s: text.as_bytes(), i: 0 };
        let v = p.value();
        p.ws();
        assert_eq!(p.i, p.s.len(), "trailing text in JSON");
        v
    }
    fn ws(&mut self) {
        while self.i < self.s.len() && matches!(self.s[self.i], b' ' | b'\n' | b'\r' | b'\t') {
            self.i += 1;
        }
    }
    fn eat(&mut self, c: u8) {
        self.ws();
        assert_eq!(self.s[self.i], c, "JSON: expected {:?} at {}", c as char, self.i);
        self.i += 1;
    }
    fn word(&mut self, w: &str, v: Json) -> Json {
        assert!(self.s[self.i..].starts_with(w.as_bytes()), "JSON: bad word at {}", self.i);
        self.i += w.len();
        v
    }
    fn value(&mut self) -> Json {
        self.ws();
        match self.s[self.i] {
            b'n' => self.word("null", Json::Null),
            b't' => self.word("true", Json::Bool(true)),
            b'f' => self.word("false", Json::Bool(false)),
            b'"' => Json::Str(self.string()),
            b'[' => {
                self.i += 1;
                let mut out = Vec::new();
                self.ws();
                if self.s[self.i] == b']' {
                    self.i += 1;
                    return Json::List(out);
                }
                loop {
                    out.push(self.value());
                    self.ws();
                    let c = self.s[self.i];
                    self.i += 1;
                    match c {
                        b',' => continue,
                        b']' => return Json::List(out),
                        _ => panic!("JSON: bad list at {}", self.i),
                    }
                }
            }
            b'{' => {
                self.i += 1;
                let mut out = BTreeMap::new();
                self.ws();
                if self.s[self.i] == b'}' {
                    self.i += 1;
                    return Json::Map(out);
                }
                loop {
                    self.ws();
                    let k = self.string();
                    self.eat(b':');
                    let v = self.value();
                    out.insert(k, v);
                    self.ws();
                    let c = self.s[self.i];
                    self.i += 1;
                    match c {
                        b',' => continue,
                        b'}' => return Json::Map(out),
                        _ => panic!("JSON: bad object at {}", self.i),
                    }
                }
            }
            _ => {
                let start = self.i;
                while self.i < self.s.len() && matches!(self.s[self.i], b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9')
                {
                    self.i += 1;
                }
                let t = std::str::from_utf8(&self.s[start..self.i]).unwrap();
                Json::Num(t.parse().unwrap_or_else(|_| panic!("JSON: bad number {t:?}")))
            }
        }
    }
    fn string(&mut self) -> String {
        self.eat(b'"');
        let mut out = String::new();
        loop {
            let c = self.s[self.i];
            self.i += 1;
            match c {
                b'"' => return out,
                b'\\' => {
                    let e = self.s[self.i];
                    self.i += 1;
                    match e {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'b' => out.push('\u{8}'),
                        b'f' => out.push('\u{c}'),
                        b'u' => {
                            let hex = std::str::from_utf8(&self.s[self.i..self.i + 4]).unwrap();
                            self.i += 4;
                            let mut code = u32::from_str_radix(hex, 16).unwrap();
                            if (0xD800..0xDC00).contains(&code) {
                                assert_eq!(&self.s[self.i..self.i + 2], b"\\u");
                                let lo = std::str::from_utf8(&self.s[self.i + 2..self.i + 6]).unwrap();
                                self.i += 6;
                                let lo = u32::from_str_radix(lo, 16).unwrap();
                                code = 0x10000 + ((code - 0xD800) << 10) + (lo - 0xDC00);
                            }
                            out.push(char::from_u32(code).unwrap_or('\u{fffd}'));
                        }
                        _ => panic!("JSON: bad escape"),
                    }
                }
                _ => {
                    // Copy one UTF-8 character whole.
                    let start = self.i - 1;
                    let len = match c {
                        0x00..=0x7F => 1,
                        0xC0..=0xDF => 2,
                        0xE0..=0xEF => 3,
                        _ => 4,
                    };
                    self.i = start + len;
                    out.push_str(std::str::from_utf8(&self.s[start..self.i]).unwrap());
                }
            }
        }
    }
}

// -- SHA-256 (FIPS 180-4), for the profiles' digests ------------------------------

pub fn sha256(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] =
        [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&((data.len() as u64) * 8).to_be_bytes());
    for block in msg.chunks(64) {
        let mut w = [0u32; 64];
        for t in 0..16 {
            w[t] = u32::from_be_bytes(block[4 * t..4 * t + 4].try_into().unwrap());
        }
        for t in 16..64 {
            let s0 = w[t - 15].rotate_right(7) ^ w[t - 15].rotate_right(18) ^ (w[t - 15] >> 3);
            let s1 = w[t - 2].rotate_right(17) ^ w[t - 2].rotate_right(19) ^ (w[t - 2] >> 10);
            w[t] = w[t - 16].wrapping_add(s0).wrapping_add(w[t - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for t in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[t]).wrapping_add(w[t]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            (hh, g, f, e, d, c, b, a) = (g, f, e, d.wrapping_add(t1), c, b, a, t1.wrapping_add(t2));
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *x = x.wrapping_add(y);
        }
    }
    h.iter().map(|x| format!("{x:08x}")).collect()
}

// -- Fixtures written by tests/fixtures/make.py (T17's formats) ---------------------

pub mod fixture {
    use super::{sha256, Json, Parser};
    use dfv_engine::colour::cmyk::SAID;
    use dfv_engine::{Budget, Error, Kind, Outcome, Store};
    use std::fs;
    use std::path::{Path, PathBuf};

    pub const PLENTY: Budget = Budget { ram: 64 << 30, workers: 8 };

    /// How many levels the pixels of a picture of inks (CMYK) that a colour
    /// profile brings to RGB may be from Python's (P6-R6b, PHASE6_DESIGN 9.6).
    /// `colour::cmyk` goes that way in one exact step from the published
    /// standards; the libvips that Python uses goes it in rounded steps of its
    /// own, and 174 of the 255 places where its 8-bit value changes lie more
    /// than a tenth of a level from where the sRGB curve has them. This road
    /// only: every other picture keeps the limit it has.
    pub const INKS: u8 = 1;

    /// make.py's folder; `DFV_FIXTURES` names another (a trial run of
    /// make.py's makers into a scratch folder).
    pub fn dir() -> PathBuf {
        if let Some(other) = std::env::var_os("DFV_FIXTURES") {
            return PathBuf::from(other);
        }
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("target").join("fixtures")
    }

    /// Whether a fixture isn't here because a colour profile of Windows' own is in
    /// it: such files aren't sent to other systems (fixture_values.py, P6-S5).
    pub fn windows_own(path: &Path) -> bool {
        let away = !cfg!(windows) && path.to_string_lossy().contains("windows_") && !path.exists();
        if away {
            println!("{}: Windows' own profile isn't on this machine: skipped", path.file_name().unwrap().to_string_lossy());
        }
        away
    }

    /// Damaged so that numbers far too large come out, and libjpeg-turbo makes
    /// something else of those with NEON than with SSE2 (and with neither: seen on
    /// Windows with JSIMD_FORCENONE=1, 85 of 2,745 pixels).
    const BY_THE_CPU: &str = "jpeg_arith_cut60_eoi.jpg";

    /// make.py's `scrub`, on the engine's words: the fixtures folder (as
    /// Python's abspath, long_path and short_path give it, each also with `/`
    /// and with doubled `\`, as a `repr` writes it) put as `<fixtures>`.
    pub fn scrub(text: &str) -> String {
        use dfv_engine::paths::{abspath, long_path, short_path};
        let out = abspath(&dir());
        let three: Vec<String> =
            [out.clone(), long_path(&out), short_path(&out)].iter().map(|p| p.to_string_lossy().into_owned()).collect();
        let mut forms: Vec<String> = three.clone();
        forms.extend(three.iter().map(|f| f.replace('\\', "/")));
        forms.extend(three.iter().map(|f| f.replace('\\', r"\\")));
        forms.sort_by_key(|f| std::cmp::Reverse(f.len()));
        forms.dedup();
        let mut text = text.to_string();
        for form in &forms {
            text = text.replace(form.as_str(), "<fixtures>");
        }
        text
    }

    pub fn expect(name: &str) -> Json {
        let path = dir().join(format!("{name}.expect.json"));
        let text = fs::read_to_string(&path).unwrap_or_else(|e| {
            panic!(r"{} ({e}): run .venv\Scripts\python.exe native\dfv_engine\tests\fixtures\make.py", path.display())
        });
        let mut e = Parser::parse(&text);
        if let (false, Json::Map(m)) = (cfg!(windows), &mut e) {
            if let Some(Json::Str(said)) = m.get_mut("error") {
                *said = as_elsewhere(said);
            }
        }
        e
    }

    /// What Python said on Windows, as the engine says it on the other
    /// systems: a path (as `repr` writes it) has `/`, and there is no reader of Windows'.
    fn as_elsewhere(said: &str) -> String {
        let said = said.replace(r"<fixtures>\\", "<fixtures>/");
        said.split('\n').filter(|l| !l.starts_with("  Windows codecs: ")).collect::<Vec<_>>().join("\n")
    }

    /// Every fixture whose name starts with one of `prefixes`, checked
    /// against the digest make.py recorded.
    pub fn named(prefixes: &[&str]) -> Vec<(String, Json)> {
        let dir = dir();
        let mut out = Vec::new();
        for entry in fs::read_dir(&dir).unwrap_or_else(|e| panic!("no fixtures in {} ({e})", dir.display())) {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            if name.ends_with(".expect.json") || name.ends_with(".rgb") || !prefixes.iter().any(|p| name.starts_with(p)) {
                continue;
            }
            if !dir.join(format!("{name}.expect.json")).exists() {
                continue;
            }
            let e = expect(&name);
            let data = fs::read(dir.join(&name)).unwrap();
            assert_eq!(e.at("file_sha256").str(), Some(sha256(&data).as_str()), "{name}: fixture changed since make.py");
            out.push((name, e));
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// A TIFF of make.py's with ZSTD inside, as one with LERC: tag 259 says 34887.
    pub fn said_to_be_lerc(zstd: &[u8]) -> Vec<u8> {
        let mut data = zstd.to_vec();
        let entry = |value: u16| [&[3, 1, 3, 0, 1, 0, 0, 0][..], &value.to_le_bytes()].concat();
        let at = data.windows(10).position(|w| w == entry(50000)).expect("ZSTD inside");
        data[at..at + 10].copy_from_slice(&entry(34887));
        data
    }

    pub fn load(path: &Path, budget: Budget) -> Result<(Store, Vec<u8>, Outcome), Error> {
        let store = Store::open(path, budget)?;
        let (mut frame, outcome) = store.load_frame()?;
        let px = frame.rows().to_vec();
        Ok((store, px, outcome))
    }

    /// How a fixture must come out.
    pub enum Want {
        /// As Python: the error text, or the pixels within `tolerance` levels
        /// (0: exact) and every fact.
        Python { tolerance: u8 },
        /// As Python, for a picture of inks brought to RGB by a profile: the
        /// pixels within `INKS`, and where Python warns of the profile the
        /// engine does too, in words of its own (`colour::cmyk::SAID`).
        Inks,
        /// A variety this version does not read (PHASE5_DESIGN 4.10): the
        /// dropped-kind message for Python's kind, final, whatever Python did.
        Dropped,
        /// Python's error and error type, with the readers' words left out:
        /// the engine's decoder is another, whose words are its own
        /// (PHASE5_DESIGN 4.9: OpenEXR, JPEG XR, an icon's PNG).
        Headline,
    }

    /// The native `how` for Python's, where the engine names its reader
    /// another way on purpose (PHASE5_DESIGN 4.1 "Names"; bench/engine_compare.py's
    /// HOW_MAP).
    pub fn native_how(py: &str) -> &str {
        match py {
            "WEBP via libvips" => "WebP",
            "AVIF via imagecodecs" => "AVIF",
            "SGI via Pillow" => "SGI via this viewer's reader",
            "SUN via Pillow" => "Sun raster via this viewer's reader",
            "MSP via Pillow" => "MSP via this viewer's reader",
            "DCX via Pillow" => "DCX via this viewer's reader",
            "XBM via Pillow" => "XBM via this viewer's reader",
            "XPM via Pillow" => "XPM via this viewer's reader",
            "ICNS via Pillow" => "ICNS via this viewer's reader",
            "BLP via Pillow" => "BLP via this viewer's reader",
            "IM via Pillow" => "IM via this viewer's reader",
            "PCD via Pillow" => "Photo CD via this viewer's reader",
            other => other,
        }
    }

    /// `native_how`, for what `ours` says: who reads a JPEG XR goes by the
    /// CPUs (PHASE6_DESIGN 5.3 rule 3), not by Python's choice.
    fn how_of<'a>(kind: Kind, py: &'a str, ours: &'a str) -> &'a str {
        let known = ["JPEG XR via jxr-native", "JPEG XR via Windows codecs"];
        if kind == Kind::JpegXr && py.starts_with("JPEG XR via ") && known.contains(&ours) { ours } else { native_how(py) }
    }

    /// One fixture against what Python made of it (panics where it differs).
    /// Returns the largest pixel difference.
    pub fn check(name: &str, e: &Json, kind: Kind, want: Want) -> u8 {
        let path = dir().join(name);
        let tolerance = match want {
            Want::Dropped => {
                let err = load(&path, PLENTY).err().unwrap_or_else(|| panic!("{name} opened, but its variety is dropped"));
                assert!(err.final_, "{name}: {err}");
                assert_eq!(err.kind, dfv_engine::ErrorKind::Unreadable, "{name}: {err}");
                assert!(err.reason.contains(dfv_engine::messages::DROPPED_WORDS), "{name}: {err}");
                if let Some(display) = Kind::ALL.iter().find(|k| Some(k.as_str()) == e.at("kind").str()).and_then(|k| k.display_name()) {
                    assert!(err.reason.starts_with(&format!("This {display} file ")), "{name}: {err}");
                }
                return 0;
            }
            Want::Headline => {
                assert_eq!(e.at("kind").str(), Some(kind.as_str()), "{name}: Python's kind");
                let text = e.at("error").str().unwrap_or_else(|| panic!("{name}: Python read it"));
                let err = load(&path, PLENTY).err().unwrap_or_else(|| panic!("{name} opened"));
                let head = |t: &str| t.split(dfv_engine::messages::READERS_SAID).next().unwrap().to_string();
                assert_eq!(head(&scrub(&err.to_string())), head(text), "{name}: error text");
                assert_eq!(Some(err.kind.python_name()), e.at("error_type").str(), "{name}: error type");
                return 0;
            }
            Want::Python { tolerance } => tolerance,
            Want::Inks => INKS,
        };
        let inks = matches!(want, Want::Inks);
        // (Of the kinds that Pillow reads, Python knows only that.)
        let theirs = e.at("kind").str();
        assert!(theirs == Some(kind.as_str()) || theirs == Some("pillow"), "{name}: Python's kind {theirs:?}");
        if let Some(text) = e.at("error").str() {
            let err = match e.at("error_at").str() {
                Some("open") => Store::open(&path, PLENTY).err().unwrap_or_else(|| panic!("{name} opened")),
                Some("load") => {
                    let store = Store::open(&path, PLENTY).unwrap_or_else(|err| panic!("{name}: {err}"));
                    assert_eq!(store.header().how, native_how(e.at("how").str().unwrap()), "{name}: how");
                    store.load_frame().err().unwrap_or_else(|| panic!("{name} loaded"))
                }
                other => panic!("{name}: error at {other:?}"),
            };
            // Python's str(exc): the reason and, for an Unreadable, what the readers said.
            assert_eq!(scrub(&err.to_string()), text, "{name}: error text");
            assert_eq!(Some(err.kind.python_name()), e.at("error_type").str(), "{name}: error type");
            return 0;
        }
        let (store, px, outcome) = load(&path, PLENTY).unwrap_or_else(|err| panic!("{name}: {err}"));
        let h = store.header();
        let how = how_of(kind, e.at("how").str().unwrap(), &outcome.how);
        // Python's `how` is the store's after the load. `_load_again` sets it
        // to the reader that took over (a GIF libvips opened and Pillow read
        // whole: the P5-6 review); the header keeps the reader that opened
        // the file, and the outcome names the other (compared below).
        if outcome.how == h.how {
            assert_eq!(h.how, how, "{name}: how");
        }
        if let Some(turn) = e.at("turn").num() {
            assert_eq!(h.turn as f64, turn, "{name}: turn");
        }
        let mut warning = e.at("warning").str().map(|s| s.to_string());
        if inks {
            assert!(how.ends_with(" via libvips"), "{name}: {how} knows no profiles of inks");
            let said = |w: &str| SAID.iter().any(|s| w == dfv_engine::messages::damaged_read(s));
            // (What libvips logs of a profile has that word in it, each time.)
            if warning.as_deref().is_some_and(|w| w.contains("profile")) && outcome.warning.as_deref().is_some_and(said) {
                warning = outcome.warning.clone();
            }
        }
        assert_eq!(outcome, Outcome { warning: warning.clone(), how: how.into(), rows: h.height }, "{name}");
        let n = |k: &str| e.at(k).num().unwrap_or_else(|| panic!("{name}: {k}"));
        assert_eq!((h.width as f64, h.height as f64), (n("width"), n("height")), "{name}: size");
        // (Pillow says 8 of a colour PPM with more, and so did Python.)
        let bits = if name == "pnm_p6_1000.ppm" { 16.0 } else { n("bits") };
        assert_eq!(h.bits as f64, bits, "{name}: bits");
        assert_eq!(&Json::Bool(h.grey), e.at("grey"), "{name}: grey");
        // (Python doesn't read a JPEG XR's, which jxrlib writes as 96 unless told.)
        if kind != Kind::JpegXr {
            assert_eq!(h.ppi, e.at("ppi").num(), "{name}: ppi");
        }
        assert_eq!(h.icc.as_ref().map_or(0, |i| i.len()) as f64, n("icc_len"), "{name}: icc length");
        assert_eq!(h.icc.as_deref().map(sha256).as_deref(), e.at("icc_sha256").str(), "{name}: icc");
        assert_eq!(&Json::Bool(h.streamable), e.at("streamable"), "{name}: streamable");
        assert_eq!((h.kind, h.top), (kind, 0), "{name}");
        assert_eq!(h.band_h as f64, n("band_h"), "{name}: band_h");
        let status = store.status();
        assert_eq!(status.bands() as f64, n("bands_done"), "{name}: bands");
        assert!((0..status.bands()).all(|b| status.band_done(b)), "{name}: bands done");
        assert_eq!(status.warning(), warning, "{name}: status warning");
        let want = fs::read(dir().join(format!("{name}.rgb"))).unwrap();
        assert_eq!(px.len(), want.len(), "{name}: frame size");
        let worst = px.iter().zip(&want).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
        if worst > tolerance && !(cfg!(target_arch = "aarch64") && name == BY_THE_CPU) {
            let first = px.iter().zip(&want).position(|(a, b)| a.abs_diff(*b) > tolerance).unwrap();
            panic!(
                "{name}: differs from Python's pixels by up to {worst}, first at byte {first} (row {}): {} against {}",
                first / (h.width as usize * 3),
                px[first],
                want[first]
            );
        }
        if inks {
            let off = px.iter().zip(&want).filter(|(a, b)| a != b).count();
            println!("{name}: {worst} level at most, {:.1} % of the samples", off as f64 * 100.0 / want.len() as f64);
        }
        worst
    }

    /// Check every fixture of `list` and name every one that differs.
    pub fn check_all(list: &[(String, Json)], kind: Kind, want: impl Fn(&str) -> Want) -> Vec<String> {
        let mut failed = Vec::new();
        let mut read = Vec::new();
        for (name, e) in list {
            let w = want(name);
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| check(name, e, kind, w)));
            match result {
                Ok(_) => read.push(name.clone()),
                Err(p) => failed.push(format!(
                    "{name}: {}",
                    p.downcast_ref::<String>().cloned().or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default()
                )),
            }
        }
        assert!(failed.is_empty(), "{} fixtures differ from Python:\n{}", failed.len(), failed.join("\n"));
        read
    }
}
