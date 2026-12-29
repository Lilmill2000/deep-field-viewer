//! T9: the JPEG header walk, plan and facts (design §5.1, Appendix D) against
//! the Python engine.
//!
//! - Every JPEG fixture written by `tests/fixtures/make.py` (into
//!   `native/target/fixtures/`): `read_plan`'s acceptance and every number it
//!   gives, against `jpeg_parallel.read_plan`'s dump in `<name>.expect.json`;
//!   and the header facts (turn, ppi, icc, size, grey) against what
//!   `imaging.ImageStore` reported, i.e. libvips' answers.
//! - Hand-built headers for each refusal.
//! - T10: every JPEG fixture opened and loaded through `Store` (the
//!   whole-file reader, zune-jpeg, or for files with restart markers the
//!   parallel path): pixels within 2 levels of Python's `.rgb`, the facts,
//!   the damage rules and the files left for later.
//! - T11: the restart-marker parallel path: pieces against zune's
//!   whole-file decode, the damaged DRI files and their roads, `by_rows`,
//!   turned DRI files.
//!
//! Run `.venv\Scripts\python.exe native\dfv_engine\tests\fixtures\make.py`
//! first; the fixture test fails if the folder is missing.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use dfv_engine::jpeg::segments::{read_header, read_header_loose, read_plan, Refusal, WalkError};

// -- A small JSON reader (the crate has no JSON dependency) -----------------------

#[derive(Clone, Debug, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    List(Vec<Json>),
    Map(BTreeMap<String, Json>),
}

impl Json {
    fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Map(m) => m.get(key),
            _ => None,
        }
    }
    fn at(&self, key: &str) -> &Json {
        self.get(key).unwrap_or_else(|| panic!("no key {key:?}"))
    }
    fn num(&self) -> Option<f64> {
        match self {
            Json::Num(n) => Some(*n),
            _ => None,
        }
    }
    fn str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }
    fn is_null(&self) -> bool {
        matches!(self, Json::Null)
    }
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
}

impl Parser<'_> {
    fn parse(text: &str) -> Json {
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

#[test]
fn json_reader_reads_what_make_py_writes() {
    let j = Parser::parse(r#"{"a": [1, -2.5e1, true, false, null], "b": "x\"é😀", "c": {}}"#);
    assert_eq!(j.at("a"), &Json::List(vec![Json::Num(1.0), Json::Num(-25.0), Json::Bool(true), Json::Bool(false), Json::Null]));
    assert_eq!(j.at("b").str(), Some("x\"\u{e9}\u{1F600}"));
    assert_eq!(j.at("c"), &Json::Map(BTreeMap::new()));
}

// -- SHA-256 (FIPS 180-4), for the profiles' digests ------------------------------

fn sha256(data: &[u8]) -> String {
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

#[test]
fn sha256_known_answers() {
    assert_eq!(sha256(b""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
    assert_eq!(sha256(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    assert_eq!(
        sha256(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

// -- The fixtures ---------------------------------------------------------------

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("target").join("fixtures")
}

/// The rare kinds' fixtures (12-bit, lossless, arithmetic-coded,
/// hierarchical, two components; P5-7) and the subsampled ones with a scan for
/// each component, checked by `tests/jpeg_rare.rs`.
fn rare_fixture(name: &str) -> bool {
    let rare = ["jpeg_arith", "jpeg_lossless", "jpeg_12bit", "jpeg_two_components", "jpeg_sof", "jpeg_cmyk", "jpeg_scans_42", "jpeg_scans_440", "jpeg_between"];
    rare.iter().any(|p| name.starts_with(p))
}

/// Every fixture that starts like a JPEG, with its expectations.
fn jpeg_fixtures() -> Vec<(String, Vec<u8>, Json)> {
    let dir = fixtures();
    let names = fs::read_dir(&dir).unwrap_or_else(|e| {
        panic!(
            "no fixtures in {} ({e}): run .venv\\Scripts\\python.exe native\\dfv_engine\\tests\\fixtures\\make.py",
            dir.display()
        )
    });
    let mut out = Vec::new();
    for entry in names {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        if name.ends_with(".expect.json") || name.ends_with(".rgb") || name == "index.json" {
            continue;
        }
        let expect = dir.join(format!("{name}.expect.json"));
        if !expect.exists() {
            continue;
        }
        let data = fs::read(dir.join(&name)).unwrap();
        if !data.starts_with(b"\xff\xd8\xff") {
            continue;
        }
        let e = Parser::parse(&fs::read_to_string(expect).unwrap());
        assert_eq!(e.at("file_sha256").str(), Some(sha256(&data).as_str()), "{name}: fixture changed since make.py");
        if e.at("kind").str() == Some("jpegls") {
            continue; // JPEG-LS starts like a JPEG (tests/jls.rs)
        }
        out.push((name, data, e));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

#[test]
fn read_plan_matches_python_on_every_jpeg_fixture() {
    let all = jpeg_fixtures();
    assert!(all.len() >= 40, "only {} JPEG fixtures", all.len());
    let mut accepted = 0;
    for (name, data, e) in &all {
        let py = e.get("read_plan").unwrap_or_else(|| panic!("{name}: no read_plan in expect.json"));
        let ours = read_plan(data);
        if py.is_null() {
            assert!(ours.is_err(), "{name}: Python refuses, the engine accepts {ours:?}");
            continue;
        }
        let plan = ours.unwrap_or_else(|r| panic!("{name}: Python accepts, the engine refuses: {}", r.words()));
        accepted += 1;
        let n = |k: &str| py.at(k).num().unwrap_or_else(|| panic!("{name}: {k} not a number"));
        assert_eq!(plan.width as f64, n("width"), "{name}: width");
        assert_eq!(plan.height as f64, n("height"), "{name}: height");
        assert_eq!(plan.bands as f64, n("bands"), "{name}: bands");
        assert_eq!(Some(plan.subsampling), py.at("subsampling").str(), "{name}: subsampling");
        assert_eq!(plan.seg_h as f64, n("seg_h"), "{name}: seg_h");
        assert_eq!(&Json::Bool(plan.context), py.at("context"), "{name}: context");
        assert_eq!(plan.restart as f64, n("restart_interval"), "{name}: restart_interval");
        assert_eq!(plan.intervals as f64, n("intervals"), "{name}: intervals");
        assert_eq!(plan.unit_intervals as f64, n("_unit_intervals"), "{name}: _unit_intervals");
        assert_eq!(plan.hpos as f64, n("_hpos"), "{name}: _hpos");
        assert_eq!(plan.scan as f64, n("_scan"), "{name}: _scan");
        assert_eq!(plan.mcus as f64, n("_mcus"), "{name}: _mcus");
        assert_eq!(plan.blocks as f64, n("_blocks"), "{name}: _blocks");
        assert_eq!(Some(hex(&plan.head).as_str()), py.at("_head_hex").str(), "{name}: _head");
        // The height really sits at hpos in the kept header.
        assert_eq!(u16::from_be_bytes([plan.head[plan.hpos], plan.head[plan.hpos + 1]]) as u32, plan.height);
        // read_header gives the same plan.
        assert_eq!(read_header(data).unwrap().plan.as_ref(), Ok(&plan), "{name}");
    }
    assert!(accepted >= 20, "only {accepted} fixtures with a plan");
}

/// Whether Python read the file with an array reader at open (`_plan_array`:
/// libvips refused its header), whose facts are that reader's, not libvips'
/// (`tests/jpeg_rare.rs` checks those files).
fn read_by_array_reader(e: &Json) -> bool {
    e.at("streamable") == &Json::Bool(false)
        && matches!(e.at("how").str(), Some("JPEG via imagecodecs" | "JPEG via Pillow"))
}

#[test]
fn header_facts_match_python_on_every_jpeg_fixture() {
    let mut compared = 0;
    for (name, data, e) in &jpeg_fixtures() {
        if !e.at("error").is_null() {
            continue; // nothing to compare: Python opened nothing
        }
        if read_by_array_reader(e) {
            continue;
        }
        let h = read_header(data).or_else(|_| read_header_loose(data)).unwrap_or_else(|w| panic!("{name}: Python opened it, the walk says {w}"));
        let f = &h.facts;
        assert_eq!(f.turn as f64, e.at("turn").num().unwrap(), "{name}: turn");
        assert_eq!(f.ppi, e.at("ppi").num(), "{name}: ppi");
        let icc_len = f.icc.as_ref().map_or(0, |p| p.len());
        assert_eq!(icc_len as f64, e.at("icc_len").num().unwrap(), "{name}: icc length");
        assert_eq!(f.icc.as_deref().map(sha256).as_deref(), e.at("icc_sha256").str(), "{name}: icc");
        let (w, ht) = h.upright_size().unwrap_or_else(|| panic!("{name}: no frame"));
        assert_eq!((w as f64, ht as f64), (e.at("width").num().unwrap(), e.at("height").num().unwrap()), "{name}: size");
        assert_eq!(&Json::Bool(h.grey().unwrap()), e.at("grey"), "{name}: grey");
        compared += 1;
    }
    assert!(compared >= 40, "only {compared} fixtures compared");
}

#[test]
fn the_fixtures_libvips_disagrees_with_read_plan_on() {
    // The cases the design names (§5.1), where read_plan's own facts are not
    // what the Python engine shows; the engine follows libvips.
    let dir = fixtures();
    let facts = |name: &str| read_header(&fs::read(dir.join(name)).unwrap()).unwrap().facts;
    let profile = facts("hdr_icc_gap.jpg").icc.unwrap();
    assert_eq!(profile.len(), 164); // chunk 1 only (read_plan: None)
    assert_eq!(facts("hdr_icc_out_of_order.jpg").icc.unwrap().len(), 492);
    assert_eq!(facts("hdr_icc_bad_count.jpg").icc.unwrap().len(), 492);
    assert_eq!(facts("hdr_exif_cm.jpg").ppi, Some(72.0)); // no YResolution (read_plan: 299.72)
    assert_eq!(facts("hdr_jfif_unit0_72.jpg").ppi, Some(72.0));
    assert_eq!(facts("hdr_jfif_unit2_118.jpg").ppi, Some(299.72));
    assert_eq!(facts("jpeg_444.jpg").ppi, Some(72.0)); // nothing recorded (read_plan: None)
    let twice = facts("hdr_exif_twice.jpg");
    assert_eq!((twice.turn, twice.ppi), (6, Some(72.0)));
    assert_eq!(facts("hdr_adobe_transform0.jpg").adobe_transform, Some(0));
    assert_eq!(facts("jpeg_444.jpg").adobe_transform, None);
}

// -- Hand-built refusals ------------------------------------------------------------

fn seg(marker: u8, payload: &[u8]) -> Vec<u8> {
    let mut v = vec![0xFF, marker];
    v.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
    v.extend_from_slice(payload);
    v
}

fn sof(marker: u8, precision: u8, w: u16, h: u16, comps: &[(u8, u8)]) -> Vec<u8> {
    let mut p = vec![precision];
    p.extend_from_slice(&h.to_be_bytes());
    p.extend_from_slice(&w.to_be_bytes());
    p.push(comps.len() as u8);
    for (i, &(hs, vs)) in comps.iter().enumerate() {
        p.extend_from_slice(&[i as u8 + 1, hs << 4 | vs, 0]);
    }
    seg(marker, &p)
}

fn sos(n: u8, tail: [u8; 3]) -> Vec<u8> {
    let mut p = vec![n];
    for i in 0..n {
        p.extend_from_slice(&[i + 1, 0x00]);
    }
    p.extend_from_slice(&tail);
    seg(0xDA, &p)
}

fn dri(n: u16) -> Vec<u8> {
    seg(0xDD, &n.to_be_bytes())
}

const SEQ: [u8; 3] = [0x00, 0x3F, 0x00];
const RGB420: [(u8, u8); 3] = [(2, 2), (1, 1), (1, 1)];

fn file(segs: &[Vec<u8>]) -> Vec<u8> {
    let mut v = vec![0xFF, 0xD8];
    v.extend_from_slice(&seg(0xE0, b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0"));
    v.extend_from_slice(&seg(0xDB, &[0; 65]));
    for s in segs {
        v.extend_from_slice(s);
    }
    v.extend_from_slice(&[0x55; 64]);
    v.extend_from_slice(&[0xFF, 0xD9]);
    v
}

/// 1450 x 550, 4:2:0, a restart every 5 MCU rows (as dri_420_r5.jpg).
fn good() -> Vec<Vec<u8>> {
    vec![sof(0xC0, 8, 1450, 550, &RGB420), seg(0xC4, &[0; 17]), dri(455), sos(3, SEQ)]
}

#[test]
fn a_good_header_is_planned() {
    let plan = read_plan(&file(&good())).unwrap();
    assert_eq!((plan.width, plan.height, plan.bands), (1450, 550, 3));
    assert_eq!((plan.seg_h, plan.intervals, plan.context), (80, 7, true));
    assert_eq!((plan.per_row, plan.mcu_rows, plan.unit_rows, plan.unit_intervals), (91, 35, 5, 1));
    assert_eq!(plan.subsampling, "420");
    assert_eq!((plan.mcus, plan.blocks), (91 * 35, 91 * 35 * 6));
    // _head: SOI, JFIF, DQT, SOF0, DHT, DRI, SOS; the height 5 bytes into SOF0.
    assert_eq!(plan.hpos, 2 + 18 + 69 + 5);
    assert_eq!(plan.head.len(), 2 + 18 + 69 + 19 + 21 + 6 + 14);
    assert_eq!(plan.scan, plan.head.len());
    // SOF1 (extended sequential) is accepted too.
    let mut s = good();
    s[0] = sof(0xC1, 8, 1450, 550, &RGB420);
    assert!(read_plan(&file(&s)).is_ok());
    // Fill bytes before a marker do not reach the kept header.
    let mut f = file(&good());
    f.splice(2..2, [0xFF, 0xFF]);
    assert_eq!(read_plan(&f).unwrap().head, plan.head);
    assert_eq!(read_plan(&f).unwrap().scan, plan.scan + 2);
}

fn refusal(segs: &[Vec<u8>]) -> Refusal {
    read_plan(&file(segs)).unwrap_err()
}

#[test]
fn no_dri_is_refused() {
    let mut s = good();
    s.remove(2);
    assert_eq!(refusal(&s), Refusal::NoRestart);
    s.insert(2, dri(0));
    assert_eq!(refusal(&s), Refusal::NoRestart);
    s[2] = seg(0xDD, &[1]);
    assert_eq!(refusal(&s), Refusal::ShortRestart);
    // The header is still read for the whole-file path.
    let h = read_header(&file(&s)).unwrap();
    assert_eq!(h.frame.unwrap().width, 1450);
    assert_eq!(h.restart, None);
}

#[test]
fn progressive_is_refused() {
    let mut s = good();
    s[0] = sof(0xC2, 8, 1450, 550, &RGB420);
    assert_eq!(refusal(&s), Refusal::OtherFrame(0xC2));
    assert_eq!(Refusal::OtherFrame(0xC2).words(), "progressive");
    let h = read_header(&file(&s)).unwrap();
    assert_eq!(h.frame.as_ref().unwrap().sof, 0xC2);
    assert_eq!(h.restart, Some(455));
    // Lossless and arithmetic-coded frames too; DHT, JPG and DAC are not frames.
    for m in [0xC3, 0xC5, 0xC6, 0xC7, 0xC9, 0xCA, 0xCB, 0xCD, 0xCE, 0xCF] {
        s[0] = sof(m, 8, 1450, 550, &RGB420);
        assert_eq!(refusal(&s), Refusal::OtherFrame(m));
    }
    let mut s = good();
    s.insert(1, seg(0xCC, &[0; 2]));
    s.insert(1, seg(0xC8, &[0; 2]));
    assert!(read_plan(&file(&s)).is_ok());
    // A second baseline frame.
    let mut s = good();
    s.insert(1, sof(0xC0, 8, 1450, 550, &RGB420));
    assert_eq!(refusal(&s), Refusal::TwoFrames);
    // No frame at all.
    let mut s = good();
    s.remove(0);
    assert_eq!(refusal(&s), Refusal::NoFrame);
}

#[test]
fn four_components_are_refused() {
    let mut s = good();
    s[0] = sof(0xC0, 8, 1450, 550, &[(1, 1); 4]);
    s[3] = sos(4, SEQ);
    assert_eq!(refusal(&s), Refusal::Components(4));
    s[0] = sof(0xC0, 8, 1450, 550, &[(1, 1); 2]);
    s[3] = sos(2, SEQ);
    assert_eq!(refusal(&s), Refusal::Components(2));
    let mut s = good();
    s[0] = sof(0xC0, 8, 1450, 550, &[(1, 1); 4]);
    assert_eq!(read_header(&file(&s)).unwrap().frame.unwrap().bands, 4);
}

#[test]
fn twelve_bit_is_refused() {
    let mut s = good();
    s[0] = sof(0xC1, 12, 1450, 550, &RGB420);
    assert_eq!(refusal(&s), Refusal::Precision(12));
    assert_eq!(Refusal::Precision(12).words(), "12-bit");
    assert_eq!(read_header(&file(&s)).unwrap().frame.unwrap().precision, 12);
}

#[test]
fn bad_scan_tail_is_refused() {
    let mut s = good();
    s[3] = sos(3, [0x00, 0x3F, 0x01]);
    assert_eq!(refusal(&s), Refusal::ScanTail);
    s[3] = sos(3, [0x01, 0x3F, 0x00]);
    assert_eq!(refusal(&s), Refusal::ScanTail);
    s[3] = sos(3, [0x00, 0x05, 0x00]);
    assert_eq!(refusal(&s), Refusal::ScanTail);
    // A scan without every component, or too short for them.
    s[3] = sos(1, SEQ);
    assert_eq!(refusal(&s), Refusal::ShortScan);
    s[3] = seg(0xDA, &[1, 1, 0, 2, 0, 3, 0, 0x00, 0x3F, 0x00]);
    assert_eq!(refusal(&s), Refusal::ScanComponents);
}

#[test]
fn the_other_refusals() {
    let with_frame = |f: Vec<u8>| {
        let mut s = good();
        s[0] = f;
        refusal(&s)
    };
    assert_eq!(with_frame(seg(0xC0, &[8, 0, 1, 0, 1])), Refusal::ShortFrame);
    assert_eq!(with_frame(seg(0xC0, &[8, 0, 1, 0, 1, 3, 1, 0x22, 0])), Refusal::ShortFrame);
    assert_eq!(with_frame(sof(0xC0, 8, 0, 550, &RGB420)), Refusal::NoSize);
    assert_eq!(with_frame(sof(0xC0, 8, 1450, 0, &RGB420)), Refusal::NoSize);
    assert_eq!(with_frame(sof(0xC0, 8, 1450, 550, &[(3, 1), (1, 1), (1, 1)])), Refusal::Sampling);
    assert_eq!(with_frame(sof(0xC0, 8, 1450, 550, &[(2, 2), (1, 0), (1, 1)])), Refusal::Sampling);
    // One component counts as 1x1 whatever it says.
    let mut s = good();
    s[0] = sof(0xC0, 8, 1450, 550, &[(3, 0)]);
    s[2] = dri(182 * 4); // 182 MCUs of 8 x 8 a row
    s[3] = sos(1, SEQ);
    let p = read_plan(&file(&s)).unwrap();
    assert_eq!((p.sampling.clone(), p.seg_h, p.context, p.subsampling), (vec![(1, 1)], 32, false, "444"));
    // One interval, or rows that decode alone too far apart.
    let mut s = good();
    s[2] = dri(91 * 35);
    assert_eq!(refusal(&s), Refusal::OneInterval);
    s[2] = dri(36); // lines up with a row end every 36 rows of 16 = 576 >= 550
    assert_eq!(refusal(&s), Refusal::SegmentWholePicture);
    s[0] = sof(0xC0, 8, 16, 65000, &RGB420);
    s[2] = dri(257); // 257 MCU rows of 16 = 4112 rows
    assert_eq!(refusal(&s), Refusal::SegmentTooTall);
    s[2] = dri(256);
    assert_eq!(read_plan(&file(&s)).unwrap().seg_h, 4096);
    // A restart in the middle of a row: rows line up every 7 intervals (dri_midrow_b7).
    let mut s = good();
    s[2] = dri(7);
    let p = read_plan(&file(&s)).unwrap();
    assert_eq!((p.unit_rows, p.unit_intervals, p.seg_h, p.intervals), (1, 13, 16, 455));
}

#[test]
fn walk_failures_refuse_the_plan_and_the_header() {
    let f = file(&good());
    let scan = read_plan(&f).unwrap().scan;
    // Cut inside the header.
    assert_eq!(read_plan(&f[..scan - 3]).unwrap_err(), Refusal::Header(WalkError::CutShort));
    assert_eq!(read_header(&f[..scan - 3]).unwrap_err(), WalkError::CutShort);
    // A byte that is not FF where a marker should be.
    let mut d = f.clone();
    d[2 + 18] = 0x00;
    assert_eq!(read_plan(&d).unwrap_err(), Refusal::Header(WalkError::Damaged));
    // EOI before a scan.
    let mut e = vec![0xFF, 0xD8];
    e.extend_from_slice(&seg(0xDB, &[0; 65]));
    e.extend_from_slice(&[0xFF, 0xD9, 0, 0]);
    assert_eq!(read_header(&e).unwrap_err(), WalkError::NoImageData);
    // Not starting FF D8 FF.
    assert_eq!(read_plan(b"\xff\xd8\x00\x01\x02\x03").unwrap_err(), Refusal::NotJpeg);
    assert_eq!(read_header(b"GIF89a").unwrap_err(), WalkError::NotJpeg);
}

// -- T10: the whole-file reader (zune-jpeg) through Store ----------------------------

mod whole {
    use super::*;
    use dfv_engine::jpeg::segments::read_header;
    use dfv_engine::jpeg::whole::HOW;
    use dfv_engine::messages;
    use dfv_engine::sink::upright_at;
    use dfv_engine::{Budget, ErrorKind, Kind, Outcome, Store};
    use std::path::Path;

    const PLENTY: Budget = Budget { ram: 64 << 30, workers: 8 };

    /// Damaged fixtures libjpeg reads through without a warning, where the
    /// engine's Huffman check (design rule 1) gives `DAMAGED_PART`.
    const DAMAGED_NO_PY_WARNING: [&str; 2] = ["jpeg_noise_420_zeroed.jpg", "jpeg_noise_420_garbage.jpg"];

    /// Open and load `path` into a frame: the store, the pixels and the outcome.
    fn load(path: &Path) -> Result<(Store, Vec<u8>, Outcome), dfv_engine::Error> {
        let store = Store::open(path, PLENTY)?;
        let (mut frame, outcome) = store.load_frame()?;
        let px = frame.rows().to_vec();
        Ok((store, px, outcome))
    }

    fn max_diff(a: &[u8], b: &[u8]) -> u8 {
        assert_eq!(a.len(), b.len());
        a.iter().zip(b).map(|(x, y)| x.abs_diff(*y)).max().unwrap_or(0)
    }

    fn rgb(name: &str) -> Vec<u8> {
        fs::read(fixtures().join(format!("{name}.rgb"))).unwrap()
    }

    /// A scratch folder of this test's own, emptied first.
    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dfv_t10_{tag}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Every fixture Python read without a warning (baseline 4:4:4, 4:2:2,
    /// 4:2:0, grey, progressive, turned, odd headers, and the DRI files, which
    /// the parallel path reads, T11): within 2 levels of Python's pixels, with
    /// the same `how` (libvips' becomes zune-jpeg's, design §7), size, turn,
    /// facts and bands.
    #[test]
    fn pixels_within_2_levels_of_python() {
        let dir = fixtures();
        let mut worst: BTreeMap<String, u8> = BTreeMap::new();
        let mut names = Vec::new();
        for (name, data, e) in &jpeg_fixtures() {
            if !e.at("error").is_null() || !e.at("warning").is_null() {
                continue;
            }
            if DAMAGED_NO_PY_WARNING.contains(&name.as_str()) {
                continue; // the engine warns: damaged_baseline_noise_is_pythons_above_the_damage
            }
            let py_how = e.at("how").str().unwrap();
            if rare_fixture(name) {
                continue; // the rare kinds (tests/jpeg_rare.rs)
            }
            let (store, px, outcome) = load(&dir.join(name)).unwrap_or_else(|err| panic!("{name}: {err}"));
            let h = store.header();
            // libvips' reader becomes zune-jpeg (design §7); the parallel path keeps its name.
            let how = match py_how {
                "JPEG via libvips" => HOW,
                "parallel JPEG" => dfv_engine::jpeg::parallel::HOW,
                other => panic!("{name}: {other}"),
            };
            assert_eq!(h.how, how, "{name}");
            assert_eq!(outcome, Outcome { warning: None, how: how.into(), rows: h.height }, "{name}");
            let n = |k: &str| e.at(k).num().unwrap_or_else(|| panic!("{name}: {k}"));
            assert_eq!((h.width as f64, h.height as f64), (n("width"), n("height")), "{name}: size");
            assert_eq!(h.turn as f64, n("turn"), "{name}: turn");
            assert_eq!(h.bits as f64, n("bits"), "{name}: bits");
            assert_eq!(&Json::Bool(h.grey), e.at("grey"), "{name}: grey");
            assert_eq!(h.ppi, e.at("ppi").num(), "{name}: ppi");
            assert_eq!(h.icc.as_deref().map(sha256).as_deref(), e.at("icc_sha256").str(), "{name}: icc");
            assert_eq!(&Json::Bool(h.streamable), e.at("streamable"), "{name}: streamable");
            assert_eq!((h.kind, h.top), (Kind::Jpeg, 0), "{name}");
            let status = store.status();
            assert_eq!(h.band_h as f64, n("band_h"), "{name}: band_h");
            assert_eq!(status.bands() as f64, n("bands_done"), "{name}: bands");
            assert!((0..status.bands()).all(|b| status.band_done(b)), "{name}: bands done");
            assert_eq!(status.version(), status.bands() as u64 + 1, "{name}: version");
            assert!(status.error().is_none() && status.warning().is_none(), "{name}");
            let want = rgb(name);
            assert_eq!(px.len(), want.len(), "{name}: frame size");
            let d = max_diff(&px, &want);
            assert!(d <= 2, "{name}: {d} levels from Python's pixels");
            // By subsampling, for the record (design §11: measure per subsampling).
            let f = read_header(data).unwrap();
            let sub = match f.frame.as_ref().unwrap().sampling[..] {
                _ if f.grey() == Some(true) => "grey".to_string(),
                [(1, 1), (1, 1), (1, 1)] => "444".into(),
                [(2, 1), (1, 1), (1, 1)] => "422".into(),
                [(2, 2), (1, 1), (1, 1)] => "420".into(),
                ref other => format!("{other:?}"),
            };
            let at = worst.entry(sub).or_insert(0);
            *at = (*at).max(d);
            names.push(name.clone());
        }
        println!("largest difference by subsampling: {worst:?}");
        assert!(names.len() >= 35, "only {} fixtures read", names.len());
        for must in ["jpeg_444.jpg", "jpeg_422.jpg", "jpeg_420.jpg", "jpeg_grey.jpg", "jpeg_progressive.jpg", "jpeg_turn6.jpg"] {
            assert!(names.iter().any(|n| n == must), "{must} was not compared");
        }
        // With libjpeg's own IDCT and colour conversion (the vendored zune),
        // only chroma upsampling can still differ, by a level: pictures
        // without subsampled colour come out exactly as Python's.
        assert_eq!(worst.get("444"), Some(&0), "{worst:?}");
        assert_eq!(worst.get("grey"), Some(&0), "{worst:?}");
    }

    /// Files cut at 60 % (tests/test_warnings.py:54-81): no error, the
    /// DAMAGED_PART warning, the upright shape, and the rows above the cut
    /// as Python has them.
    #[test]
    fn cut_files_warn_damaged_part() {
        let dir = fixtures();
        for turn in [1u8, 3, 6, 8] {
            let name = format!("jpeg_turn{turn}_cut60.jpg");
            let e = Parser::parse(&fs::read_to_string(dir.join(format!("{name}.expect.json"))).unwrap());
            assert_eq!(e.at("warning").str(), Some(messages::DAMAGED_PART), "{name}: the fixture");
            let (store, px, outcome) = load(&dir.join(&name)).unwrap_or_else(|err| panic!("{name}: {err}"));
            let h = store.header();
            assert_eq!(outcome.warning.as_deref(), Some(messages::DAMAGED_PART), "{name}");
            assert_eq!(store.status().warning().as_deref(), Some(messages::DAMAGED_PART), "{name}");
            assert!(store.status().error().is_none(), "{name}");
            assert_eq!(outcome.how, HOW, "{name}");
            assert_eq!(h.turn, turn, "{name}");
            let (w, ht) = (e.at("width").num().unwrap() as u32, e.at("height").num().unwrap() as u32);
            assert_eq!((h.width, h.height), (w, ht), "{name}: upright size");
            assert_eq!((w, ht), if turn >= 5 { (301, 419) } else { (419, 301) }, "{name}");
            // Stored rows 0..160 (of 301) come before the cut: within 2 levels.
            let (sw, sh) = h.stored_size();
            let want = rgb(&name);
            for y in 0..160 {
                for x in 0..sw {
                    let (uy, ux) = upright_at(turn, y, x, sw, sh);
                    let at = (uy as usize * w as usize + ux as usize) * 3;
                    let d = max_diff(&px[at..at + 3], &want[at..at + 3]);
                    assert!(d <= 2, "{name}: stored ({y}, {x}) is {d} levels off");
                }
            }
        }
    }

    /// Files zune decodes alone (progressive; damaged) whose width and height
    /// are even but not a whole number of MCUs: the subsampled colour ends
    /// part-way into the MCU padding, and the last column and row must be
    /// libjpeg's (the last real chroma sample repeated), within 2 levels of
    /// Python's pixels, as the rest of the frame. zune's own upsampling read
    /// the padding and put them up to 27 levels off.
    #[test]
    fn even_sizes_keep_libjpeg_edges() {
        let dir = fixtures();
        let edges = |name: &str, px: &[u8], want: &[u8], w: usize, rows: std::ops::Range<usize>, last_row: bool| {
            let at = |x: usize, y: usize| (y * w + x) * 3;
            for y in rows.clone() {
                let d = max_diff(&px[at(w - 1, y)..at(w - 1, y) + 3], &want[at(w - 1, y)..at(w - 1, y) + 3]);
                assert!(d <= 2, "{name}: last column, row {y}: {d} levels off");
            }
            if last_row {
                let y = rows.end - 1;
                let d = max_diff(&px[at(0, y)..at(0, y + 1)], &want[at(0, y)..at(0, y + 1)]);
                assert!(d <= 2, "{name}: last row: {d} levels off");
            }
        };
        for name in ["jpeg_progressive_420_even.jpg", "jpeg_progressive_422_even.jpg"] {
            let (store, px, outcome) = load(&dir.join(name)).unwrap_or_else(|err| panic!("{name}: {err}"));
            let h = store.header();
            assert_eq!((h.width, h.height), (200, 130), "{name}");
            assert_eq!(outcome, Outcome { warning: None, how: HOW.into(), rows: 130 }, "{name}");
            let want = rgb(name);
            assert_eq!(px.len(), want.len(), "{name}");
            edges(name, &px, &want, 200, 0..130, true);
            assert!(max_diff(&px, &want) <= 2, "{name}");
        }
        // Damaged: zune alone, and the rows above the cut as Python has them.
        let name = "jpeg_420_even_cut60.jpg";
        let e = Parser::parse(&fs::read_to_string(dir.join(format!("{name}.expect.json"))).unwrap());
        assert_eq!(e.at("warning").str(), Some(messages::DAMAGED_PART), "{name}: the fixture");
        let (store, px, outcome) = load(&dir.join(name)).unwrap_or_else(|err| panic!("{name}: {err}"));
        assert_eq!(outcome.warning.as_deref(), Some(messages::DAMAGED_PART), "{name}");
        assert_eq!((store.header().width, store.header().height, outcome.how.as_str()), (200, 130, HOW), "{name}");
        let want = rgb(name);
        edges(name, &px, &want, 200, 0..48, false);
        assert!(max_diff(&px[..200 * 48 * 3], &want[..200 * 48 * 3]) <= 2, "{name}: rows above the cut");
    }

    /// Progressive files with subsampled colour, of random noise: zune's own
    /// upsampling put them up to 46 levels off Python's pixels, all over the
    /// frame, with no warning. zune's coefficients finished by the two-stage
    /// decoder's stage two (libjpeg's IDCT, upsampling and conversion) give
    /// Python's pixels exactly, with workers or without, and a file whose
    /// end marker is missing is drawn as libjpeg draws it, with the warning.
    #[test]
    fn progressive_subsampled_noise_is_libjpegs() {
        use dfv_engine::jpeg::two_stage::decode_progressive;
        use std::sync::atomic::AtomicI32;
        let dir = fixtures();
        let never = AtomicI32::new(0);
        for name in ["jpeg_progressive_noise_420.jpg", "jpeg_progressive_noise_422.jpg"] {
            let e = Parser::parse(&fs::read_to_string(dir.join(format!("{name}.expect.json"))).unwrap());
            assert_eq!((e.at("how").str(), e.at("warning")), (Some("JPEG via libvips"), &Json::Null), "{name}");
            let (store, px, outcome) = load(&dir.join(name)).unwrap_or_else(|err| panic!("{name}: {err}"));
            assert_eq!((store.header().width, store.header().height), (301, 203), "{name}");
            assert_eq!(outcome, Outcome { warning: None, how: HOW.into(), rows: 203 }, "{name}");
            let want = rgb(name);
            assert_eq!(max_diff(&px, &want), 0, "{name}: levels from Python's pixels");
            // The decoder itself, on one thread and on the pool.
            let data = fs::read(dir.join(name)).unwrap();
            for workers in [1, 8] {
                let mut out = vec![0u8; 301 * 203 * 3];
                assert!(decode_progressive(&data, 301, 203, &mut out, &never, workers).unwrap(), "{name}");
                assert_eq!(max_diff(&out, &want), 0, "{name}: {workers} workers");
            }
            // Cancelled: an error, never a picture.
            let mut out = vec![0u8; 301 * 203 * 3];
            let cancel = AtomicI32::new(1);
            let err = decode_progressive(&data, 301, 203, &mut out, &cancel, 8).unwrap_err();
            assert_eq!(err.kind, ErrorKind::Cancelled, "{name}");
            // The wrong size: not taken.
            assert!(!decode_progressive(&data, 300, 203, &mut out[..300 * 203 * 3], &never, 8).unwrap());
        }
        // Frames zune gets exactly by itself are left to it: baseline,
        // progressive 4:4:4 (none of these fixtures) and grey, and anything
        // not a JPEG.
        for name in ["jpeg_420.jpg", "jpeg_444.jpg", "jpeg_grey.jpg"] {
            let data = fs::read(dir.join(name)).unwrap();
            let mut out = vec![0u8; 419 * 301 * 3];
            assert!(!decode_progressive(&data, 419, 301, &mut out, &never, 8).unwrap(), "{name}");
        }
        assert!(!decode_progressive(b"not a jpeg", 1, 1, &mut [0; 3], &never, 8).unwrap());
        // No end marker: damage, drawn as libjpeg draws it.
        let name = "jpeg_progressive_noise_420_no_eoi.jpg";
        let e = Parser::parse(&fs::read_to_string(dir.join(format!("{name}.expect.json"))).unwrap());
        assert_eq!(e.at("warning").str(), Some(messages::DAMAGED_PART), "{name}: the fixture");
        let (_, px, outcome) = load(&dir.join(name)).unwrap_or_else(|err| panic!("{name}: {err}"));
        assert_eq!(outcome.warning.as_deref(), Some(messages::DAMAGED_PART), "{name}");
        assert_eq!(max_diff(&px, &rgb(name)), 0, "{name}");
    }

    /// A stop is asked for before every row of blocks, in each scan and in what
    /// comes after (P6-N4). Whenever it comes, the decode ends there.
    #[test]
    fn a_stop_ends_a_decode_at_the_next_row_of_blocks() {
        use std::cell::Cell;
        use zune_jpeg::zune_core::bytestream::ZCursor;
        use zune_jpeg::{dfv::STOPPED, JpegDecoder};
        for name in ["jpeg_progressive.jpg", "jpeg_progressive_422_even.jpg", "jpeg_420.jpg", "jpeg_grey.jpg"] {
            let data = fs::read(fixtures().join(name)).unwrap();
            let scans = data.windows(2).filter(|m| m == b"\xFF\xDA").count();
            // What it ended with, and how often it asked; a stop from the `at`th time on.
            let run = |whole: bool, at: usize| {
                let mut decoder = JpegDecoder::new(ZCursor::new(&data[..]));
                decoder.decode_headers().unwrap();
                let (_, h) = decoder.dimensions().unwrap();
                let asked = Cell::new(0);
                let stop = || {
                    asked.set(asked.get() + 1);
                    asked.get() > at
                };
                let ended = if whole {
                    decoder.dfv_decode_into_unless(&mut vec![0; decoder.output_buffer_size().unwrap()], &stop)
                } else {
                    decoder.dfv_progressive_coefficients_looking(&mut |_, _| {}, &stop).map(|_| ())
                };
                (ended.err().map(|e| e.to_string()), asked.get(), h.div_ceil(16) * scans)
            };
            for whole in [true, false] {
                if !whole && scans == 1 {
                    continue;
                }
                let (ended, asked, least) = run(whole, usize::MAX);
                assert!(ended.is_none() && asked >= least, "{name}: {ended:?}, asked {asked} times of {least}");
                for at in (0..asked).step_by(1 + asked / 50) {
                    let (ended, asked, _) = run(whole, at);
                    assert_eq!(ended, Some(STOPPED.to_string()), "{name}, {at}");
                    assert!(asked <= at + 2, "{name}: {asked} for {at}");
                }
            }
        }
    }

    /// How long a load of DFV_FILE goes on after a cancel, at five places.
    #[test]
    #[ignore = "a measurement"]
    fn measure_a_cancel() {
        use std::time::{Duration, Instant};
        let path = PathBuf::from(std::env::var_os("DFV_FILE").expect("DFV_FILE"));
        let budget = Budget { workers: dfv_engine::budget::worker_count(), ..PLENTY };
        let middle = |mut v: Vec<f64>| {
            v.sort_by(f64::total_cmp);
            v[v.len() / 2]
        };
        let load = |after: Option<Duration>| {
            let store = Store::open(&path, budget).unwrap();
            let frame = store.frame().unwrap();
            let started = Instant::now();
            let told = std::thread::scope(|s| {
                let told = after.map(|after| {
                    let status = store.status();
                    s.spawn(move || {
                        std::thread::sleep(after);
                        status.cancel();
                        Instant::now()
                    })
                });
                let _ = store.load(&frame); // (May be done first, with little left to do: 0 ms.)
                let back = Instant::now();
                told.map_or(back - started, |t| back.saturating_duration_since(t.join().unwrap()))
            });
            told.as_secs_f64() * 1e3
        };
        let whole = middle((0..5).map(|_| load(None)).collect());
        for tenth in [1, 3, 5, 7, 9] {
            let after = Duration::from_secs_f64(whole / 1e4 * tenth as f64);
            println!("{whole:.0} ms; cancelled at {tenth}0%: back {:.1} ms later", middle((0..9).map(|_| load(Some(after))).collect()));
        }
    }

    /// Baseline 4:2:0 random noise, 300 x 203 (an even width that is not a
    /// whole number of MCUs), without restart markers, clean and damaged in
    /// the middle (200 bytes zeroed; 40 bytes of 0x55). Python (libjpeg)
    /// reads all three without a warning; its damaged pictures leave the
    /// clean one only at row 95. The two stages refuse the damaged scans,
    /// and a load with one worker never uses them, so zune draws these
    /// alone: before 0f10a77 (zune's edges) its last column was up to 34
    /// levels off in every row, far above the damage. Above the damage the
    /// pixels must be within 2 levels of Python's (GATE1 1.4, items 2 and
    /// 13), with workers and without. The damaged files keep the engine's
    /// damage warning (design rule 1: the Huffman check finds what libjpeg
    /// reads past).
    #[test]
    fn damaged_baseline_noise_is_pythons_above_the_damage() {
        let dir = fixtures();
        let clean = rgb("jpeg_noise_420.jpg");
        let above = 300 * 88 * 3; // MCU rows 0-4 and the context row below them
        for (name, warning) in [
            ("jpeg_noise_420.jpg", None),
            ("jpeg_noise_420_zeroed.jpg", Some(messages::DAMAGED_PART)),
            ("jpeg_noise_420_garbage.jpg", Some(messages::DAMAGED_PART)),
        ] {
            let e = Parser::parse(&fs::read_to_string(dir.join(format!("{name}.expect.json"))).unwrap());
            assert_eq!((e.at("how").str(), e.at("warning")), (Some("JPEG via libvips"), &Json::Null), "{name}");
            let want = rgb(name);
            assert_eq!(max_diff(&want[..above], &clean[..above]), 0, "{name}: Python above the damage");
            for workers in [8, 1] {
                let store = Store::open(&dir.join(name), Budget { ram: 64 << 30, workers })
                    .unwrap_or_else(|err| panic!("{name}: {err}"));
                let (mut frame, outcome) = store.load_frame().unwrap_or_else(|err| panic!("{name}: {err}"));
                let px = frame.rows().to_vec();
                let h = store.header();
                assert_eq!((h.width, h.height, h.how.as_str()), (300, 203, HOW), "{name}");
                assert_eq!(
                    outcome,
                    Outcome { warning: warning.map(String::from), how: HOW.into(), rows: 203 },
                    "{name}: {workers} workers"
                );
                assert_eq!(px.len(), want.len(), "{name}");
                let d = max_diff(&px[..above], &want[..above]);
                assert!(d <= 2, "{name}, {workers} workers: {d} levels from Python's pixels above the damage");
                if warning.is_none() {
                    // The whole frame; the two stages (workers) are libjpeg's exactly.
                    let d = max_diff(&px, &want);
                    assert!(d <= if workers > 1 { 0 } else { 2 }, "{name}, {workers} workers: {d} levels off");
                }
            }
        }
    }

    /// CMYK and 12-bit files, and a header nothing reads, are Python's now
    /// (P5-7, `tests/jpeg_rare.rs`), with `_unreadable("jpeg")`'s text for
    /// the last.
    #[test]
    fn rare_kinds_need_no_fallback() {
        let dir = fixtures();
        let (store, _, outcome) = load(&dir.join("jpeg_cmyk.jpg")).unwrap();
        assert_eq!((store.header().how.as_str(), outcome.how.as_str()), ("JPEG via libvips", "JPEG via libvips"));
        let (store, _, outcome) = load(&dir.join("jpeg_12bit.jpg")).unwrap();
        assert_eq!((store.header().how.as_str(), outcome.how.as_str()), ("JPEG via libvips", "JPEG via imagecodecs"));
        let e = Store::open(&dir.join("garbage.jpg"), PLENTY).err().unwrap();
        assert_eq!((e.kind, e.final_), (ErrorKind::Unreadable, true));
        assert_eq!(e.reason, messages::unreadable_kind(Some("JPEG")));
    }

    fn write(dir: &Path, name: &str, data: &[u8]) -> PathBuf {
        let p = dir.join(name);
        fs::write(&p, data).unwrap();
        p
    }

    /// The scan data of a baseline fixture: (head end = scan start, EOI position).
    fn scan_of(data: &[u8]) -> (usize, usize) {
        let scan = read_header(data).unwrap().scan;
        assert_eq!(&data[data.len() - 2..], b"\xff\xd9");
        (scan, data.len() - 2)
    }

    /// The damage rules of design §5.1 on hand-damaged copies of fixtures.
    #[test]
    fn damage_rules() {
        let dir = fixtures();
        let tmp = scratch("damage");
        let base = fs::read(dir.join("jpeg_444.jpg")).unwrap();
        let base_rgb = rgb("jpeg_444.jpg");
        let prog = fs::read(dir.join("jpeg_progressive.jpg")).unwrap();
        let prog_rgb = rgb("jpeg_progressive.jpg");
        let (scan, eoi) = scan_of(&base);

        // The check itself: the intact scan is clean; one interval for the whole scan.
        let mcus = 53 * 38; // 419 x 301 in 8 x 8 MCUs
        assert_eq!(dfv_core::api::jpeg_check(&base[..scan], &base[scan..eoi], mcus, mcus as u64).unwrap(), 0);

        // Rule 2: only the end marker missing: every pixel there, and the warning.
        let p = write(&tmp, "no_eoi.jpg", &base[..eoi]);
        let (_, px, o) = load(&p).unwrap();
        assert_eq!(o.warning.as_deref(), Some(messages::DAMAGED_PART));
        assert_eq!(max_diff(&px, &base_rgb), 0);
        // ... and for a progressive file, whose last scan is the one that counts.
        let p = write(&tmp, "prog_no_eoi.jpg", &prog[..prog.len() - 2]);
        let (_, px, o) = load(&p).unwrap();
        assert_eq!(o.warning.as_deref(), Some(messages::DAMAGED_PART));
        assert!(max_diff(&px, &prog_rgb) <= 2);
        // Bytes after the end marker are not damage.
        let mut extra = base.clone();
        extra.extend_from_slice(b"some bytes after the end");
        let (_, px, o) = load(&write(&tmp, "after_end.jpg", &extra)).unwrap();
        assert_eq!((o.warning, max_diff(&px, &base_rgb)), (None, 0));

        // Rule 1: 40 bytes taken out of the middle of the scan. The end
        // marker is still there; the Huffman check finds the scan too short.
        let mid = scan + (eoi - scan) / 2;
        let mut cut = base[..mid].to_vec();
        cut.extend_from_slice(&base[mid + 40..]);
        assert!(dfv_core::api::jpeg_check(&cut[..scan], &cut[scan..cut.len() - 2], mcus, mcus as u64).unwrap() > 0);
        let (store, _, o) = load(&write(&tmp, "hole.jpg", &cut)).unwrap();
        assert_eq!(o.warning.as_deref(), Some(messages::DAMAGED_PART));
        assert_eq!(store.status().warning().as_deref(), Some(messages::DAMAGED_PART));

        // Rule 3: zune gives up. The second scan of the progressive file
        // asks for coefficients 0..70 (Se past 63): opened fine, the load is
        // `_damaged` with zune's words.
        let sos: Vec<usize> = (2..prog.len() - 1).filter(|&i| prog[i] == 0xFF && prog[i + 1] == 0xDA).collect();
        assert!(sos.len() >= 2);
        let mut bad = prog.clone();
        let n = bad[sos[1] + 4] as usize;
        bad[sos[1] + 5 + 2 * n + 1] = 70;
        let store = Store::open(&write(&tmp, "se70.jpg", &bad), PLENTY).unwrap();
        let e = store.load_frame().err().unwrap();
        assert_eq!(e.kind, ErrorKind::Damaged);
        assert_eq!(
            e.reason,
            messages::damaged_said("Error parsing SOS Segment. Reason:Invalid Se parameter 70, range should be 0-63")
        );
        assert_eq!(store.status().error().unwrap().reason, e.reason);
        assert!(store.status().done());
        let _ = fs::remove_dir_all(&tmp);
    }

    /// A picture stored turned is decoded into a frame of its own first,
    /// which counts against the memory share (design §4.4, §10.7): too
    /// little gives the "unpacked whole" TooBig; the same picture upright fits.
    #[test]
    fn a_turned_picture_needs_room_for_two_frames() {
        let dir = fixtures();
        // 419 x 301 x 3 = 378,357 bytes; its levels about 504 KB: they fit in
        // 0.6 x 1 MB, but not two frames.
        let tight = Budget { ram: 1_000_000, workers: 4 };
        let e = Store::open(&dir.join("jpeg_turn6.jpg"), tight).err().unwrap();
        assert_eq!(e.kind, ErrorKind::TooBig);
        assert_eq!(e.reason, messages::unpacked_whole(301, 419, 378_357.0, 600_000.0 - 378_357.0));
        assert!(e.reason.starts_with("This picture is 301 x 419 px, and its kind of file has to be unpacked whole"));
        let store = Store::open(&dir.join("jpeg_444.jpg"), tight).unwrap();
        assert_eq!(store.header().turn, 1);
        let (mut frame, _) = store.load_frame().unwrap();
        assert_eq!(max_diff(frame.rows(), &rgb("jpeg_444.jpg")), 0);
    }

    /// The coefficients of a progressive picture are told besides the plan's
    /// memory: 6 bytes a pixel, less where the colours have fewer. (So are any
    /// other's between the stages: all of a picture as low as these.)
    #[test]
    fn a_progressive_picture_tells_what_it_holds() {
        for (name, a_pixel) in [("jpeg_444.jpg", 6), ("jpeg_progressive.jpg", 3), ("jpeg_progressive_422_even.jpg", 4)] {
            let store = Store::open(&fixtures().join(name), PLENTY).unwrap();
            let h = store.header();
            let whole = h.width.next_multiple_of(16) as u64 * h.height.next_multiple_of(16) as u64 * a_pixel;
            let least = h.width as u64 * h.height as u64 * a_pixel;
            assert!((least..=whole).contains(&store.holds()), "{name}: {}", store.holds());
            assert_eq!((store.scratch(), store.tasks()), (0, 1));
        }
    }

    /// A turned picture loaded into a sink that is not a Frame is refused
    /// (design §3.2); an upright one is put row by row into any sink.
    #[test]
    fn sinks_other_than_a_frame() {
        use std::sync::Mutex;
        struct Collect(Mutex<Vec<u8>>);
        impl dfv_engine::RowSink for Collect {
            fn put(&self, y0: u32, rows: &[u8], stride: usize) -> Result<(), dfv_engine::Error> {
                assert_eq!((y0, stride), (0, 419 * 3));
                self.0.lock().unwrap().extend_from_slice(rows);
                Ok(())
            }
        }
        let dir = fixtures();
        let store = Store::open(&dir.join("jpeg_420.jpg"), PLENTY).unwrap();
        let sink = Collect(Mutex::new(Vec::new()));
        store.load(&sink).unwrap();
        let got = sink.0.into_inner().unwrap();
        assert!(max_diff(&got, &rgb("jpeg_420.jpg")) <= 2);
        let store = Store::open(&dir.join("jpeg_turn6.jpg"), PLENTY).unwrap();
        let e = store.load(&Collect(Mutex::new(Vec::new()))).err().unwrap();
        assert_eq!(e.kind, ErrorKind::Internal);
    }
}

// -- T11: the restart-marker parallel path ----------------------------------------------

mod parallel {
    use super::*;
    use dfv_engine::jpeg::parallel::{decode_rows, locate, locate_part, HOW};
    use dfv_engine::jpeg::whole::HOW as WHOLE_HOW;
    use dfv_engine::jpeg::{two_stage, whole};
    use dfv_engine::messages;
    use dfv_engine::sink::upright_at;
    use dfv_engine::{Budget, ErrorKind, Outcome, Store};
    use std::path::Path;
    use std::sync::atomic::AtomicI32;

    /// The whole file decoded at once, as stored: libjpeg's pixels, by the two
    /// stages (by zune those they don't take, which have nothing to upsample).
    fn decode_stored(data: &[u8]) -> Result<(u32, u32, Vec<u8>), dfv_engine::Error> {
        match two_stage::decode_stored(data, two_stage::BAND_H, two_stage::SLOTS)? {
            Some(picture) => Ok(picture),
            None => whole::decode_stored(data),
        }
    }

    const PLENTY: Budget = Budget { ram: 64 << 30, workers: 8 };

    fn load(path: &Path) -> Result<(Store, Vec<u8>, Outcome), dfv_engine::Error> {
        let store = Store::open(path, PLENTY)?;
        let (mut frame, outcome) = store.load_frame()?;
        let px = frame.rows().to_vec();
        Ok((store, px, outcome))
    }

    fn rgb(name: &str) -> Vec<u8> {
        fs::read(fixtures().join(format!("{name}.rgb"))).unwrap()
    }

    fn max_diff(a: &[u8], b: &[u8]) -> u8 {
        assert_eq!(a.len(), b.len());
        a.iter().zip(b).map(|(x, y)| x.abs_diff(*y)).max().unwrap_or(0)
    }

    /// The fixtures Python read with its parallel path and no warning.
    fn clean_dri() -> Vec<(String, Vec<u8>, Json)> {
        jpeg_fixtures()
            .into_iter()
            .filter(|(_, _, e)| e.get("how").and_then(|h| h.str()) == Some("parallel JPEG") && e.at("warning").is_null())
            .collect()
    }

    /// `upright` (the loaded frame) against `stored` (the whole-file
    /// decode as stored): every pixel equal where turning puts it.
    fn equal_turned(name: &str, upright: &[u8], stored: &[u8], turn: u8, sw: u32, sh: u32) {
        let (uw, _) = if turn >= 5 { (sh, sw) } else { (sw, sh) };
        for y in 0..sh {
            for x in 0..sw {
                let (uy, ux) = upright_at(turn, y, x, sw, sh);
                let u = (uy as usize * uw as usize + ux as usize) * 3;
                let s = (y as usize * sw as usize + x as usize) * 3;
                assert_eq!(&upright[u..u + 3], &stored[s..s + 3], "{name}: stored pixel ({y}, {x})");
            }
        }
    }

    /// Every DRI fixture: `parallel JPEG`, Python's bands (`lcm(seg_h, 128)`,
    /// or 128 with `by_rows`), within 2 levels of Python's pixels, and
    /// exactly the whole-file decode of the same file (turned upright).
    #[test]
    fn dri_fixtures_read_in_parallel() {
        let dir = fixtures();
        let mut names = Vec::new();
        for (name, data, e) in &clean_dri() {
            let (store, px, outcome) = load(&dir.join(name)).unwrap_or_else(|err| panic!("{name}: {err}"));
            let h = store.header();
            assert_eq!(outcome, Outcome { warning: None, how: HOW.into(), rows: h.height }, "{name}");
            assert_eq!(h.how, HOW, "{name}");
            let n = |k: &str| e.at(k).num().unwrap_or_else(|| panic!("{name}: {k}"));
            assert_eq!((h.width as f64, h.height as f64, h.turn as f64), (n("width"), n("height"), n("turn")), "{name}");
            assert_eq!(h.band_h as f64, n("band_h"), "{name}: band_h");
            let status = store.status();
            assert_eq!(status.bands() as f64, n("bands_done"), "{name}: bands");
            assert!((0..status.bands()).all(|b| status.band_done(b)), "{name}: bands done");
            assert_eq!(status.version(), status.bands() as u64 + 1, "{name}: version");
            assert_eq!(status.progress(), 1.0, "{name}");
            assert!(status.error().is_none() && status.warning().is_none(), "{name}");
            let d = max_diff(&px, &rgb(name));
            assert!(d <= 2, "{name}: {d} levels from Python's pixels");
            let (sw, sh, z) = decode_stored(data).unwrap();
            assert_eq!((sw, sh), h.stored_size(), "{name}");
            if h.turn == 1 {
                assert!(px == z, "{name}: not the whole-file decode");
            } else {
                equal_turned(name, &px, &z, h.turn, sw, sh);
            }
            names.push(name.clone());
        }
        println!("read in parallel: {names:?}");
        for must in [
            "dfv_420.jpg", "dfv_444.jpg", "dfv_big.jpg", "dri_420_r5.jpg", "dri_420_r33.jpg", "dri_grey_r4.jpg",
            "dri_midrow_b7.jpg", "dri_turn1.jpg", "dri_turn2.jpg", "dri_turn3.jpg", "dri_turn4.jpg", "dri_turn5.jpg",
            "dri_turn6.jpg", "dri_turn7.jpg", "dri_turn8.jpg", "hdr_adobe_transform0.jpg",
        ] {
            assert!(names.iter().any(|x| x == must), "{must} was not read");
        }
    }

    /// Runs of rows decoded alone (every unit, runs of 3 units, bands, the
    /// whole picture; packed and with a wider stride) equal the decode of
    /// the whole file, byte for byte: the context units give the upsampler
    /// what it has in the whole file (design §5.1 VERIFY; risk table §11).
    #[test]
    fn pieces_equal_the_whole_decode() {
        let never = AtomicI32::new(0);
        let mut seen = Vec::new();
        for (name, data, _) in &clean_dri() {
            let plan = read_plan(data).unwrap();
            let loc = locate(&plan, data, 4, &never).unwrap().unwrap_or_else(|| panic!("{name}: markers not found"));
            assert_eq!(loc.starts.len() as u64, plan.intervals, "{name}");
            let (w, h, z) = decode_stored(data).unwrap();
            assert_eq!((w, h), (plan.width, plan.height), "{name}");
            let row = w as usize * 3;
            let seg = plan.seg_h;
            for run in [seg, 3 * seg, seg * (128 / seg).max(1), h.div_ceil(seg) * seg] {
                for wide in [0usize, 7] {
                    let stride = row + wide;
                    let mut y0 = 0;
                    while y0 < h {
                        let y1 = h.min(y0 + run);
                        let n = (y1 - y0) as usize;
                        let mut out = vec![0xEEu8; n * stride];
                        let hit = decode_rows(&plan, &loc, data, y0, y1, &mut out, stride).unwrap();
                        assert!(!hit, "{name}: rows {y0}-{y1} damaged");
                        for i in 0..n {
                            let got = &out[i * stride..i * stride + row];
                            let want = &z[(y0 as usize + i) * row..(y0 as usize + i + 1) * row];
                            assert!(got == want, "{name}: row {} (run {y0}-{y1}, {run} rows) differs", y0 as usize + i);
                        }
                        y0 = y1;
                    }
                }
            }
            seen.push(format!("{name} {} seg_h {}", plan.subsampling, seg));
        }
        println!("{seen:?}");
        assert!(seen.iter().filter(|s| s.contains(" 420 ")).count() >= 4, "{seen:?}");
    }

    /// Samplings no fixture has, made by libjpeg's `cjpeg` of noise, with
    /// restart markers: libjpeg-turbo's pixels to the bit on any number of
    /// workers (zune's upsampling put the narrow one 30 levels off). And a
    /// progressive file whose blue difference is the largest: zune can't read
    /// that layout, and it was refused as damaged until P6-N3a.
    #[test]
    fn odd_samplings_are_libjpegs() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("jpeg_streams");
        for (name, size, how, want) in [
            ("rst_422.jpg", (45, 70), HOW, "4b49155931d68d5a74fba39903fd40e50ebd136afb737b80ce0a9f4c38f59c53"),
            ("rst_440.jpg", (45, 70), HOW, "93224e6d252577c01577bb7ab250ac5c117f5f5a71cfa1fd8df6c0175c3fbfa9"),
            ("rst_420_two.jpg", (45, 150), HOW, "f16978567985706ce20a4cf87bb11f20f1a7b95034ba1399507805f2020ec2a8"),
            ("rst_420_narrow.jpg", (4, 23), HOW, "733b533be0d9802ac94bebe8ff49674c47b8c33d50df0f9cda43874eaa48dbef"),
            ("rst_cb_full.jpg", (16, 70), HOW, "7ced57184575d318e6b29c1e00153c6a6452ffa3416f546cc16e8d840e39b7f1"),
            ("prog_cb_full.jpg", (29, 34), WHOLE_HOW, "b1444acedbeae4074a8158264bf5d2e9159c96b685db708a819f6a7842af7574"),
        ] {
            for workers in [1, 2, 8] {
                let store = Store::open(&dir.join(name), Budget { ram: 64 << 30, workers }).unwrap();
                let (mut frame, outcome) = store.load_frame().unwrap_or_else(|e| panic!("{name}, {workers} workers: {e}"));
                assert_eq!((store.header().width, store.header().height), size, "{name}");
                assert_eq!((outcome.how.as_str(), outcome.warning), (how, None), "{name}, {workers} workers");
                assert_eq!(sha256(frame.rows()), want, "{name}: not libjpeg's pixels, {workers} workers");
            }
        }
    }

    /// 40 bytes deleted between restart markers 4 and 5 (`tests/test_png_jpeg_wiring.py:265-275`):
    /// the markers are all there, so the parallel path reads it, and the
    /// check finds the hit run: `parallel JPEG` with `DAMAGED_PART`. The
    /// rows above the hit run are Python's.
    #[test]
    fn a_hit_run_warns() {
        let name = "dri_hit40.jpg";
        let e = Parser::parse(&fs::read_to_string(fixtures().join(format!("{name}.expect.json"))).unwrap());
        assert_eq!(e.at("how").str(), Some("parallel JPEG"));
        assert_eq!(e.at("warning").str(), Some(messages::DAMAGED_PART));
        let (store, px, outcome) = load(&fixtures().join(name)).unwrap();
        assert!(store.status().error().is_none());
        assert_eq!(outcome.how, HOW, "the parallel path left the file");
        assert_eq!(outcome.warning.as_deref(), Some(messages::DAMAGED_PART));
        assert_eq!(store.status().warning().as_deref(), Some(messages::DAMAGED_PART));
        // seg_h 80: the 5th run (rows 320-400) is hit; the unit above it is
        // upsampled with the hit unit's first chroma row.
        let row = 1450 * 3;
        let want = rgb(name);
        let d = max_diff(&px[..304 * row], &want[..304 * row]);
        assert!(d <= 2, "{d} levels off above the hit run");
        // zune, like libjpeg, starts afresh at the next marker: the rows below
        // the hit run (and the unit under it, upsampled with its last row) are Python's too.
        let below = max_diff(&px[416 * row..], &want[416 * row..]);
        assert!(below <= 2, "{below} levels off below the hit run");
    }

    /// Cut at 60 %, and a restart marker turned into `FF 00`
    /// (`tests/test_png_jpeg_wiring.py:277-285`): the markers don't add up,
    /// so the whole-file reader reads it: `JPEG via zune-jpeg` with
    /// `DAMAGED_PART`, no error, the top as Python has it.
    #[test]
    fn markers_lost_or_cut_go_to_the_whole_file_reader() {
        let never = AtomicI32::new(0);
        // Both keep their first 4 runs of 80 rows whole; the last 16 rows of
        // them are upsampled with the damaged run's first chroma row.
        for (name, good_rows) in [("dri_cut60.jpg", 304usize), ("dri_lost_rst.jpg", 304)] {
            let data = fs::read(fixtures().join(name)).unwrap();
            let plan = read_plan(&data).unwrap();
            assert!(locate(&plan, &data, 4, &never).unwrap().is_none(), "{name}: located");
            let e = Parser::parse(&fs::read_to_string(fixtures().join(format!("{name}.expect.json"))).unwrap());
            assert_eq!(e.at("how").str(), Some("JPEG via libvips"), "{name}");
            assert_eq!(e.at("warning").str(), Some(messages::DAMAGED_PART), "{name}");
            let (store, px, outcome) = load(&fixtures().join(name)).unwrap_or_else(|err| panic!("{name}: {err}"));
            assert!(store.status().error().is_none(), "{name}");
            assert_eq!(outcome.how, WHOLE_HOW, "{name}");
            assert_eq!(outcome.warning.as_deref(), Some(messages::DAMAGED_PART), "{name}");
            assert_eq!(store.status().warning().as_deref(), Some(messages::DAMAGED_PART), "{name}");
            let status = store.status();
            assert!((0..status.bands()).all(|b| status.band_done(b)), "{name}");
            let row = 1450 * 3;
            let d = max_diff(&px[..good_rows * row], &rgb(name)[..good_rows * row]);
            assert!(d <= 2, "{name}: {d} levels off in the top {good_rows} rows");
            // What the `locate_part` road would keep, had zune given up.
            let part = locate_part(&plan, &data, 4, &never).unwrap().unwrap();
            assert_eq!(part.height, 320, "{name}");
        }
    }

    /// DFV's JPEG with 4000 random bytes in the middle (`tests/test_engine_repairs.py:124-143`):
    /// no error, `DAMAGED_PART`, every band done, and the rows above the
    /// damage as the undamaged file has them (more than a quarter of it).
    #[test]
    fn random_bytes_in_a_dfv_jpeg() {
        let (_, whole, o) = load(&fixtures().join("dfv_big.jpg")).unwrap();
        assert_eq!((o.how.as_str(), o.warning.as_deref()), (HOW, None));
        let (store, px, outcome) = load(&fixtures().join("dfv_random4000.jpg")).unwrap();
        assert!(store.status().error().is_none());
        assert_eq!(outcome.warning.as_deref(), Some(messages::DAMAGED_PART));
        let status = store.status();
        assert!((0..status.bands()).all(|b| status.band_done(b)));
        let (w, h) = (1500usize, 1200usize);
        let row = w * 3;
        let top = (0..h).find(|&y| px[y * row..(y + 1) * row] != whole[y * row..(y + 1) * row]).unwrap_or(h);
        assert!(h / 4 < top && top < h, "the first differing row is {top}");
        println!("dfv_random4000: {} ({:?}), rows 0-{top} as the whole file", outcome.how, outcome.warning);
    }

    /// Restart markers 33 MCU rows apart (seg_h 528): bands of
    /// `lcm(528, 128) = 4224` rows would be over 4096, so runs are the tasks
    /// and bands are 128 rows (`by_rows`, imaging.py:1163-1164, 1461-1486).
    #[test]
    fn by_rows_with_a_huge_restart_interval() {
        let name = "dri_420_r33.jpg";
        let data = fs::read(fixtures().join(name)).unwrap();
        let plan = read_plan(&data).unwrap();
        assert_eq!((plan.seg_h, plan.intervals, plan.context), (528, 2, true));
        let (store, px, outcome) = load(&fixtures().join(name)).unwrap();
        assert_eq!(outcome.how, HOW);
        assert_eq!(store.header().band_h, 128);
        assert_eq!(store.status().bands(), 5);
        assert!((0..5).all(|b| store.status().band_done(b)));
        assert!(max_diff(&px, &rgb(name)) <= 2);
        assert!(px == decode_stored(&data).unwrap().2);
        // Each band marked once (when the last run touching it was in), then the end.
        assert_eq!(store.status().version(), 6);
    }

    /// DRI files stored turned (EXIF 2-8): read in parallel into the frame
    /// through `Upright`, the upright size, every band done at the end.
    #[test]
    fn turned_dri_files() {
        for turn in 2u8..=8 {
            let name = format!("dri_turn{turn}.jpg");
            let data = fs::read(fixtures().join(&name)).unwrap();
            let (store, px, outcome) = load(&fixtures().join(&name)).unwrap();
            let h = store.header();
            assert_eq!((h.turn, outcome.how.as_str(), outcome.warning.as_deref()), (turn, HOW, None), "{name}");
            assert_eq!((h.width, h.height), if turn >= 5 { (550, 1450) } else { (1450, 550) }, "{name}");
            assert!((0..store.status().bands()).all(|b| store.status().band_done(b)), "{name}");
            assert!(max_diff(&px, &rgb(&name)) <= 2, "{name}");
            let (sw, sh, z) = decode_stored(&data).unwrap();
            equal_turned(&name, &px, &z, turn, sw, sh);
        }
    }

    /// A load cancelled before it starts: no error, no warning, no pixels.
    #[test]
    fn cancelled_before_the_start() {
        let store = Store::open(&fixtures().join("dfv_big.jpg"), PLENTY).unwrap();
        assert_eq!(store.header().how, HOW);
        store.status().cancel();
        let e = store.load_frame().err().unwrap();
        assert_eq!(e.kind, ErrorKind::Cancelled);
        assert!(store.status().done() && store.status().error().is_none() && store.status().load_seconds().is_none());
    }
}
