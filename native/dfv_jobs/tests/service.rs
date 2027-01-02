//! One picture as the server, the C library and the Explorer ask for it
//! (`dfv_jobs::service`): each option does what the command line's does, and each way
//! that it can go wrong has its code.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicI32;

use dfv_engine::fit::{Mode, Want};
use dfv_engine::sniff::RAW_EXTS;
use dfv_engine::{Budget, Kind, Store};
use dfv_jobs::ask::{Colour, Convert, Remove, Subsampling};
use dfv_jobs::convert::{convert, Who};
use dfv_jobs::options::{parse, Ask, Format, Route};
use dfv_jobs::service::{info, look, make, pixels, Code, Fault, Grant, Limits, Made, Pixels};
use dfv_jobs::trace::Trace;

#[allow(dead_code)]
#[path = "../../dfv_engine/tests/common/raws.rs"]
mod raws;

/// As in the programs: a refused request for memory is an error.
#[global_allocator]
static ALLOC: dfv_engine::sys::alloc::Alloc = dfv_engine::sys::alloc::Alloc;

static GO: AtomicI32 = AtomicI32::new(0);
const ANY: Limits = Limits { pixels: u64::MAX, out_pixels: u64::MAX };
const GB: u64 = 1 << 30;

/// A folder that goes with the test.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Folder {
        let dir = std::env::temp_dir().join(format!("dfv-jobs-service-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Folder(dir)
    }

    fn file(&self, name: &str, data: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, data).unwrap();
        path
    }

    /// A photo of a kind: smooth, with some noise.
    fn photo(&self, name: &str, w: u32, h: u32) -> PathBuf {
        self.file(name, &ppm(w, h))
    }

    /// `from` saved as `name`, as `query` says.
    fn made(&self, from: &Path, name: &str, query: &str) -> PathBuf {
        let out = self.0.join(name);
        run(from, &parse(Route::Convert, query).unwrap(), &out).unwrap();
        out
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn ppm(w: u32, h: u32) -> Vec<u8> {
    let mut file = format!("P6\n{w} {h}\n255\n").into_bytes();
    for (y, x) in (0..h).flat_map(|y| (0..w).map(move |x| (y, x))) {
        let noise = ((x * 7919 + y * 104_729).wrapping_mul(2_654_435_761) >> 29) as u8;
        file.extend([(x * 200 / w) as u8 + noise, (y * 200 / h) as u8 + noise, ((x + y) % 97) as u8 * 2]);
    }
    file
}

fn grant() -> Grant {
    Grant { memory: GB, threads: 2, beside: false }
}

fn run(input: &Path, ask: &Ask, out: &Path) -> Result<Made, Fault> {
    make(look(input, ask, &ANY, Budget { ram: GB, workers: 2 })?, out, grant(), &GO)
}

fn seen(input: &Path, ask: &Ask) -> Result<Pixels, Fault> {
    pixels(look(input, ask, &ANY, Budget { ram: GB, workers: 2 })?, grant(), &GO)
}

fn small(query: &str) -> Ask {
    parse(Route::Thumbnail, query).unwrap()
}

fn whole(query: &str) -> Ask {
    parse(Route::Convert, query).unwrap()
}

fn kind_of(path: &Path) -> Kind {
    dfv_engine::identify(path).unwrap().unwrap()
}

fn told(path: &Path) -> (u32, u32) {
    let h = Store::facts(path).unwrap();
    (h.width, h.height)
}

/// `jpeg` with an EXIF block that says it is stored turned.
fn turned(jpeg: &[u8], turn: u8) -> Vec<u8> {
    let mut exif = b"Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0".to_vec();
    exif.extend([turn, 0, 0, 0, 0, 0, 0, 0]);
    let mut out = jpeg[..2].to_vec();
    out.extend([0xFF, 0xE1, 0, exif.len() as u8 + 2]);
    out.extend(exif);
    out.extend(&jpeg[2..]);
    out
}

/// A TIFF of grey pages of these sizes, each of one shade.
fn tiff(pages: &[(u16, u16)]) -> Vec<u8> {
    let mut file = b"II*\0".to_vec();
    let mut next = file.len();
    file.extend([0; 4]);
    for (n, &(w, h)) in pages.iter().enumerate() {
        let at = file.len() as u32;
        file.resize(file.len() + (w as usize * h as usize).next_multiple_of(2), 40 * (n as u8 + 1));
        let ifd = file.len() as u32;
        file[next..next + 4].copy_from_slice(&ifd.to_le_bytes());
        let tags: [(u16, u16, u32); 8] =
            [(256, 3, w.into()), (257, 3, h.into()), (258, 3, 8), (259, 3, 1), (262, 3, 1), (273, 4, at), (278, 3, h.into()), (279, 4, w as u32 * h as u32)];
        file.extend((tags.len() as u16).to_le_bytes());
        for (tag, kind, value) in tags {
            file.extend([&tag.to_le_bytes()[..], &kind.to_le_bytes(), &1u32.to_le_bytes(), &value.to_le_bytes()].concat());
        }
        next = file.len();
        file.extend([0; 4]);
    }
    file
}

const DRAWING: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="30" height="20"><circle cx="11" cy="10" r="9" fill="#08f"/></svg>"##;
const COVERED: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="30"><path d="M0 0h40v30h-40z" fill="#fff"/><circle cx="20" cy="15" r="9" fill="#b30"/></svg>"##;

/// What `convert` of the command line makes of `input`, with these of its arguments.
fn by_command(input: &Path, out: &Path, format: &'static str, change: impl FnOnce(&mut Convert)) -> Vec<u8> {
    let mut c = Convert {
        input: input.into(),
        output: out.into(),
        format,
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
        testing: Default::default(),
    };
    change(&mut c);
    let done = convert(&c, Budget { ram: GB, workers: 2 }, None, Who::Alone { stop: &GO, join: &|| () }, None, &mut Trace::unread());
    assert!(done.saved.is_some(), "{}", done.said);
    std::fs::read(out).unwrap()
}

/// Every option does the same as on the command line.
#[test]
fn a_conversion_is_the_command_lines() {
    let d = Folder::new("same");
    let photo = d.photo("a.ppm", 301, 200);
    let drawing = d.file("a.svg", DRAWING);
    let jpeg = d.file("turned.jpg", &turned(&std::fs::read(d.made(&photo, "a.jpg", "format=jpeg")).unwrap(), 6));
    let pages = d.file("pages.tif", &tiff(&[(40, 30), (20, 50)]));
    type Change = fn(&mut Convert);
    let asked: &[(&str, &'static str, Change)] = &[
        ("", "png", |_| ()),
        ("&width=100&height=100", "png", |c| c.fit = Some(Want { width: Some(100), height: Some(100), mode: Mode::Inside, enlarge: false })),
        ("&width=50&height=90&fit=cover", "jpeg", |c| c.fit = Some(Want { width: Some(50), height: Some(90), mode: Mode::Cover, enlarge: false })),
        ("&width=60&height=50&fit=stretch", "tiff", |c| c.fit = Some(Want { width: Some(60), height: Some(50), mode: Mode::Stretch, enlarge: false })),
        ("&quality=71&subsampling=422&ppi=300", "jpeg", |c| (c.quality, c.subsampling, c.ppi) = (Some(71), Subsampling::S422, Some(300.0))),
        ("&lossless=true&metadata=none", "webp", |c| (c.lossless, c.remove.all) = (true, true)),
        ("&colour=srgb&depth=8&metadata=no-location", "png", |c| (c.colour, c.eight_bits, c.remove.location) = (Colour::Srgb, true, true)),
        ("&crop=10,20,50,40", "png", |c| c.box_ = Some([35.0, 40.0, 50.0, 40.0])),
        ("&crop=10,20,50,40&angle=-20&width=25", "png", |c| (c.box_, c.angle, c.size) = (Some([35.0, 40.0, 50.0, 40.0]), -20.0, Some((25, 20)))),
    ];
    let (one, two) = (d.0.join("one"), d.0.join("two"));
    for input in [&photo, &jpeg] {
        for (query, format, change) in asked {
            let made = run(input, &whole(&format!("format={format}{query}")), &one).unwrap();
            assert!(std::fs::read(&one).unwrap() == by_command(input, &two, format, change), "{} {query}", input.display());
            assert_eq!(told(&one).0, made.width, "{query}");
            assert_eq!((made.pages, made.note), (1, None), "{query}");
        }
    }
    // A drawing is drawn at the size asked for, and all pages are kept.
    let made = run(&drawing, &whole("format=png&width=300&enlarge=true"), &one).unwrap();
    assert_eq!((made.width, made.height, made.mime), (300, 200, "image/png"));
    assert!(std::fs::read(&one).unwrap() == by_command(&drawing, &two, "png", |c| c.size = Some((300, 200))));
    let made = run(&pages, &whole("format=tiff"), &one).unwrap();
    assert_eq!((made.width, made.height, made.pages, made.mime, Store::facts(&one).unwrap().pages), (40, 30, 2, "image/tiff", 2));
    let made = run(&pages, &whole("format=tiff&page=2"), &one).unwrap();
    assert_eq!((made.width, made.height, made.pages, Store::facts(&one).unwrap().pages), (20, 50, 2, 1));
    // (What the command line says of its own option isn't said here.)
    let made = run(&pages, &whole("format=png"), &one).unwrap();
    assert_eq!(made.note.as_deref(), Some("The file has 2 pages, and the first is saved."));
    // (A RAW's `raw` is in `raw`'s own test, with files of cameras.)
}

#[test]
fn a_thumbnail() {
    let d = Folder::new("small");
    let out = d.0.join("out");
    let photo = d.photo("a.ppm", 600, 400);
    // No larger than the box, or filling it; never larger than it is; without a profile.
    for (query, size) in [
        ("width=256&height=256", (256, 171)),
        ("height=100", (150, 100)),
        ("width=100&height=100&fit=cover", (100, 100)),
        ("width=2000", (600, 400)),
        ("width=500&height=500&fit=cover", (500, 400)),
    ] {
        let made = run(&photo, &small(query), &out).unwrap();
        assert_eq!(((made.width, made.height), made.mime), (size, "image/jpeg"), "{query}");
        assert_eq!(told(&out), size, "{query}");
        assert!(Store::facts(&out).unwrap().icc.is_none(), "{query}");
    }
    // Upright.
    let jpeg = d.made(&photo, "a.jpg", "format=jpeg");
    for turn in 1..=8 {
        let stored = d.file("turned.jpg", &turned(&std::fs::read(&jpeg).unwrap(), turn));
        let made = run(&stored, &small("width=90&height=90"), &out).unwrap();
        assert_eq!((made.width, made.height), if turn < 5 { (90, 60) } else { (60, 90) }, "{turn}");
        assert_eq!(Store::facts(&out).unwrap().turn, 1, "{turn}");
    }
    // The first page.
    let pages = d.file("pages.tif", &tiff(&[(40, 30), (20, 50), (10, 10)]));
    for (query, size) in [("width=20", (20, 15)), ("width=10&page=2", (10, 25))] {
        let made = run(&pages, &small(query), &out).unwrap();
        assert_eq!(((made.width, made.height), made.pages, made.note), (size, 3, None), "{query}");
    }
}

/// `auto`, and a quality beside a format that has none.
#[test]
fn what_it_is_saved_as() {
    let d = Folder::new("formats");
    let out = d.0.join("out");
    let photo = d.photo("a.ppm", 60, 40);
    let drawing = d.file("a.svg", DRAWING);
    for (input, query, mime, kind) in [
        (&photo, "width=30", "image/jpeg", Kind::Jpeg),
        (&drawing, "width=30", "image/png", Kind::Png),
        (&photo, "width=30&format=auto&quality=50", "image/jpeg", Kind::Jpeg),
        (&drawing, "width=30&format=auto&quality=50", "image/png", Kind::Png),
        (&photo, "width=30&format=png&quality=50", "image/png", Kind::Png),
        (&drawing, "width=30&format=jpeg&quality=50", "image/jpeg", Kind::Jpeg),
        (&drawing, "width=30&format=webp", "image/webp", Kind::Webp),
        (&photo, "width=30&format=avif", "image/avif", Kind::Avif),
    ] {
        let made = run(input, &small(query), &out).unwrap();
        assert_eq!((made.mime, kind_of(&out)), (mime, kind), "{} {query}", input.display());
    }
    assert!(run(&drawing, &small("width=30&format=jpeg"), &out).unwrap().note.unwrap().starts_with("Transparency is not kept"));
    // As Imaginary has it: the format that it came in, if that is one for it.
    let same = Ask { format: Format::Same, own_quality: true, quality: Some(80), page: Some(0), ..Ask::new(Route::Convert) };
    for (format, mime) in [("png", "image/png"), ("webp", "image/webp"), ("gif", "image/gif"), ("tiff", "image/tiff"), ("avif", "image/avif"), ("jpeg", "image/jpeg")] {
        let input = d.made(&photo, "in", &format!("format={format}"));
        assert_eq!(run(&input, &same, &out).unwrap().mime, mime, "{format}");
    }
    for format in ["bmp", "pdf", "ico", "psd"] {
        let input = d.made(&photo, "in", &format!("format={format}"));
        assert_eq!(run(&input, &same, &out).unwrap().mime, "image/jpeg", "{format}");
    }
}

#[test]
fn pixels_are_the_pictures() {
    let d = Folder::new("pixels");
    let out = d.0.join("out.png");
    let photo = d.photo("a.ppm", 301, 200);
    let drawing = d.file("a.svg", DRAWING);
    let named = Path::new(env!("CARGO_MANIFEST_DIR")).join("../dfv_engine/tests/named_colours/p3_lossless.jxl");
    let inputs = [photo.clone(), drawing, d.file("covered.svg", COVERED), d.made(&photo, "a.jpg", "format=jpeg"), d.made(&photo, "a.webp", "format=webp&lossless=true"), named];
    for input in &inputs {
        for query in ["width=20", "width=9000", "width=15&height=15&fit=cover"] {
            let got = seen(input, &small(query)).unwrap();
            let made = run(input, &small(&format!("{query}&format=png")), &out).unwrap();
            let what = format!("{} {query}", input.display());
            assert_eq!((got.width, got.height), (made.width, made.height), "{what}");
            // (The PNG's, read with its opacity if it has one.)
            let store = Store::open(&out, Budget { ram: GB, workers: 2 }).unwrap();
            let opacity = store.rich(false, Budget { ram: GB, workers: 2 }, &GO).unwrap();
            let rgba: Vec<u8> = match opacity.map(|got| got.picture.samples) {
                Some(dfv_engine::rich::Samples::U8(rgba)) => rgba,
                Some(_) => panic!("{what}: more than 8 bits"),
                None => {
                    let (frame, _) = Store::open(&out, Budget { ram: GB, workers: 2 }).unwrap().load_frame().unwrap();
                    // SAFETY: its load has ended.
                    let rows = unsafe { frame.rows_shared() };
                    let row = |y: usize| &rows[y * frame.stride()..][..got.width as usize * 3];
                    (0..got.height as usize).flat_map(|y| row(y).chunks_exact(3).flat_map(|p| [p[0], p[1], p[2], 255])).collect()
                }
            };
            assert!(got.rgba == rgba, "{what}");
        }
    }
    // No file was made, and none is left.
    let left: Vec<_> = std::fs::read_dir(&d.0).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).filter(|n| n.contains("part") || n.contains("pam")).collect();
    assert!(left.is_empty(), "{left:?}");
}

/// What is said of a small picture is said of its pixels, too.
#[test]
fn pixels_say_what_was_lost() {
    let d = Folder::new("notes");
    let jpeg = std::fs::read(d.made(&d.photo("a.ppm", 600, 400), "a.jpg", "format=jpeg")).unwrap();
    let cut = d.file("cut.jpg", &jpeg[..jpeg.len() / 2]);
    for (input, query) in [(&cut, "width=300"), (&cut, "width=20"), (&d.0.join("a.jpg"), "width=20")] {
        let made = run(input, &small(query), &d.0.join("out")).unwrap();
        assert_eq!(made.note.is_some(), input == &cut, "{query}");
        assert_eq!(seen(input, &small(query)).unwrap().note, made.note, "{query}");
    }
}

/// A box that isn't inside the picture is refused: what came out was another part of it, or
/// pulled out of its shape.
#[test]
fn a_crop_beyond_the_picture() {
    let d = Folder::new("beyond");
    let (photo, out) = (d.photo("a.ppm", 300, 500), d.0.join("out"));
    for crop in ["900,900,10,10", "-20,-10,100,100", "250,450,100,100", "0,0,100,2000", "0,0,600,1000&width=600", "0,0,300.6,500", "-0.6,0,9,9"] {
        let fault = run(&photo, &whole(&format!("format=png&crop={crop}")), &out).expect_err(crop);
        assert_eq!((fault.code, &*fault.message), (Code::BadRequest, "The crop reaches beyond the picture, which has 300 x 500 pixels."), "{crop}");
    }
    for (crop, size) in [("0,0,300,500", (300, 500)), ("0.4,0,300,500", (300, 500)), ("290,490,10,10", (10, 10)), ("250,450,90,90&angle=45", (90, 90))] {
        let made = run(&photo, &whole(&format!("format=png&crop={crop}")), &out).expect(crop);
        assert_eq!((made.width, made.height), size, "{crop}");
    }
}

/// Fine stripes of black and white are lighter when they are made smaller in linear light,
/// also where the JPEG could be read smaller.
#[test]
fn smaller_in_linear_light() {
    let d = Folder::new("linear");
    let mut stripes = b"P6\n1600 800\n255\n".to_vec();
    stripes.extend((0..1600 * 800).flat_map(|n| [if n % 2 == 0 { 255 } else { 0 }; 3]));
    let jpeg = d.made(&d.file("a.ppm", &stripes), "a.jpg", "format=jpeg&quality=97");
    let fit = Want { width: Some(100), height: Some(50), mode: Mode::Inside, enlarge: false };
    let (a, b) = (d.0.join("fit"), d.0.join("size"));
    let fitted = by_command(&jpeg, &a, "png", |c| (c.fit, c.linear) = (Some(fit), true));
    let sized = by_command(&jpeg, &b, "png", |c| (c.size, c.linear) = (Some((100, 50)), true));
    assert!(fitted == sized);
    let light = |input: &Path| {
        let rgba = seen(input, &small("width=1&height=1")).unwrap().rgba;
        rgba[0]
    };
    assert!((180..196).contains(&light(&a)), "{}", light(&a));
}

#[test]
fn what_is_told_of_a_picture() {
    let d = Folder::new("info");
    let photo = d.photo("a.ppm", 60, 40);
    let json = info(&photo, None).unwrap();
    assert!(json.starts_with(r#"{"type":"picture","kind":"pnm","width":60,"height":40,"#) && !json.contains("path"), "{json}");
    assert!(json.ends_with(r#""alpha":false,"moves":false}"#), "{json}");
    // (Two frames of one pixel.)
    let frame = [0x2C, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 2, 0x44, 1, 0];
    let gif = [&b"GIF89a\x01\0\x01\0\x80\0\0\0\0\0\xff\xff\xff"[..], &frame, &frame, b";"].concat();
    let moves = info(&d.file("a.gif", &gif), None).unwrap();
    assert!(moves.ends_with(r#""moves":true}"#), "{moves}");
    // By way of a worker.
    let out = d.0.join("out");
    let made = run(&photo, &Ask::new(Route::Info), &out).unwrap();
    assert_eq!((made.width, made.height, made.mime, std::fs::read_to_string(&out).unwrap()), (60, 40, "application/json", json));
    assert_eq!(info(&d.0.join("none"), None).unwrap_err().code, Code::BadRequest);
}

/// Beside others a picture has one thread, and alone all of them.
#[test]
fn what_it_takes() {
    let d = Folder::new("needs");
    let photo = d.photo("a.ppm", 3000, 2000);
    for (ask, format) in [(small("width=256"), "jpeg"), (small("width=256"), "png"), (small("width=256"), "avif"), (Ask::new(Route::Info), "jpeg")] {
        let input = d.made(&photo, "in", &format!("format={format}"));
        let looked = look(&input, &ask, &ANY, Budget { ram: GB, workers: 2 }).unwrap();
        let (alone, beside) = (looked.needs(8, 0), looked.needs(8, 3));
        assert_eq!((beside.threads, beside.saved_on, beside.share.cores), (1, 1, 1), "{format}");
        assert!(beside.share.memory <= alone.share.memory && beside.share.memory >= 1 << 20, "{format}: {beside:?} {alone:?}");
        if ask.route == Route::Thumbnail {
            assert!(alone.threads == 8 && beside.share.memory >= 3000 * 2000 / 64, "{format}: {alone:?}");
            // What it says it takes is enough.
            let given = Grant { memory: beside.share.sees.max(beside.share.memory), threads: 1, beside: true };
            let made = make(looked, &d.0.join("out"), given, &GO).unwrap();
            assert_eq!((made.width, made.height), (256, 171), "{format}");
        }
    }
}

/// The codes that `service` gives: each by a file that is so.
#[test]
fn what_goes_wrong_has_its_code() {
    let d = Folder::new("faults");
    let (photo, out) = (d.photo("a.ppm", 600, 400), d.0.join("out"));
    let png = std::fs::read(d.made(&photo, "a.png", "format=png")).unwrap();
    let text = d.file("a.txt", b"Dear diary, this is no picture at all, but a few words in a file.");
    let empty = d.file("empty.png", b"");
    let cut = d.file("cut.png", &png[..40]);
    let pages = d.file("pages.tif", &tiff(&[(40, 30), (200, 500)]));
    let wide = d.photo("wide.ppm", 6_000_000, 1);
    // (A cursor of 32 x 32 whose bitmap says that it is 0 high.)
    let mut icon = b"\0\0\x02\0\x01\0\x20\x20\0\0\x05\0\x07\0\xa8\x0c\0\0\x16\0\0\0\x28\0\0\0\x20\0\0\0\0\0\0\0\x01\0\x18".to_vec();
    icon.resize(3262, 0);
    let none_high = d.file("none_high.cur", &icon);
    // (It lists one strip of 400 million. Written out it took minutes, and was "crashed" in the end.)
    let tags: [(u16, u16, u32); 9] = [(256, 4, 8), (257, 4, 1 << 31), (258, 3, 16), (259, 3, 32773), (262, 3, 1), (273, 4, 200), (277, 3, 1), (278, 4, 5), (279, 4, 99)];
    let mut high = b"II*\0\x08\0\0\0\x09\0".to_vec();
    high.extend(tags.iter().flat_map(|(tag, kind, value)| [&tag.to_le_bytes()[..], &kind.to_le_bytes(), &1u32.to_le_bytes(), &value.to_le_bytes()].concat()));
    high.resize(300, 0);
    let high = d.file("high.tif", &high);
    let fault = |input: &Path, ask: &Ask, limits: Limits| look(input, ask, &limits, Budget { ram: GB, workers: 2 }).and_then(|l| make(l, &out, grant(), &GO)).expect_err("it is made");
    let ask = small("width=100");
    for (input, ask, limits, code, words) in [
        (&d.0, &ask, ANY, Code::BadRequest, "This is a folder, not a picture."),
        (&d.0.join("none.jpg"), &ask, ANY, Code::BadRequest, "This file is no longer there."),
        (&text, &ask, ANY, Code::Unsupported, "This file isn't a picture"),
        (&empty, &ask, ANY, Code::Damaged, "This file is empty"),
        (&cut, &ask, ANY, Code::Damaged, ""),
        (&photo, &small("width=100&page=2"), ANY, Code::NoSuchPage, "This file has no page 2"),
        (&pages, &small("width=100&page=3"), ANY, Code::NoSuchPage, "This file has no page 3"),
        (&photo, &ask, Limits { pixels: 239_999, ..ANY }, Code::TooManyPixels, "This picture has 600 x 400 pixels, and more than 239,999 aren't taken here."),
        (&photo, &whole("format=png&width=9000&enlarge=true"), Limits { out_pixels: 9000 * 6000 - 1, ..ANY }, Code::TooManyPixels, "The picture asked for has 9,000 x 6,000 pixels"),
        (&photo, &whole("format=png&crop=0,0,9000,9000"), Limits { out_pixels: 1_000_000, ..ANY }, Code::TooManyPixels, "The picture asked for has 9,000 x 9,000 pixels"),
        (&photo, &whole("format=webp&width=20000&enlarge=true"), ANY, Code::TooManyPixels, "WebP can't hold more than 16,383 px"),
        // (No file of ours goes that far; a changed fax did, and was "crashed".)
        (&wide, &whole("format=png"), ANY, Code::TooManyPixels, "This picture is too wide to be saved as a PNG here."),
        (&high, &whole("format=png"), ANY, Code::Damaged, "This TIFF file is damaged or incomplete: it says the picture is 8 x 2,147,483,648 px"),
        // (The second of its pages.)
        (&pages, &whole("format=tiff"), Limits { pixels: 99_999, ..ANY }, Code::TooManyPixels, "This picture has 200 x 500 pixels"),
        (&photo, &whole("format=png&crop=5,5,0.2,9"), ANY, Code::BadRequest, "There is nothing to save"),
        (&photo, &whole("format=png&crop=900,900,9,9&angle=10"), ANY, Code::BadRequest, "The crop reaches beyond the picture"),
    ] {
        let fault = fault(input, ask, limits);
        assert_eq!(fault.code, code, "{} {ask:?}: {}", input.display(), fault.message);
        assert!(fault.message.starts_with(words) && !fault.message.contains('\n'), "{}", fault.message);
    }
    assert!(run(&photo, &ask, &out).is_ok());
    // (Windows' own reader takes it, others don't. It was "crashed".)
    for query in ["width=130&height=130", "width=130&height=130&fit=cover"] {
        let got = run(&none_high, &small(query), &out).map_err(|fault| fault.code);
        assert!(if cfg!(windows) { got.is_ok() } else { matches!(got, Err(Code::Damaged)) }, "{query}: {:?}", got.err());
    }

    // A drawing has as many pixels as it is drawn with.
    let huge = d.file("huge.svg", br#"<svg xmlns="http://www.w3.org/2000/svg" width="20000" height="10000"><circle cx="9000" cy="5000" r="4000"/></svg>"#);
    let limits = Limits { pixels: 1_000_000, out_pixels: 1_000_000 };
    assert_eq!(fault(&huge, &whole("format=png"), limits).code, Code::TooManyPixels);
    let looked = look(&huge, &ask, &limits, Budget { ram: GB, workers: 2 }).unwrap();
    assert!(looked.needs(1, 0).share.memory < 100 << 20, "{:?}", looked.needs(1, 0));
    assert_eq!(make(looked, &out, grant(), &GO).unwrap().width, 100);

    // Given up; too little memory, which is to be tried again alone; no folder to write to.
    let looked = || look(&photo, &ask, &ANY, Budget { ram: GB, workers: 2 }).unwrap();
    let stop = AtomicI32::new(1);
    assert_eq!(make(looked(), &out, grant(), &stop).unwrap_err().code, Code::Timeout);
    assert_eq!(pixels(looked(), grant(), &stop).unwrap_err().code, Code::Timeout);
    let little = Grant { memory: 100_000, threads: 1, beside: true };
    assert_eq!(make(looked(), &out, little, &GO).unwrap_err().code, Code::NoMemory);
    for beside in [true, false] {
        let fault = make(looked(), &d.0.join("no folder/out"), Grant { beside, ..grant() }, &GO).unwrap_err();
        assert_eq!(fault.code, Code::Crashed, "{}", fault.message);
    }
    if !dfv_engine::export::extra::ready("heic") {
        assert_eq!(parse(Route::Convert, "format=heic").unwrap_err().code, Code::NotAvailable);
        let ask = Ask { format: Format::Key("heic"), ..ask.clone() };
        assert_eq!(fault(&photo, &ask, ANY).code, Code::NotAvailable);
    }
}

/// A camera's file without its name gives the same as with it, to the byte; also with a name that
/// says nothing, or given beside it. (Of `DFV_BENCH_DATA`'s `raw`, where that is, every one.)
#[test]
fn a_raw_without_its_name() {
    let d = Folder::new("nameless");
    let mut files = vec![("made.dng".to_string(), raws::dng(300, 200, 6, false))];
    let dir = std::env::var_os("DFV_BENCH_DATA").map(|data| PathBuf::from(data).join("raw"));
    for file in dir.and_then(|dir| std::fs::read_dir(dir).ok()).into_iter().flatten() {
        let path = file.unwrap().path();
        if path.extension().is_some_and(|e| RAW_EXTS.contains(&&*format!(".{}", e.to_string_lossy().to_lowercase()))) {
            files.push((path.file_name().unwrap().to_string_lossy().into_owned(), std::fs::read(&path).unwrap()));
        }
    }
    println!("{} files", files.len());
    for (name, data) in &files {
        let named = d.file(name, data);
        // (Two of a RAW's reader at a time would be enough to miss it, should it not be let go.)
        let others = [(d.file("in", data), None), (d.file("upload.tmp", data), None), (d.file("other", data), name.rsplit_once('.').map(|n| n.1.to_lowercase()))];
        for query in ["width=256&format=png", "width=2048&format=png"] {
            let made = |input: &Path, ext: Option<&String>| {
                let out = d.0.join("out");
                let made = run(input, &Ask { ext: ext.cloned(), ..small(query) }, &out).unwrap_or_else(|f| panic!("{name}: {}", f.message));
                (made.width, made.height, made.note, std::fs::read(&out).unwrap())
            };
            let want = made(&named, None);
            for (file, ext) in &others {
                assert!(made(file, ext.as_ref()) == want, "{name} as {} {ext:?}, {query}", file.display());
            }
        }
        let want = info(&named, None).unwrap();
        for (file, ext) in &others {
            assert_eq!(info(file, ext.as_deref()).unwrap(), want, "{name}");
        }
        // Nothing of that is left behind: the engine by itself goes by the name, as ever.
        assert_eq!(dfv_engine::sniff::extension(&others[0].0), "");
        // Cut short it is refused in words, or warned of; never anything worse.
        for part in [0, 7, 100, data.len() / 50, data.len() / 2] {
            let _ = look(&d.file("in", &data[..part]), &small("width=99"), &ANY, Budget { ram: GB, workers: 2 }).and_then(|l| make(l, &d.0.join("out"), grant(), &GO));
        }
        std::fs::remove_file(&named).unwrap();
    }
}

/// Calls for the same file that overlap: what one goes by ends with it, and the others go on.
#[test]
fn a_raw_without_its_name_in_two_calls_at_a_time() {
    let d = Folder::new("nameless-twice");
    let file = d.file("in", &raws::dng(300, 200, 6, false));
    let ask = small("width=99&format=png");
    let look = || look(&file, &ask, &ANY, Budget { ram: GB, workers: 2 }).unwrap_or_else(|f| panic!("{}", f.message));
    let made = |looked| {
        let out = d.0.join("out");
        make(looked, &out, grant(), &GO).unwrap_or_else(|f| panic!("{}", f.message));
        std::fs::read(&out).unwrap()
    };
    let want = made(look());
    let (one, other) = (look(), look());
    drop(one);
    assert!(dfv_engine::identify(&file).unwrap() != Some(Kind::Tiff), "the other still goes by it");
    assert!(made(other) == want);
    assert_eq!(dfv_engine::sniff::extension(&file), "");
}

/// A camera's file that is said to be something else is what it is, whoever says so.
#[test]
fn a_raw_under_another_name() {
    let d = Folder::new("misnamed");
    // (Too short to be read; what it is taken for is in the words.)
    let fuji = [&b"FUJIFILMCCD-RAW 0201"[..], &[0; 400]].concat();
    let said = |file: &Path, ext: Option<&str>| info(file, ext).unwrap_err().message;
    let want = said(&d.file("a.raf", &fuji), None);
    for (file, ext) in [("in", None), ("in", Some("raf")), ("in", Some("jpg")), ("a.jpg", None), ("a.jpg", Some("png"))] {
        assert_eq!(said(&d.file(file, &fuji), ext), want, "{file} {ext:?}");
    }
}

/// What can't be told from another kind is refused in words that ask for the name; what is no
/// RAW isn't taken for one.
#[test]
fn a_name_is_asked_for_where_it_is_missed() {
    let d = Folder::new("asked");
    let photo = d.photo("a.ppm", 60, 40);
    let refused = |file: &Path, ext: Option<&str>| {
        let ask = Ask { ext: ext.map(String::from), ..small("width=20") };
        let fault = run(file, &ask, &d.0.join("out")).expect_err("it is made");
        assert_eq!(info(file, ext).unwrap_err().message, fault.message);
        (fault.code, fault.message)
    };
    let text = b"Dear diary, this is no picture at all, but a few words in a file.";
    let words = "if this is one, give its name as well (name=...).";
    let (code, said) = refused(&d.file("in", text), None);
    assert!(code == Code::Unsupported && said.starts_with("This file isn't a picture") && said.ends_with(words), "{said}");
    // With a name, by the file's own or beside it, nothing is asked for.
    for (file, ext) in [(d.file("in", text), Some("jpg")), (d.file("a.jpg", text), None)] {
        let (_, said) = refused(&file, ext);
        assert!(!said.contains("name="), "{said}");
    }
    // A TIFF that can't be read might be a camera's that doesn't say so.
    let tiff = std::fs::read(d.made(&photo, "a.tif", "format=tiff")).unwrap();
    let mut odd = tiff.clone();
    let at = u32::from_le_bytes(odd[4..8].try_into().unwrap()) as usize;
    let tag = (0..u16::from_le_bytes([odd[at], odd[at + 1]]) as usize).map(|i| at + 2 + i * 12).find(|&e| odd[e..e + 2] == [3, 1]).unwrap();
    odd[tag + 8..tag + 10].copy_from_slice(&65_000u16.to_le_bytes());
    let (_, said) = refused(&d.file("in", &odd), None);
    assert!(said.ends_with("If it is a camera RAW file, give its name as well (name=...): without one it is taken for a TIFF."), "{said}");
    assert!(!refused(&d.file("b.tif", &odd), None).1.contains("name="));
    // A TIFF is a TIFF, also without a name.
    let kind = |file: &Path| info(file, None).unwrap().split("\"kind\":\"").nth(1).unwrap().split('"').next().unwrap().to_string();
    assert_eq!((kind(&d.file("in", &tiff)), kind(&photo)), ("tiff".into(), "pnm".into()));
    // A kind without a mark, with the name given beside the file, and without.
    let wbmp = d.file("in", &[0, 0, 8, 2, 0xAA, 0x55]);
    assert!(info(&wbmp, Some("wbmp")).unwrap().contains("\"width\":8,\"height\":2"));
    assert!(refused(&wbmp, None).1.ends_with(words));
}

/// A file that was opened for a look is as it was: nothing of it is held when it is let go.
#[test]
fn a_look_alone_leaves_nothing() {
    let d = Folder::new("look");
    let photo = d.photo("a.ppm", 60, 40);
    drop(look(&photo, &small("width=20"), &ANY, Budget { ram: GB, workers: 2 }).unwrap());
    std::fs::remove_file(&photo).unwrap();
}

/// A JPEG, and a RAW's own JPEG, are read no larger than is needed: `enough`. The picture
/// has the same size as of the whole, and looks the same.
#[test]
fn a_small_one_of_a_large_one() {
    let d = Folder::new("enough");
    let out = d.0.join("out");
    let photo = d.photo("a.ppm", 3001, 2003);
    let jpeg = d.made(&photo, "a.jpg", "format=jpeg");
    let stored = d.file("turned.jpg", &turned(&std::fs::read(&jpeg).unwrap(), 6));
    for input in [&jpeg, &stored] {
        for query in ["width=256&height=256", "width=200&height=200&fit=cover", "height=77", "width=1500"] {
            let looked = look(input, &small(query), &ANY, Budget { ram: GB, workers: 2 }).unwrap();
            let less = looked.needs(1, 1).share.memory;
            let small_ = pixels(looked, grant(), &GO).unwrap();
            // (With a crop of all of it, it is read whole.)
            let (w, h) = told(input);
            let whole_ = seen(input, &whole(&format!("format=png&crop=0,0,{w},{h}&{query}"))).unwrap();
            assert_eq!((small_.width, small_.height), (whole_.width, whole_.height), "{query}");
            let apart: f64 = small_.rgba.iter().zip(&whole_.rgba).map(|(a, b)| f64::from(a.abs_diff(*b)).powi(2)).sum();
            let db = 10.0 * (255.0 * 255.0 / (apart / (small_.rgba.len() as f64 * 0.75))).log10();
            assert!(db > 35.0, "{query}: {db:.1} dB");
            if query != "width=1500" {
                assert!(less < 3001 * 2003 * 3, "{query}: {less}");
            }
        }
        // By the command line's --fit the same file.
        run(input, &whole("format=png&width=256&height=256"), &out).unwrap();
        let fit = Want { width: Some(256), height: Some(256), mode: Mode::Inside, enlarge: false };
        assert!(std::fs::read(&out).unwrap() == by_command(input, &d.0.join("two"), "png", |c| c.fit = Some(fit)));
    }
    // The limits are those of the file, not of what is read of it.
    let few = Limits { pixels: 3001 * 2003 - 1, ..ANY };
    let fault = look(&jpeg, &small("width=99"), &few, Budget { ram: GB, workers: 2 }).err().expect("it is taken");
    assert_eq!(fault.code, Code::TooManyPixels);
}

/// Every fixture of dfv_engine (tests/fixtures/make.py), as a server with others at work makes
/// it: what `needs` says is enough, nothing crashes, and the pixels are of the same size.
#[test]
#[ignore = "goes through all fixtures: some minutes"]
fn every_fixture_as_a_thumbnail() {
    let d = Folder::new("fixtures");
    let out = d.0.join("out");
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/fixtures");
    let mut folders = vec![root.clone()];
    let (mut made, mut refused, mut wrong) = (0, std::collections::BTreeMap::new(), Vec::new());
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder).expect("run make.py first") {
            let path = entry.unwrap().path();
            let name = path.strip_prefix(&root).unwrap().display().to_string();
            if path.is_dir() {
                folders.push(path);
                continue;
            }
            if ["json", "rgb", "icc", "txt"].iter().any(|e| path.extension().is_some_and(|x| x == *e)) {
                continue;
            }
            let asked = |ask: &Ask| {
                let looked = look(&path, ask, &ANY, Budget { ram: 2 * GB, workers: 1 })?;
                let share = looked.needs(4, 3).share;
                Ok::<_, Fault>((looked, Grant { memory: share.sees.max(share.memory), threads: 1, beside: true }))
            };
            let small = small("width=256&height=256");
            match asked(&small).and_then(|(looked, grant)| make(looked, &out, grant, &GO)) {
                Ok(m) => {
                    made += 1;
                    match asked(&small).and_then(|(looked, grant)| pixels(looked, grant, &GO)) {
                        Ok(p) if (p.width, p.height) == (m.width, m.height) && p.rgba.len() == p.width as usize * p.height as usize * 4 => {}
                        Ok(p) => wrong.push(format!("{name}: {} x {} and {} x {}", m.width, m.height, p.width, p.height)),
                        Err(f) => wrong.push(format!("{name}, pixels: {} {}", f.code.name(), f.message)),
                    }
                    // (All of it, with what can be seen through: a small one takes no more than `needs` says, either.)
                    let whole = parse(Route::Convert, "format=png&page=1").unwrap();
                    match asked(&whole).and_then(|(looked, grant)| make(looked, &out, grant, &GO)) {
                        Err(f) if matches!(f.code, Code::Crashed | Code::NoMemory) => wrong.push(format!("{name}, whole: {} {}", f.code.name(), f.message)),
                        _ => {}
                    }
                }
                Err(f) => {
                    *refused.entry(f.code.name()).or_insert(0) += 1;
                    if matches!(f.code, Code::Crashed | Code::NoMemory | Code::BadRequest) {
                        wrong.push(format!("{name}: {} {}", f.code.name(), f.message));
                    }
                }
            }
        }
    }
    println!("{made} made, refused {refused:?}");
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
