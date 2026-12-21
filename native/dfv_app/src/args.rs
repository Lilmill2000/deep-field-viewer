//! The command line (PHASE2_DESIGN §3): `convert`, `decode`, `info`,
//! `--help`, `--version`, and the hidden test-only options of §3.2.
//!
//! - The command comes first. Options may come before, between or after the
//!   file names; `--` ends the options. Every option may be given once;
//!   `--color` is accepted for `--colour`.
//! - File names stay `OsString`s, so any Windows name works.
//! - Every problem is a usage error (exit 2) with the words of §3.3.

use std::ffi::OsString;

use crate::words;

/// The formats of `formats.SAVE` (key, `SaveFormat.label`), in its order
/// (formats.py:2289-2326). The export's own table comes with P2-5.
pub const FORMATS: [(&str, &str); 16] = [
    ("jpeg", "JPEG"),
    ("png", "PNG (lossless)"),
    ("tiff", "TIFF (lossless, LZW)"),
    ("webp", "WebP"),
    ("jxl", "JPEG XL"),
    ("avif", "AVIF"),
    ("jp2", "JPEG 2000"),
    ("jxr", "JPEG XR"),
    ("gif", "GIF (256 colours)"),
    ("bmp", "BMP (uncompressed)"),
    ("tga", "TGA (uncompressed)"),
    ("qoi", "QOI (lossless, fast)"),
    ("ppm", "PPM (uncompressed)"),
    ("fits", "FITS (astronomy)"),
    ("pdf", "PDF (one page)"),
    ("ico", "ICO (Windows icon)"),
];

/// `formats.EXT_TO_KEY` (formats.py:2327-2329).
const EXT_TO_KEY: [(&str, &str); 25] = [
    (".jpg", "jpeg"),
    (".png", "png"),
    (".tif", "tiff"),
    (".webp", "webp"),
    (".jxl", "jxl"),
    (".avif", "avif"),
    (".jp2", "jp2"),
    (".jxr", "jxr"),
    (".gif", "gif"),
    (".bmp", "bmp"),
    (".tga", "tga"),
    (".qoi", "qoi"),
    (".ppm", "ppm"),
    (".fits", "fits"),
    (".pdf", "pdf"),
    (".ico", "ico"),
    (".jpeg", "jpeg"),
    (".jpe", "jpeg"),
    (".jfif", "jpeg"),
    (".tiff", "tiff"),
    (".fit", "fits"),
    (".fts", "fits"),
    (".j2k", "jp2"),
    (".wdp", "jxr"),
    (".hdp", "jxr"),
];

/// `SaveFormat.name` of a key from `FORMATS`: the label up to " ("
/// (formats.py `SaveFormat.name`), "GIF" from "GIF (256 colours)".
pub fn format_name(key: &str) -> &'static str {
    let label = FORMATS.iter().find(|(k, _)| *k == key).map_or("", |(_, label)| label);
    label.split(" (").next().unwrap_or(label)
}

/// `os.path.basename` (ntpath): the part after the last `\` or `/`, and
/// after a drive's colon.
pub fn base_name(path: &str) -> &str {
    let after_drive = match path.as_bytes() {
        [_, b':', ..] => &path[2..],
        _ => path,
    };
    after_drive.rsplit(['\\', '/']).next().unwrap_or(after_drive)
}

/// `formats.format_for_path`: the key a file name's extension asks for
/// (`os.path.splitext`, lowered), or None. ntpath's splitext looks only at
/// the separators, not at a drive: "C:.png" has the extension ".png".
pub fn format_for_path(path: &str) -> Option<&'static str> {
    let name = path.rsplit(['\\', '/']).next().unwrap_or(path);
    let dot = name.rfind('.')?;
    // splitext: leading dots are part of the name, not an extension.
    if name[..dot].bytes().all(|b| b == b'.') {
        return None;
    }
    let ext = name[dot..].to_lowercase();
    EXT_TO_KEY.iter().find(|(e, _)| *e == ext).map(|(_, k)| *k)
}

/// JPEG chroma subsampling (`jpeg_parallel.SUBSAMPLING`, jpeg_parallel.py:89).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Subsampling {
    S444,
    S422,
    S420,
}

impl Subsampling {
    /// `(hs, vs)`, the chroma blocks' horizontal and vertical factors.
    #[allow(dead_code)] // used by the JPEG writer (P2-7)
    pub fn factors(self) -> (u32, u32) {
        match self {
            Subsampling::S444 => (1, 1),
            Subsampling::S422 => (2, 1),
            Subsampling::S420 => (2, 2),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Colour {
    Auto,
    Srgb,
}

/// The hidden options of §3.2 (each mirrors a monkeypatch of the Python tests).
#[derive(Debug, Clone, Default, PartialEq)]
#[allow(dead_code)] // read by the export from P2-6 on
pub struct Testing {
    pub ram: Option<u64>,
    pub bigtiff_from: Option<u64>,
    pub workers: Option<usize>,
    pub no_overlap: bool,
    pub dump_pixels: Option<OsString>,
}

/// `convert`: the arguments of `export_image` (§3.1's table).
#[derive(Debug, Clone, PartialEq)]
#[allow(dead_code)] // read by the convert command from P2-6 on
pub struct Convert {
    pub input: OsString,
    pub output: OsString,
    /// A key of `FORMATS`.
    pub format: &'static str,
    /// None: the format's default (`spec.quality or 90`).
    pub quality: Option<u32>,
    pub lossless: bool,
    pub subsampling: Subsampling,
    /// None: the box's size, rounded half to even.
    pub size: Option<(u32, u32)>,
    /// The crop box (centre x, centre y, width, height) in source pixels;
    /// None: the whole picture.
    pub box_: Option<[f64; 4]>,
    pub angle: f64,
    /// None: the picture's own (`sane_ppi`), else 96.
    pub ppi: Option<f64>,
    pub linear: bool,
    pub colour: Colour,
    pub trace: bool,
    pub testing: Testing,
}

#[derive(Debug, Clone, PartialEq)]
#[allow(dead_code)] // read by the decode command from P2-2 on
pub struct Decode {
    pub input: OsString,
    pub raw: OsString,
    pub trace: bool,
}

#[derive(Debug, Clone, PartialEq)]
#[allow(dead_code)] // read by the info command from P2-2 on
pub struct Info {
    pub input: OsString,
    pub json: bool,
    pub trace: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// The viewer window (PHASE3_DESIGN §2.1): no arguments at all (empty),
    /// or exactly one that is not an option or a command (a file to open,
    /// as Explorer's double-click passes it).
    View(Option<OsString>),
    Help,
    Version,
    Convert(Convert),
    Decode(Decode),
    Info(Info),
}

/// A usage error: the `{problem}` of `dfv_app: {problem}. See dfv_app --help.`
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Usage(pub String);

impl Usage {
    /// The line printed on stderr.
    pub fn text(&self) -> String {
        words::usage(&self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cmd {
    Convert,
    Decode,
    Info,
}

impl Cmd {
    fn name(self) -> &'static str {
        match self {
            Cmd::Convert => "convert",
            Cmd::Decode => "decode",
            Cmd::Info => "info",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Opt {
    Format,
    Quality,
    Lossless,
    Subsampling,
    Size,
    Crop,
    Box,
    Angle,
    Ppi,
    Linear,
    Colour,
    Trace,
    Raw,
    Json,
    TestRam,
    TestBigtiffFrom,
    TestWorkers,
    TestNoOverlap,
    TestDumpPixels,
}

impl Opt {
    fn lookup(name: &str) -> Option<Opt> {
        Some(match name {
            "--format" => Opt::Format,
            "--quality" => Opt::Quality,
            "--lossless" => Opt::Lossless,
            "--subsampling" => Opt::Subsampling,
            "--size" => Opt::Size,
            "--crop" => Opt::Crop,
            "--box" => Opt::Box,
            "--angle" => Opt::Angle,
            "--ppi" => Opt::Ppi,
            "--linear" => Opt::Linear,
            "--colour" | "--color" => Opt::Colour,
            "--trace" => Opt::Trace,
            "--raw" => Opt::Raw,
            "--json" => Opt::Json,
            "--test-ram" => Opt::TestRam,
            "--test-bigtiff-from" => Opt::TestBigtiffFrom,
            "--test-workers" => Opt::TestWorkers,
            "--test-no-overlap" => Opt::TestNoOverlap,
            "--test-dump-pixels" => Opt::TestDumpPixels,
            _ => return None,
        })
    }

    fn takes_value(self) -> bool {
        !matches!(self, Opt::Lossless | Opt::Linear | Opt::Trace | Opt::Json | Opt::TestNoOverlap)
    }

    fn for_command(self, cmd: Cmd) -> bool {
        match self {
            Opt::Trace => true,
            Opt::Raw => cmd == Cmd::Decode,
            Opt::Json => cmd == Cmd::Info,
            _ => cmd == Cmd::Convert,
        }
    }
}

/// An argument that is an option: starts with `-` and is more than `-`
/// (a lone `-` is a file name).
fn is_option(arg: &OsString) -> bool {
    let b = arg.as_encoded_bytes();
    b.len() > 1 && b[0] == b'-'
}

fn lossy(arg: &OsString) -> String {
    arg.to_string_lossy().into_owned()
}

/// A finite number, as Python's `float()` reads it (correctly rounded).
fn number(v: &str) -> Option<f64> {
    v.trim().parse::<f64>().ok().filter(|x| x.is_finite())
}

/// Four comma-separated finite numbers, the last two over 0.
fn four(v: &str) -> Option<[f64; 4]> {
    let parts: Vec<&str> = v.split(',').collect();
    if parts.len() != 4 {
        return None;
    }
    let mut n = [0.0; 4];
    for (slot, part) in n.iter_mut().zip(&parts) {
        *slot = number(part)?;
    }
    (n[2] > 0.0 && n[3] > 0.0).then_some(n)
}

fn parse_size(v: &str) -> Option<(u32, u32)> {
    let (w, h) = v.split_once(['x', 'X'])?;
    let w: u32 = w.trim().parse().ok()?;
    let h: u32 = h.trim().parse().ok()?;
    (w >= 1 && h >= 1).then_some((w, h))
}

/// What the options set, before the command's own checks.
#[derive(Default)]
struct Given {
    format: Option<&'static str>,
    quality: Option<u32>,
    lossless: bool,
    subsampling: Option<Subsampling>,
    size: Option<(u32, u32)>,
    box_: Option<[f64; 4]>,
    angle: Option<f64>,
    ppi: Option<f64>,
    linear: bool,
    colour: Option<Colour>,
    trace: bool,
    raw: Option<OsString>,
    json: bool,
    testing: Testing,
}

/// The lone-path rule (PHASE3_DESIGN §2.1): no arguments opens the viewer
/// empty; exactly one that does not start with `-` and is not `convert`,
/// `decode` or `info` opens the viewer on that file. Anything else is the
/// command line. Looks at the arguments only, so `main` can call it before
/// anything of the command line is set up.
pub fn viewer(args: &[OsString]) -> Option<Command> {
    match args {
        [] => Some(Command::View(None)),
        [one] if !one.as_encoded_bytes().starts_with(b"-")
            && !matches!(one.to_str(), Some("convert" | "decode" | "info")) =>
        {
            Some(Command::View(Some(one.clone())))
        }
        _ => None,
    }
}

/// Parse the arguments (without the program's name).
pub fn parse<I: IntoIterator<Item = OsString>>(args: I) -> Result<Command, Usage> {
    let args: Vec<OsString> = args.into_iter().collect();
    if let Some(view) = viewer(&args) {
        return Ok(view);
    }
    // --help and --version win wherever they are, up to a `--`.
    let options = args.iter().take_while(|a| a.as_encoded_bytes() != b"--");
    let mut version = false;
    for a in options {
        match a.to_str() {
            Some("--help" | "-h") => return Ok(Command::Help),
            Some("--version") => version = true,
            _ => {}
        }
    }
    if version {
        return Ok(Command::Version);
    }

    let first = &args[0];
    let cmd = match first.to_str() {
        Some("convert") => Cmd::Convert,
        Some("decode") => Cmd::Decode,
        Some("info") => Cmd::Info,
        _ if is_option(first) => {
            let name = lossy(first);
            return Err(Usage(if name == "--" || Opt::lookup(&name).is_some() {
                words::no_command()
            } else {
                words::unknown_option(&name)
            }));
        }
        _ => return Err(Usage(words::unknown_command(&lossy(first)))),
    };

    let mut given = Given::default();
    let mut seen: Vec<Opt> = Vec::new();
    let mut files: Vec<OsString> = Vec::new();
    let mut ended = false;
    let mut rest = args[1..].iter();
    while let Some(arg) = rest.next() {
        if ended || !is_option(arg) {
            files.push(arg.clone());
            continue;
        }
        if arg.as_encoded_bytes() == b"--" {
            ended = true;
            continue;
        }
        let name = lossy(arg);
        let opt = match Opt::lookup(&name) {
            Some(opt) if opt.for_command(cmd) => opt,
            _ => return Err(Usage(words::unknown_option(&name))),
        };
        if seen.contains(&opt) {
            return Err(Usage(words::given_twice(&name)));
        }
        if (opt == Opt::Crop && seen.contains(&Opt::Box)) || (opt == Opt::Box && seen.contains(&Opt::Crop)) {
            return Err(Usage(words::crop_and_box()));
        }
        seen.push(opt);
        if !opt.takes_value() {
            match opt {
                Opt::Lossless => given.lossless = true,
                Opt::Linear => given.linear = true,
                Opt::Trace => given.trace = true,
                Opt::Json => given.json = true,
                Opt::TestNoOverlap => given.testing.no_overlap = true,
                _ => unreachable!("an option without a value"),
            }
            continue;
        }
        let Some(value) = rest.next() else {
            return Err(Usage(if opt == Opt::Raw {
                words::decode_needs_raw()
            } else {
                words::needs_value(&name)
            }));
        };
        let v = lossy(value);
        let v = v.as_str();
        // A value that is not Unicode fails every check below but a path's.
        let text = value.to_str();
        match opt {
            Opt::Format => {
                let lower = v.to_lowercase();
                let key = FORMATS.iter().find(|(k, _)| *k == lower).filter(|_| text.is_some());
                given.format = Some(key.ok_or_else(|| Usage(words::bad_format(v)))?.0);
            }
            Opt::Quality => {
                let q = text.and_then(|t| t.trim().parse::<u32>().ok()).filter(|q| (1..=100).contains(q));
                given.quality = Some(q.ok_or_else(|| Usage(words::bad_quality(v)))?);
            }
            Opt::Subsampling => {
                given.subsampling = Some(match text {
                    Some("444") => Subsampling::S444,
                    Some("422") => Subsampling::S422,
                    Some("420") => Subsampling::S420,
                    _ => return Err(Usage(words::bad_subsampling(v))),
                });
            }
            Opt::Size => {
                given.size = Some(text.and_then(parse_size).ok_or_else(|| Usage(words::bad_size(v)))?);
            }
            Opt::Crop => {
                // Top-left and size: box = (X + W/2, Y + H/2, W, H).
                let b = text
                    .and_then(four)
                    .map(|[x, y, w, h]| [x + w / 2.0, y + h / 2.0, w, h])
                    .filter(|b| b.iter().all(|n| n.is_finite()));
                given.box_ = Some(b.ok_or_else(|| Usage(words::bad_crop(v)))?);
            }
            Opt::Box => {
                given.box_ = Some(text.and_then(four).ok_or_else(|| Usage(words::bad_box(v)))?);
            }
            Opt::Angle => {
                given.angle = Some(text.and_then(number).ok_or_else(|| Usage(words::bad_angle(v)))?);
            }
            Opt::Ppi => {
                let ppi = text.and_then(number).filter(|p| (1.0..=dfv_engine::PPI_MAX).contains(p));
                given.ppi = Some(ppi.ok_or_else(|| Usage(words::bad_ppi(v)))?);
            }
            Opt::Colour => {
                given.colour = Some(match text {
                    Some("auto") => Colour::Auto,
                    Some("srgb") => Colour::Srgb,
                    _ => return Err(Usage(words::bad_colour(v))),
                });
            }
            Opt::Raw => given.raw = Some(value.clone()),
            Opt::TestDumpPixels => given.testing.dump_pixels = Some(value.clone()),
            Opt::TestRam | Opt::TestBigtiffFrom => {
                let n = text.and_then(|t| t.trim().parse::<u64>().ok());
                let n = Some(n.ok_or_else(|| Usage(words::bad_test_bytes(&name, v)))?);
                if opt == Opt::TestRam {
                    given.testing.ram = n;
                } else {
                    given.testing.bigtiff_from = n;
                }
            }
            Opt::TestWorkers => {
                let n = text.and_then(|t| t.trim().parse::<usize>().ok()).filter(|n| (1..=1024).contains(n));
                given.testing.workers = Some(n.ok_or_else(|| Usage(words::bad_test_workers(v)))?);
            }
            Opt::Lossless | Opt::Linear | Opt::Trace | Opt::Json | Opt::TestNoOverlap => unreachable!(),
        }
    }

    let wanted = match cmd {
        Cmd::Convert => 2,
        Cmd::Decode | Cmd::Info => 1,
    };
    if files.len() < wanted {
        return Err(Usage(match cmd {
            Cmd::Convert => words::convert_needs_files(),
            _ => words::needs_picture(cmd.name()),
        }));
    }
    if let Some(extra) = files.get(wanted) {
        return Err(Usage(words::unexpected_argument(&lossy(extra))));
    }
    let mut files = files.into_iter();
    let input = files.next().expect("counted");

    match cmd {
        Cmd::Convert => {
            let output = files.next().expect("counted");
            let out = lossy(&output);
            let format = match given.format {
                Some(key) => key,
                None => format_for_path(&out).ok_or_else(|| Usage(words::format_from_name(base_name(&out))))?,
            };
            if given.subsampling.is_some() && format != "jpeg" {
                return Err(Usage(words::subsampling_jpeg_only()));
            }
            Ok(Command::Convert(Convert {
                input,
                output,
                format,
                quality: given.quality,
                lossless: given.lossless,
                subsampling: given.subsampling.unwrap_or(Subsampling::S444),
                size: given.size,
                box_: given.box_,
                angle: given.angle.unwrap_or(0.0),
                ppi: given.ppi,
                linear: given.linear,
                colour: given.colour.unwrap_or(Colour::Auto),
                trace: given.trace,
                testing: given.testing,
            }))
        }
        Cmd::Decode => {
            let raw = given.raw.ok_or_else(|| Usage(words::decode_needs_raw()))?;
            Ok(Command::Decode(Decode { input, raw, trace: given.trace }))
        }
        Cmd::Info => Ok(Command::Info(Info { input, json: given.json, trace: given.trace })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_strs(args: &[&str]) -> Result<Command, Usage> {
        parse(args.iter().map(OsString::from))
    }

    /// The full stderr line of a usage error.
    fn err(args: &[&str]) -> String {
        match parse_strs(args) {
            Err(u) => u.text(),
            Ok(c) => panic!("{args:?} parsed as {c:?}"),
        }
    }

    fn convert(args: &[&str]) -> Convert {
        match parse_strs(args) {
            Ok(Command::Convert(c)) => c,
            other => panic!("{args:?}: {other:?}"),
        }
    }

    fn os(s: &str) -> OsString {
        OsString::from(s)
    }

    // --- Commands, help, version ---------------------------------------------

    #[test]
    fn no_arguments_is_the_empty_viewer() {
        assert_eq!(parse_strs(&[]), Ok(Command::View(None)));
        assert_eq!(viewer(&[]), Some(Command::View(None)));
    }

    #[test]
    fn one_lone_path_opens_the_viewer() {
        // Explorer's double-click and the bench's [DFV_APP, f].
        for name in ["photo.jpg", r"C:\Users\x\Pictures\photo.jpg", "nonsense", "Convert", "INFO", "a b.png", "x-"] {
            assert_eq!(parse_strs(&[name]), Ok(Command::View(Some(os(name)))), "{name}");
        }
        // Not Unicode: still a file name.
        use std::os::windows::ffi::OsStringExt;
        let odd = OsString::from_wide(&[0x61, 0xD800, 0x2E, 0x70, 0x6E, 0x67]);
        assert_eq!(parse(vec![odd.clone()]), Ok(Command::View(Some(odd))));
    }

    #[test]
    fn lone_words_that_stay_the_command_line() {
        // A command alone, an option alone, and `-` alone (it starts with `-`).
        assert_eq!(err(&["convert"]), "dfv_app: convert needs a picture to read and a file to write. See dfv_app --help.");
        assert_eq!(err(&["info"]), "dfv_app: info needs a picture to read. See dfv_app --help.");
        assert_eq!(err(&["decode"]), "dfv_app: decode needs a picture to read. See dfv_app --help.");
        assert_eq!(err(&["-"]), "dfv_app: unknown command '-'. See dfv_app --help.");
        assert_eq!(err(&["--"]), "dfv_app: no command given. See dfv_app --help.");
        assert_eq!(err(&["--trace"]), "dfv_app: no command given. See dfv_app --help.");
        assert_eq!(err(&["--bogus"]), "dfv_app: unknown option '--bogus'. See dfv_app --help.");
        assert_eq!(parse_strs(&["--help"]), Ok(Command::Help));
        assert_eq!(parse_strs(&["-h"]), Ok(Command::Help));
        assert_eq!(parse_strs(&["--version"]), Ok(Command::Version));
        for args in [&["convert"][..], &["-"], &["--help"], &["photo.jpg", "more.jpg"]] {
            let args: Vec<OsString> = args.iter().map(OsString::from).collect();
            assert_eq!(viewer(&args), None, "{args:?}");
        }
    }

    #[test]
    fn help_and_version() {
        for args in [&["--help"][..], &["-h"], &["convert", "a.png", "b.jpg", "--help"], &["info", "-h"], &["--version", "-h"]] {
            assert_eq!(parse_strs(args), Ok(Command::Help), "{args:?}");
        }
        for args in [&["--version"][..], &["info", "x", "--version"], &["nonsense", "--version"]] {
            assert_eq!(parse_strs(args), Ok(Command::Version), "{args:?}");
        }
        // After `--` they are file names.
        assert!(matches!(parse_strs(&["info", "--", "--help"]), Ok(Command::Info(i)) if i.input == os("--help")));
        assert!(matches!(parse_strs(&["info", "--", "--version"]), Ok(Command::Info(i)) if i.input == os("--version")));
    }

    #[test]
    fn help_text_has_the_grammar_and_hides_test_options() {
        for line in [
            "dfv_app convert <in> <out> [--format KEY] [--quality N] [--lossless]",
            "[--subsampling 444|422|420] [--size WxH]",
            "[--crop X,Y,W,H | --box CX,CY,W,H] [--angle DEG]",
            "[--ppi N] [--linear] [--colour auto|srgb] [--trace]",
            "dfv_app decode <in> --raw <out.raw> [--trace]",
            "dfv_app info <in> [--json] [--trace]",
            "dfv_app --help | -h",
            "dfv_app --version",
        ] {
            assert!(words::HELP.contains(line), "{line}");
        }
        assert!(!words::HELP.contains("--test-"));
    }

    #[test]
    fn version_text() {
        let core = dfv_core::dfv_version();
        assert_eq!(
            words::version(),
            format!("dfv_app {} (dfv_core {}.{})", env!("CARGO_PKG_VERSION"), core >> 16, core & 0xFFFF)
        );
        assert!(words::version().starts_with("dfv_app 0.1.0 (dfv_core 2."));
    }

    #[test]
    fn decode_and_info() {
        assert_eq!(
            parse_strs(&["decode", "a.jpg", "--raw", "o.raw"]),
            Ok(Command::Decode(Decode { input: os("a.jpg"), raw: os("o.raw"), trace: false }))
        );
        assert_eq!(
            parse_strs(&["decode", "--trace", "--raw", "o.raw", "a.jpg"]),
            Ok(Command::Decode(Decode { input: os("a.jpg"), raw: os("o.raw"), trace: true }))
        );
        assert_eq!(
            parse_strs(&["info", "a.jpg"]),
            Ok(Command::Info(Info { input: os("a.jpg"), json: false, trace: false }))
        );
        assert_eq!(
            parse_strs(&["info", "--json", "a.jpg", "--trace"]),
            Ok(Command::Info(Info { input: os("a.jpg"), json: true, trace: true }))
        );
        // `--raw` takes any value as its path, even one starting with '-'.
        assert!(matches!(parse_strs(&["decode", "a", "--raw", "-x.raw"]), Ok(Command::Decode(d)) if d.raw == os("-x.raw")));
    }

    // --- convert's defaults and every option ---------------------------------

    #[test]
    fn convert_defaults() {
        let c = convert(&["convert", "in.tif", "out.jpg"]);
        assert_eq!(
            c,
            Convert {
                input: os("in.tif"),
                output: os("out.jpg"),
                format: "jpeg",
                quality: None,
                lossless: false,
                subsampling: Subsampling::S444,
                size: None,
                box_: None,
                angle: 0.0,
                ppi: None,
                linear: false,
                colour: Colour::Auto,
                trace: false,
                testing: Testing::default(),
            }
        );
    }

    #[test]
    fn format_option_and_names() {
        for (key, _) in FORMATS {
            assert_eq!(convert(&["convert", "a", "b.out", "--format", key]).format, key);
        }
        assert_eq!(convert(&["convert", "a", "b", "--format", "PNG"]).format, "png");
        // --format wins over the name.
        assert_eq!(convert(&["convert", "a", "b.jpg", "--format", "tiff"]).format, "tiff");
        for (name, key) in [
            ("o.jpg", "jpeg"), ("o.JPEG", "jpeg"), ("o.jpe", "jpeg"), ("o.jfif", "jpeg"),
            ("o.png", "png"), ("o.tif", "tiff"), ("o.TIFF", "tiff"), ("o.webp", "webp"),
            ("o.jxl", "jxl"), ("o.avif", "avif"), ("o.jp2", "jp2"), ("o.j2k", "jp2"),
            ("o.jxr", "jxr"), ("o.wdp", "jxr"), ("o.hdp", "jxr"), ("o.gif", "gif"),
            ("o.bmp", "bmp"), ("o.tga", "tga"), ("o.qoi", "qoi"), ("o.ppm", "ppm"),
            ("o.fits", "fits"), ("o.fit", "fits"), ("o.fts", "fits"), ("o.pdf", "pdf"),
            ("o.ico", "ico"), (r"C:\x.d\y.png", "png"), ("dir/o.tar.jpg", "jpeg"), ("..o.png", "png"),
            // ntpath.splitext ignores the drive: ('C:', '.png'), ('C:.', '.png').
            ("C:.png", "png"), ("C:..png", "png"),
        ] {
            assert_eq!(format_for_path(name), Some(key), "{name}");
            assert_eq!(convert(&["convert", "a", name]).format, key, "{name}");
        }
        for name in ["o", "o.raw", ".png", "..png", r"dir.png\o", "dir.png/o", "o.png.", "C:", r"C:x\.png"] {
            assert_eq!(format_for_path(name), None, "{name}");
        }
    }

    #[test]
    fn base_names() {
        assert_eq!(base_name(r"C:\a\b.jpg"), "b.jpg");
        assert_eq!(base_name("a/b/c.png"), "c.png");
        assert_eq!(base_name("C:c.png"), "c.png");
        assert_eq!(base_name("dir/"), "");
        assert_eq!(base_name("plain"), "plain");
    }

    #[test]
    fn quality() {
        for (v, q) in [("1", 1), ("95", 95), ("100", 100), ("007", 7), ("+50", 50)] {
            assert_eq!(convert(&["convert", "a", "b.jpg", "--quality", v]).quality, Some(q));
        }
    }

    #[test]
    fn lossless_linear_trace_flags() {
        let c = convert(&["convert", "--lossless", "a", "--linear", "b.png", "--trace"]);
        assert!(c.lossless && c.linear && c.trace);
    }

    #[test]
    fn subsampling() {
        for (v, s, f) in [("444", Subsampling::S444, (1, 1)), ("422", Subsampling::S422, (2, 1)), ("420", Subsampling::S420, (2, 2))] {
            let c = convert(&["convert", "a", "b.jpg", "--subsampling", v]);
            assert_eq!((c.subsampling, c.subsampling.factors()), (s, f));
        }
        assert_eq!(convert(&["convert", "a", "b", "--format", "jpeg", "--subsampling", "420"]).subsampling, Subsampling::S420);
    }

    #[test]
    fn size() {
        assert_eq!(convert(&["convert", "a", "b.png", "--size", "640x480"]).size, Some((640, 480)));
        assert_eq!(convert(&["convert", "a", "b.png", "--size", "1X1"]).size, Some((1, 1)));
        assert_eq!(convert(&["convert", "a", "b.png", "--size", "4294967295x2"]).size, Some((u32::MAX, 2)));
    }

    #[test]
    fn crop_and_box() {
        let c = convert(&["convert", "a", "b.png", "--crop", "10,20,30,41"]);
        assert_eq!(c.box_, Some([25.0, 40.5, 30.0, 41.0]));
        let c = convert(&["convert", "a", "b.png", "--crop", "-10.5, 0, 0.25, 1e3"]);
        assert_eq!(c.box_, Some([-10.5 + 0.125, 500.0, 0.25, 1000.0]));
        // The doubles are those Python's float() reads from repr() strings.
        let c = convert(&["convert", "a", "b.png", "--box", "1234.5678901234567,0.1,999.9999999999999,3.3333333333333335"]);
        assert_eq!(c.box_, Some([1234.5678901234567, 0.1, 999.9999999999999, 3.3333333333333335]));
    }

    #[test]
    fn angle() {
        for (v, a) in [("0", 0.0), ("-45", -45.0), ("12.5", 12.5), ("1e-7", 1e-7), ("360.25", 360.25)] {
            assert_eq!(convert(&["convert", "a", "b.png", "--angle", v]).angle, a);
        }
    }

    #[test]
    fn ppi() {
        for (v, p) in [("1", 1.0), ("300", 300.0), ("72.5", 72.5), ("101600", 101600.0), ("25400000", 25_400_000.0)] {
            assert_eq!(convert(&["convert", "a", "b.png", "--ppi", v]).ppi, Some(p));
        }
    }

    #[test]
    fn colour() {
        assert_eq!(convert(&["convert", "a", "b.png", "--colour", "srgb"]).colour, Colour::Srgb);
        assert_eq!(convert(&["convert", "a", "b.png", "--colour", "auto"]).colour, Colour::Auto);
        assert_eq!(convert(&["convert", "a", "b.png", "--color", "srgb"]).colour, Colour::Srgb);
    }

    #[test]
    fn test_only_options() {
        let c = convert(&[
            "convert", "a", "b.tif", "--test-ram", "123456789", "--test-bigtiff-from", "1000",
            "--test-workers", "3", "--test-no-overlap", "--test-dump-pixels", "p.rgb",
        ]);
        assert_eq!(
            c.testing,
            Testing { ram: Some(123456789), bigtiff_from: Some(1000), workers: Some(3), no_overlap: true, dump_pixels: Some(os("p.rgb")) }
        );
    }

    #[test]
    fn options_anywhere_and_double_dash() {
        let c = convert(&["convert", "--quality", "80", "a.png", "--ppi", "300", "b.jpg", "--trace"]);
        assert_eq!((c.input, c.output, c.quality, c.ppi, c.trace), (os("a.png"), os("b.jpg"), Some(80), Some(300.0), true));
        let c = convert(&["convert", "--angle", "-30", "--", "-in.png", "-out.png"]);
        assert_eq!((c.input, c.output, c.angle, c.format), (os("-in.png"), os("-out.png"), -30.0, "png"));
        // A lone '-' is a file name.
        assert_eq!(convert(&["convert", "-", "b.png"]).input, os("-"));
    }

    #[cfg(windows)]
    #[test]
    fn names_that_are_not_unicode() {
        use std::os::windows::ffi::OsStringExt;
        let odd = OsString::from_wide(&[0x61, 0xD800, 0x2E, 0x70, 0x6E, 0x67]); // "a\u{D800}.png"
        let c = match parse(vec![os("convert"), odd.clone(), odd.clone()]) {
            Ok(Command::Convert(c)) => c,
            other => panic!("{other:?}"),
        };
        assert_eq!((c.input, c.output, c.format), (odd.clone(), odd, "png"));
    }

    // --- Every usage error of §3.3, the exact text -----------------------------

    #[test]
    fn usage_no_command() {
        assert_eq!(err(&["--quality", "5"]), "dfv_app: no command given. See dfv_app --help.");
        assert_eq!(err(&["--trace"]), "dfv_app: no command given. See dfv_app --help.");
        assert_eq!(err(&["--", "convert"]), "dfv_app: no command given. See dfv_app --help.");
        assert_eq!(err(&["--bogus"]), "dfv_app: unknown option '--bogus'. See dfv_app --help.");
    }

    #[test]
    fn usage_unknown_command() {
        // One lone word is a file for the viewer (one_lone_path_opens_the_viewer);
        // with more arguments an unknown first word is still a usage error.
        assert_eq!(err(&["photo.jpg", "x"]), "dfv_app: unknown command 'photo.jpg'. See dfv_app --help.");
        assert_eq!(err(&["nonsense", "a", "b"]), "dfv_app: unknown command 'nonsense'. See dfv_app --help.");
        assert_eq!(err(&["Convert", "a", "b"]), "dfv_app: unknown command 'Convert'. See dfv_app --help.");
        assert_eq!(err(&["-"]), "dfv_app: unknown command '-'. See dfv_app --help.");
    }

    #[test]
    fn usage_missing_files() {
        for args in [&["convert"][..], &["convert", "a.png"], &["convert", "--trace", "a.png"]] {
            assert_eq!(err(args), "dfv_app: convert needs a picture to read and a file to write. See dfv_app --help.");
        }
        assert_eq!(err(&["decode"]), "dfv_app: decode needs a picture to read. See dfv_app --help.");
        assert_eq!(err(&["decode", "--raw", "o.raw"]), "dfv_app: decode needs a picture to read. See dfv_app --help.");
        assert_eq!(err(&["info"]), "dfv_app: info needs a picture to read. See dfv_app --help.");
        assert_eq!(err(&["info", "--json"]), "dfv_app: info needs a picture to read. See dfv_app --help.");
    }

    #[test]
    fn usage_decode_needs_raw() {
        let want = "dfv_app: decode needs --raw and a file to write the pixels to. See dfv_app --help.";
        assert_eq!(err(&["decode", "a.jpg"]), want);
        assert_eq!(err(&["decode", "a.jpg", "--raw"]), want);
    }

    #[test]
    fn usage_too_many_files() {
        assert_eq!(err(&["convert", "a", "b.png", "c"]), "dfv_app: unexpected argument 'c'. See dfv_app --help.");
        assert_eq!(err(&["info", "a", "b"]), "dfv_app: unexpected argument 'b'. See dfv_app --help.");
        assert_eq!(err(&["decode", "a", "b", "--raw", "o"]), "dfv_app: unexpected argument 'b'. See dfv_app --help.");
    }

    #[test]
    fn usage_unknown_option() {
        for (args, v) in [
            (&["convert", "a", "b.png", "--bogus"][..], "--bogus"),
            (&["convert", "a", "b.png", "-q"], "-q"),
            (&["convert", "a", "b.png", "--quality=5"], "--quality=5"),
            (&["convert", "a", "b.png", "--json"], "--json"),
            (&["convert", "a", "b.png", "--raw", "x"], "--raw"),
            (&["info", "a", "--quality", "5"], "--quality"),
            (&["info", "a", "--raw", "x"], "--raw"),
            (&["info", "a", "--test-ram", "5"], "--test-ram"),
            (&["decode", "a", "--json"], "--json"),
            (&["decode", "a", "--raw", "o", "--colour", "srgb"], "--colour"),
        ] {
            assert_eq!(err(args), format!("dfv_app: unknown option '{v}'. See dfv_app --help."), "{args:?}");
        }
    }

    #[test]
    fn usage_needs_a_value() {
        for opt in [
            "--format", "--quality", "--subsampling", "--size", "--crop", "--box", "--angle", "--ppi",
            "--colour", "--color", "--test-ram", "--test-bigtiff-from", "--test-workers", "--test-dump-pixels",
        ] {
            assert_eq!(err(&["convert", "a", "b.jpg", opt]), format!("dfv_app: {opt} needs a value. See dfv_app --help."));
        }
    }

    #[test]
    fn usage_given_twice() {
        for (args, opt) in [
            (&["convert", "a", "b.jpg", "--quality", "5", "--quality", "6"][..], "--quality"),
            (&["convert", "a", "b.jpg", "--trace", "--trace"], "--trace"),
            (&["convert", "a", "b.jpg", "--lossless", "--lossless"], "--lossless"),
            (&["convert", "a", "b.jpg", "--linear", "--linear"], "--linear"),
            (&["convert", "a", "b.jpg", "--format", "png", "--format", "png"], "--format"),
            (&["convert", "a", "b.jpg", "--subsampling", "420", "--subsampling", "420"], "--subsampling"),
            (&["convert", "a", "b.jpg", "--size", "1x1", "--size", "1x1"], "--size"),
            (&["convert", "a", "b.jpg", "--crop", "0,0,1,1", "--crop", "0,0,1,1"], "--crop"),
            (&["convert", "a", "b.jpg", "--box", "0,0,1,1", "--box", "0,0,1,1"], "--box"),
            (&["convert", "a", "b.jpg", "--angle", "1", "--angle", "1"], "--angle"),
            (&["convert", "a", "b.jpg", "--ppi", "1", "--ppi", "1"], "--ppi"),
            (&["convert", "a", "b.jpg", "--colour", "auto", "--colour", "auto"], "--colour"),
            (&["convert", "a", "b.jpg", "--colour", "auto", "--color", "auto"], "--color"),
            (&["convert", "a", "b.jpg", "--color", "auto", "--colour", "auto"], "--colour"),
            (&["convert", "a", "b.jpg", "--test-no-overlap", "--test-no-overlap"], "--test-no-overlap"),
            (&["convert", "a", "b.jpg", "--test-ram", "1", "--test-ram", "1"], "--test-ram"),
            (&["info", "a", "--json", "--json"], "--json"),
            (&["decode", "a", "--raw", "o", "--raw", "o"], "--raw"),
            // Twice is found before the value is looked at.
            (&["convert", "a", "b.jpg", "--quality", "5", "--quality"], "--quality"),
        ] {
            assert_eq!(err(args), format!("dfv_app: {opt} is given twice. See dfv_app --help."), "{args:?}");
        }
    }

    #[test]
    fn usage_bad_quality() {
        for v in ["0", "101", "-5", "9.5", "abc", "", "1e2", "99999999999"] {
            assert_eq!(
                err(&["convert", "a", "b.jpg", "--quality", v]),
                format!("dfv_app: --quality must be a whole number from 1 to 100, not '{v}'. See dfv_app --help.")
            );
        }
    }

    #[test]
    fn usage_bad_subsampling() {
        for v in ["411", "440", "4:2:0", "", "420 "] {
            assert_eq!(
                err(&["convert", "a", "b.jpg", "--subsampling", v]),
                format!("dfv_app: --subsampling must be 444, 422 or 420, not '{v}'. See dfv_app --help.")
            );
        }
    }

    #[test]
    fn usage_subsampling_jpeg_only() {
        let want = "dfv_app: --subsampling is for JPEG only. See dfv_app --help.";
        assert_eq!(err(&["convert", "a", "b.png", "--subsampling", "444"]), want);
        assert_eq!(err(&["convert", "a", "b.jpg", "--format", "tiff", "--subsampling", "420"]), want);
    }

    #[test]
    fn usage_bad_size() {
        for v in ["0x5", "5x0", "5", "5x", "x5", "-1x5", "1.5x2", "5x5x5", "axb", "4294967296x1", ""] {
            assert_eq!(
                err(&["convert", "a", "b.png", "--size", v]),
                format!("dfv_app: --size must be WIDTHxHEIGHT in whole pixels, at least 1 each, not '{v}'. See dfv_app --help.")
            );
        }
    }

    #[test]
    fn usage_bad_crop() {
        for v in ["1,2,3", "1,2,3,4,5", "1,2,0,4", "1,2,3,-4", "a,2,3,4", "inf,2,3,4", "1,nan,3,4", "1.7e308,0,1e308,1", ""] {
            assert_eq!(
                err(&["convert", "a", "b.png", "--crop", v]),
                format!("dfv_app: --crop must be X,Y,WIDTH,HEIGHT in pixels, with WIDTH and HEIGHT over 0, not '{v}'. See dfv_app --help.")
            );
        }
    }

    #[test]
    fn usage_bad_box() {
        for v in ["1,2,3", "1,2,0,4", "1,2,3,0", "1,2,-3,4", "1,2,3,inf", "x,y,w,h", ""] {
            assert_eq!(
                err(&["convert", "a", "b.png", "--box", v]),
                format!("dfv_app: --box must be CENTRE_X,CENTRE_Y,WIDTH,HEIGHT in pixels, with WIDTH and HEIGHT over 0, not '{v}'. See dfv_app --help.")
            );
        }
    }

    #[test]
    fn usage_crop_and_box() {
        let want = "dfv_app: --crop and --box can't be used together. See dfv_app --help.";
        assert_eq!(err(&["convert", "a", "b.png", "--crop", "0,0,1,1", "--box", "0,0,1,1"]), want);
        assert_eq!(err(&["convert", "a", "b.png", "--box", "0,0,1,1", "--crop", "0,0,1,1"]), want);
    }

    #[test]
    fn usage_bad_angle() {
        for v in ["inf", "-inf", "nan", "ten", "", "1e400"] {
            assert_eq!(
                err(&["convert", "a", "b.png", "--angle", v]),
                format!("dfv_app: --angle must be a number of degrees, not '{v}'. See dfv_app --help.")
            );
        }
    }

    #[test]
    fn usage_bad_ppi() {
        for v in ["0", "0.99", "25400000.5", "-300", "inf", "nan", "lots", ""] {
            assert_eq!(
                err(&["convert", "a", "b.png", "--ppi", v]),
                format!("dfv_app: --ppi must be a number from 1 to 25,400,000, not '{v}'. See dfv_app --help.")
            );
        }
    }

    #[test]
    fn usage_bad_colour() {
        for (opt, v) in [("--colour", "rgb"), ("--color", "sRGB"), ("--colour", "")] {
            assert_eq!(
                err(&["convert", "a", "b.png", opt, v]),
                format!("dfv_app: --colour must be auto or srgb, not '{v}'. See dfv_app --help.")
            );
        }
    }

    #[test]
    fn usage_bad_format() {
        for v in ["jpg", "tif", "raw", ""] {
            assert_eq!(
                err(&["convert", "a", "b.png", "--format", v]),
                format!("dfv_app: --format must be one of jpeg, png, tiff, webp, jxl, avif, jp2, jxr, gif, bmp, tga, qoi, ppm, fits, pdf, ico, not '{v}'. See dfv_app --help.")
            );
        }
        // The list in the words is FORMATS' keys, in order.
        let keys: Vec<&str> = FORMATS.iter().map(|(k, _)| *k).collect();
        assert!(words::bad_format("x").contains(&keys.join(", ")));
    }

    #[test]
    fn usage_format_from_name() {
        assert_eq!(
            err(&["convert", "a.png", r"C:\out\picture.raw"]),
            "dfv_app: can't tell the format from the name 'picture.raw': add --format. See dfv_app --help."
        );
        assert_eq!(
            err(&["convert", "a.png", "noext"]),
            "dfv_app: can't tell the format from the name 'noext': add --format. See dfv_app --help."
        );
    }

    #[test]
    fn bad_test_option_values() {
        assert_eq!(
            err(&["convert", "a", "b.png", "--test-ram", "-1"]),
            "dfv_app: --test-ram must be a whole number of bytes, not '-1'. See dfv_app --help."
        );
        assert_eq!(
            err(&["convert", "a", "b.tif", "--test-bigtiff-from", "2GB"]),
            "dfv_app: --test-bigtiff-from must be a whole number of bytes, not '2GB'. See dfv_app --help."
        );
        assert_eq!(
            err(&["convert", "a", "b.png", "--test-workers", "0"]),
            "dfv_app: --test-workers must be a whole number from 1 to 1024, not '0'. See dfv_app --help."
        );
    }

    #[test]
    fn first_problem_left_to_right() {
        // An option's value is checked where it stands, before the files are counted.
        assert_eq!(
            err(&["convert", "--quality", "0"]),
            "dfv_app: --quality must be a whole number from 1 to 100, not '0'. See dfv_app --help."
        );
        assert_eq!(
            err(&["convert", "a", "b.png", "--ppi", "0", "--quality", "0"]),
            "dfv_app: --ppi must be a number from 1 to 25,400,000, not '0'. See dfv_app --help."
        );
    }

    #[test]
    fn format_names() {
        // [(k, f.name) for k, f in formats.SAVE.items()], printed by the .venv Python.
        let python = [
            ("jpeg", "JPEG"), ("png", "PNG"), ("tiff", "TIFF"), ("webp", "WebP"), ("jxl", "JPEG XL"),
            ("avif", "AVIF"), ("jp2", "JPEG 2000"), ("jxr", "JPEG XR"), ("gif", "GIF"), ("bmp", "BMP"),
            ("tga", "TGA"), ("qoi", "QOI"), ("ppm", "PPM"), ("fits", "FITS"), ("pdf", "PDF"), ("ico", "ICO"),
        ];
        assert_eq!(FORMATS.map(|(k, _)| (k, format_name(k))), python);
        assert_eq!(
            words::not_yet_format(format_name("gif")),
            "Not yet: this tool can't save GIF yet. Deep Field Viewer's window can."
        );
        assert_eq!(
            words::not_yet_format(format_name("webp")),
            "Not yet: this tool can't save WebP yet. Deep Field Viewer's window can."
        );
    }
}
