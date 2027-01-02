//! The command line (PHASE2_DESIGN §3, PHASE6_DESIGN 6.5): `convert`,
//! `decode`, `info`, `formats`, `--help`, `--version`, and the hidden
//! test-only options of §3.2.
//!
//! - The command comes first. Options may come before, between or after the
//!   file names; `--` ends the options. Every option may be given once;
//!   `--color` is accepted for `--colour`.
//! - File names stay `OsString`s, so any Windows name works.
//! - Every problem is a usage error (exit 2) with the words of §3.3.
//! - An option that is right but whose work isn't built is not refused here:
//!   the command answers "not yet" (exit 3).

use std::ffi::OsString;
use std::path::Path;

use dfv_engine::export::{formats, pages};
use dfv_engine::fit::{Mode, Want};
use dfv_engine::meta::Remove;

use crate::batch::{Batch, IfExists};
use crate::shared::opens_viewer;
use crate::words;

pub use dfv_jobs::ask::{Colour, Convert, Subsampling, Testing};
pub use dfv_jobs::failure::base_name;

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
    Batch(Batch),
    Decode(Decode),
    Info(Info),
    Formats { json: bool },
    Thumbnails(Thumbnails),
}

/// Who makes the Explorer's small pictures.
#[derive(Debug, Clone, PartialEq)]
pub struct Thumbnails {
    /// One of `THUMBNAILS`.
    pub word: &'static str,
    pub all_users: bool,
    pub test_hive: Option<OsString>,
}

pub const THUMBNAILS: [&str; 3] = ["missing", "all", "off"];

/// A usage error: the `problem` of `words::usage`.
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
    Formats,
    Thumbnails,
}

impl Cmd {
    fn name(self) -> &'static str {
        match self {
            Cmd::Convert => "convert",
            Cmd::Decode => "decode",
            Cmd::Info => "info",
            Cmd::Formats => "formats",
            Cmd::Thumbnails => "thumbnails",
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
    Fit,
    Cover,
    Crop,
    Box,
    Angle,
    Ppi,
    Linear,
    Colour,
    Depth,
    Page,
    RemoveLocation,
    KeepLocation,
    RemoveDetails,
    To,
    Out,
    Recurse,
    IfExists,
    Trace,
    Raw,
    Json,
    AllUsers,
    TestHive,
    TestRam,
    TestBigtiffFrom,
    TestWorkers,
    TestNoOverlap,
    TestDumpPixels,
    TestWebpRefuse,
}

impl Opt {
    fn lookup(name: &str) -> Option<Opt> {
        Some(match name {
            "--format" => Opt::Format,
            "--quality" => Opt::Quality,
            "--lossless" => Opt::Lossless,
            "--subsampling" => Opt::Subsampling,
            "--size" => Opt::Size,
            "--fit" => Opt::Fit,
            "--cover" => Opt::Cover,
            "--crop" => Opt::Crop,
            "--box" => Opt::Box,
            "--angle" => Opt::Angle,
            "--ppi" => Opt::Ppi,
            "--linear" => Opt::Linear,
            "--colour" | "--color" => Opt::Colour,
            "--depth" => Opt::Depth,
            "--page" => Opt::Page,
            "--remove-location" => Opt::RemoveLocation,
            "--keep-location" => Opt::KeepLocation,
            "--remove-details" => Opt::RemoveDetails,
            "--to" => Opt::To,
            "--out" => Opt::Out,
            "--recurse" => Opt::Recurse,
            "--if-exists" => Opt::IfExists,
            "--trace" => Opt::Trace,
            "--raw" => Opt::Raw,
            "--json" => Opt::Json,
            "--all-users" => Opt::AllUsers,
            "--test-hive" => Opt::TestHive,
            "--test-ram" => Opt::TestRam,
            "--test-bigtiff-from" => Opt::TestBigtiffFrom,
            "--test-workers" => Opt::TestWorkers,
            "--test-no-overlap" => Opt::TestNoOverlap,
            "--test-dump-pixels" => Opt::TestDumpPixels,
            "--test-webp-refuse" => Opt::TestWebpRefuse,
            _ => return None,
        })
    }

    fn takes_value(self) -> bool {
        !matches!(
            self,
            Opt::Lossless
                | Opt::Linear
                | Opt::RemoveLocation
                | Opt::KeepLocation
                | Opt::RemoveDetails
                | Opt::Recurse
                | Opt::Trace
                | Opt::Json
                | Opt::AllUsers
                | Opt::TestNoOverlap
                | Opt::TestWebpRefuse
        )
    }

    fn for_command(self, cmd: Cmd) -> bool {
        match self {
            Opt::Trace => !matches!(cmd, Cmd::Formats | Cmd::Thumbnails),
            // (`decode` takes the file to write, `convert` "preview".)
            Opt::Raw => matches!(cmd, Cmd::Decode | Cmd::Convert),
            Opt::Json => !matches!(cmd, Cmd::Decode | Cmd::Thumbnails),
            Opt::AllUsers | Opt::TestHive => cmd == Cmd::Thumbnails,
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

/// A box that the picture is to fit in or to fill. One number is both sides: all that a
/// file manager says of a thumbnail's size.
fn parse_box(v: &str) -> Option<(u32, u32)> {
    let side = || v.trim().parse().ok().filter(|n| *n >= 1).map(|n| (n, n));
    parse_size(v).or_else(side)
}

/// The format that `--format` or `--to` (`opt`) names.
fn parse_format(opt: &str, v: &str) -> Result<&'static str, Usage> {
    // (A name that isn't Unicode has U+FFFD here, which no key has.)
    formats::save(&v.to_lowercase()).map(|f| f.key).ok_or_else(|| Usage(words::bad_format(opt, v)))
}

/// What the options set, before the command's own checks.
#[derive(Default)]
struct Given {
    all_users: bool,
    test_hive: Option<OsString>,
    format: Option<&'static str>,
    quality: Option<u32>,
    lossless: bool,
    subsampling: Option<Subsampling>,
    size: Option<(u32, u32)>,
    fit: Option<Want>,
    box_: Option<[f64; 4]>,
    angle: Option<f64>,
    ppi: Option<f64>,
    linear: bool,
    colour: Option<Colour>,
    eight_bits: bool,
    page: Option<u32>,
    raw_preview: bool,
    remove: Remove,
    to: Option<&'static str>,
    out: Option<OsString>,
    recurse: bool,
    if_exists: Option<IfExists>,
    trace: bool,
    raw: Option<OsString>,
    json: bool,
    testing: Testing,
}

impl Given {
    /// `convert` of one picture, or of each one of many.
    fn convert(self, input: OsString, output: OsString, format: &'static str) -> Result<Convert, Usage> {
        if self.subsampling.is_some() && format != "jpeg" {
            return Err(Usage(words::subsampling_jpeg_only()));
        }
        if self.box_.is_none() && self.angle.is_some_and(|a| a != 0.0) {
            return Err(Usage(words::angle_needs_a_crop()));
        }
        if self.testing.webp_refuse && format != "webp" {
            return Err(Usage(words::webp_refuse_webp_only()));
        }
        Ok(Convert {
            input,
            output,
            format,
            quality: self.quality,
            own_quality: false,
            lossless: self.lossless,
            subsampling: self.subsampling.unwrap_or(Subsampling::S444),
            size: self.size,
            fit: self.fit,
            box_: self.box_,
            angle: self.angle.unwrap_or(0.0),
            ppi: self.ppi,
            linear: self.linear,
            colour: self.colour.unwrap_or(Colour::Auto),
            tag: true,
            eight_bits: self.eight_bits,
            page: self.page,
            raw_preview: self.raw_preview,
            remove: self.remove,
            limits: None,
            trace: self.trace,
            testing: self.testing,
        })
    }
}

/// The viewer, if that is what these arguments ask for: `opens_viewer`, by
/// which the console helper judges too. Looks at the arguments only, so `main`
/// can call it before anything of the command line is set up.
pub fn viewer(args: &[OsString]) -> Option<Command> {
    let first = args.first();
    opens_viewer(args.len(), first.map_or(b"", |a| a.as_encoded_bytes())).then(|| Command::View(first.cloned()))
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
        Some("formats") => Cmd::Formats,
        Some("thumbnails") => Cmd::Thumbnails,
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
        let sizes = [Opt::Size, Opt::Fit, Opt::Cover];
        if sizes.contains(&opt) && sizes.iter().any(|size| seen.contains(size)) {
            return Err(Usage(words::one_size()));
        }
        seen.push(opt);
        if !opt.takes_value() {
            match opt {
                Opt::Lossless => given.lossless = true,
                Opt::Linear => given.linear = true,
                Opt::RemoveLocation => given.remove.location = true,
                // (Asked for both, it goes.)
                Opt::KeepLocation => given.remove.location = seen.contains(&Opt::RemoveLocation),
                Opt::RemoveDetails => given.remove.all = true,
                Opt::Recurse => given.recurse = true,
                Opt::Trace => given.trace = true,
                Opt::Json => given.json = true,
                Opt::AllUsers => given.all_users = true,
                Opt::TestNoOverlap => given.testing.no_overlap = true,
                Opt::TestWebpRefuse => given.testing.webp_refuse = true,
                _ => unreachable!("an option without a value"),
            }
            continue;
        }
        let Some(value) = rest.next() else {
            return Err(Usage(if opt == Opt::Raw && cmd == Cmd::Decode {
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
            Opt::Format => given.format = Some(parse_format(&name, v)?),
            Opt::To => given.to = Some(parse_format(&name, v)?),
            Opt::Out => given.out = Some(value.clone()),
            Opt::IfExists => {
                given.if_exists = Some(match text {
                    Some("skip") => IfExists::Skip,
                    Some("rename") => IfExists::Rename,
                    Some("replace") => IfExists::Replace,
                    _ => return Err(Usage(words::bad_if_exists(v))),
                });
            }
            Opt::Depth if text == Some("8") => given.eight_bits = true,
            Opt::Depth => return Err(Usage(words::bad_depth(v))),
            Opt::Page => {
                let n = text.and_then(|t| t.trim().parse::<u32>().ok()).and_then(|n| n.checked_sub(1));
                given.page = Some(n.ok_or_else(|| Usage(words::bad_page(v)))?);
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
            Opt::Fit | Opt::Cover => {
                let (w, h) = text.and_then(parse_box).ok_or_else(|| Usage(words::bad_fit(&name, v)))?;
                let mode = if opt == Opt::Fit { Mode::Inside } else { Mode::Cover };
                given.fit = Some(Want { width: Some(w), height: Some(h), mode, enlarge: false });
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
            Opt::Raw if cmd == Cmd::Decode => given.raw = Some(value.clone()),
            Opt::Raw if text == Some("preview") => given.raw_preview = true,
            Opt::Raw => return Err(Usage(words::bad_raw(v))),
            Opt::TestHive => given.test_hive = Some(value.clone()),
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
            Opt::Lossless
            | Opt::Linear
            | Opt::RemoveLocation
            | Opt::KeepLocation
            | Opt::RemoveDetails
            | Opt::Recurse
            | Opt::Trace
            | Opt::Json
            | Opt::AllUsers
            | Opt::TestNoOverlap
            | Opt::TestWebpRefuse => unreachable!(),
        }
    }

    // Many files into a folder (PHASE6_DESIGN 6.5).
    let out = given.out.take();
    // (`--out album.pdf` says the format, too.)
    let book = out.as_ref().and_then(|out| formats::format_for_path(Path::new(out))).filter(|f| pages::takes(f.key));
    match (given.to.or(book.map(|f| f.key)), out) {
        (Some(format), Some(out)) => {
            if given.format.is_some() {
                return Err(Usage(words::format_and_to()));
            }
            if files.is_empty() {
                return Err(Usage(words::convert_needs_any()));
            }
            // (A variable of a script that isn't set, not the current folder.)
            if out.is_empty() {
                return Err(Usage(words::needs_value("--out")));
            }
            if files.iter().any(|f| f.is_empty()) {
                return Err(Usage(words::unexpected_argument("")));
            }
            return Ok(Command::Batch(Batch {
                inputs: files,
                out,
                recurse: given.recurse,
                // (Loses nothing: no file is written over, none is left out.)
                if_exists: given.if_exists.unwrap_or(IfExists::Rename),
                json: given.json,
                each: given.convert(OsString::new(), OsString::new(), format)?,
            }));
        }
        (None, None) if given.recurse => return Err(Usage(words::many_only("--recurse"))),
        (None, None) if given.if_exists.is_some() => return Err(Usage(words::many_only("--if-exists"))),
        (None, None) if given.json && cmd == Cmd::Convert => return Err(Usage(words::many_only("--json"))),
        (None, None) => {}
        _ => return Err(Usage(words::to_and_out())),
    }

    let wanted = match cmd {
        Cmd::Convert => 2,
        Cmd::Decode | Cmd::Info | Cmd::Thumbnails => 1,
        Cmd::Formats => 0,
    };
    if files.len() < wanted {
        return Err(Usage(match cmd {
            Cmd::Convert => words::convert_needs_files(),
            Cmd::Thumbnails => words::thumbnails_word(),
            _ => words::needs_picture(cmd.name()),
        }));
    }
    if let Some(extra) = files.get(wanted) {
        return Err(Usage(words::unexpected_argument(&lossy(extra))));
    }
    let mut files = files.into_iter();
    let mut file = || files.next().expect("counted");

    match cmd {
        Cmd::Convert => {
            let (input, output) = (file(), file());
            let named = formats::format_for_path(Path::new(&output));
            let format = match given.format {
                Some(key) => key,
                None => named.ok_or_else(|| Usage(words::format_from_name(base_name(&lossy(&output)))))?.key,
            };
            Ok(Command::Convert(given.convert(input, output, format)?))
        }
        Cmd::Decode => {
            let raw = given.raw.ok_or_else(|| Usage(words::decode_needs_raw()))?;
            Ok(Command::Decode(Decode { input: file(), raw, trace: given.trace }))
        }
        Cmd::Info => Ok(Command::Info(Info { input: file(), json: given.json, trace: given.trace })),
        Cmd::Formats => Ok(Command::Formats { json: given.json }),
        Cmd::Thumbnails => {
            let word = file().into_string().ok().and_then(|w| THUMBNAILS.into_iter().find(|t| *t == w));
            let word = word.ok_or_else(|| Usage(words::thumbnails_word()))?;
            Ok(Command::Thumbnails(Thumbnails { word, all_users: given.all_users, test_hive: given.test_hive }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dfv_engine::meta::KEEP_LOCATION;

    fn parse_strs(args: &[&str]) -> Result<Command, Usage> {
        parse(args.iter().map(OsString::from))
    }

    /// `text` with this test program's own name put back to dfv_app.
    fn as_dfv_app(text: String) -> String {
        text.replace(&words::program(), "dfv_app")
    }

    /// The full stderr line of a usage error.
    fn err(args: &[&str]) -> String {
        match parse_strs(args) {
            Err(u) => as_dfv_app(u.text()),
            Ok(c) => panic!("{args:?} parsed as {c:?}"),
        }
    }

    fn convert(args: &[&str]) -> Convert {
        match parse_strs(args) {
            Ok(Command::Convert(c)) => c,
            other => panic!("{args:?}: {other:?}"),
        }
    }

    fn batch(args: &[&str]) -> Batch {
        match parse_strs(args) {
            Ok(Command::Batch(b)) => b,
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
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStringExt;
            let odd = OsString::from_wide(&[0x61, 0xD800, 0x2E, 0x70, 0x6E, 0x67]);
            assert_eq!(parse(vec![odd.clone()]), Ok(Command::View(Some(odd))));
        }
    }

    #[test]
    fn lone_words_that_stay_the_command_line() {
        // A command alone, an option alone, and `-` alone (it starts with `-`).
        assert_eq!(err(&["convert"]), "dfv_app: convert needs a picture to read and a file to write. See dfv_app --help.");
        assert_eq!(err(&["info"]), "dfv_app: info needs a picture to read. See dfv_app --help.");
        assert_eq!(err(&["decode"]), "dfv_app: decode needs a picture to read. See dfv_app --help.");
        assert_eq!(err(&["-"]), "dfv_app: unknown command '-'. See dfv_app --help.");
        assert_eq!(parse_strs(&["formats"]), Ok(Command::Formats { json: false }));
        assert_eq!(err(&["--"]), "dfv_app: no command given. See dfv_app --help.");
        assert_eq!(err(&["--trace"]), "dfv_app: no command given. See dfv_app --help.");
        assert_eq!(err(&["--bogus"]), "dfv_app: unknown option '--bogus'. See dfv_app --help.");
        assert_eq!(parse_strs(&["--help"]), Ok(Command::Help));
        assert_eq!(parse_strs(&["-h"]), Ok(Command::Help));
        assert_eq!(parse_strs(&["--version"]), Ok(Command::Version));
        for args in [&["convert"][..], &["formats"], &["-"], &["--help"], &["photo.jpg", "more.jpg"]] {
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
        let help = as_dfv_app(words::help());
        for line in [
            "dfv_app convert <in> <out> [--format KEY] [--quality N] [--lossless]",
            "[--subsampling 444|422|420] [--size WxH | --fit WxH | --cover WxH]",
            "[--crop X,Y,W,H | --box CX,CY,W,H] [--angle DEG]",
            "[--ppi N] [--linear] [--colour auto|srgb] [--depth 8]",
            if KEEP_LOCATION { "[--page N] [--raw preview] [--remove-location] [--remove-details]" } else { "[--keep-location]" },
            if KEEP_LOCATION { "\n  --remove-location    leave out" } else { "\n  --keep-location      keep" },
            "dfv_app convert <files or folders>... --to KEY --out FOLDER [--recurse]",
            "[--if-exists skip|rename|replace] [any option above but --format]",
            "dfv_app decode <in> --raw <out.raw> [--trace]",
            "dfv_app info <in> [--json] [--trace]",
            "dfv_app formats [--json]",
            if cfg!(windows) { "dfv_app thumbnails missing|all|off [--all-users]" } else { "" },
            "dfv_app --help | -h",
            "dfv_app --version",
        ] {
            assert!(help.contains(line), "{line}");
        }
        assert!(help.lines().all(|line| line.len() < 80));
        assert!(!help.contains("--test-"));
        // 1.1.0's sixteen formats, then the newer ones that can be written.
        let (_, keys) = help.split_once("KEY is one of:").unwrap();
        let (keys, _) = keys.split_once("Other").unwrap();
        let keys: Vec<&str> = keys.split(',').map(str::trim).collect();
        assert!(keys.starts_with(&formats::SAVE.each_ref().map(|f| f.key)), "{keys:?}");
    }

    #[test]
    fn version_text() {
        let core = dfv_core::dfv_version();
        assert_eq!(
            words::version(),
            format!("dfv_app {} (dfv_core {}.{})", env!("CARGO_PKG_VERSION"), core >> 16, core & 0xFFFF)
        );
        assert!(words::version().contains(" (dfv_core 2."));
    }

    #[test]
    fn decode_info_and_formats() {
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
        assert_eq!(parse_strs(&["formats", "--json"]), Ok(Command::Formats { json: true }));
        for word in THUMBNAILS {
            let wanted = |all_users| Ok(Command::Thumbnails(Thumbnails { word, all_users, test_hive: None }));
            assert_eq!((parse_strs(&["thumbnails", word]), parse_strs(&["thumbnails", "--all-users", word])), (wanted(false), wanted(true)));
        }
        // (Alone it is no file's name, and nothing that it isn't told does anything.)
        for args in [&["thumbnails"][..], &["thumbnails", "on"], &["thumbnails", "ALL"]] {
            assert!(err(args).contains("thumbnails needs one of missing, all, off"), "{args:?}");
        }
        assert!(parse_strs(&["thumbnails", "all", "off"]).is_err() && parse_strs(&["formats", "--all-users"]).is_err());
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
        );
    }

    #[test]
    fn format_option_and_names() {
        for f in &formats::SAVE {
            assert_eq!(convert(&["convert", "a", "b.out", "--format", f.key]).format, f.key);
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
            assert_eq!(convert(&["convert", "a", name]).format, key, "{name}");
        }
        for name in ["o", "o.raw", ".png", "..png", r"dir.png\o", "dir.png/o", "o.png.", "C:", r"C:x\.png"] {
            assert_eq!(formats::format_for_path(Path::new(name)), None, "{name}");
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
    fn a_box_to_fit_in_or_to_fill() {
        let want = |w, h, mode| Some(Want { width: Some(w), height: Some(h), mode, enlarge: false });
        for (args, fit) in [
            (["--fit", "640x480"], want(640, 480, Mode::Inside)),
            (["--fit", "256"], want(256, 256, Mode::Inside)),
            (["--cover", "64X48"], want(64, 48, Mode::Cover)),
            (["--cover", "1"], want(1, 1, Mode::Cover)),
        ] {
            let c = convert(&[&["convert", "a", "b.png"][..], &args].concat());
            assert_eq!((c.fit, c.size), (fit, None), "{args:?}");
        }
        assert_eq!(batch(&["convert", "a", "--to", "jpeg", "--out", "o", "--fit", "9x8"]).each.fit, want(9, 8, Mode::Inside));
        for name in ["--fit", "--cover"] {
            for v in ["", "0", "x9", "9x", "0x9", "-5", "1.5", "4294967296", "9x9x9"] {
                let said = format!("dfv_app: {name} must be WIDTHxHEIGHT in whole pixels, at least 1 each, or one number for both, not '{v}'. See dfv_app --help.");
                assert_eq!(err(&["convert", "a", "b.png", name, v]), said);
            }
        }
        for two in [["--size", "--fit"], ["--fit", "--size"], ["--fit", "--cover"], ["--cover", "--size"]] {
            let said = "dfv_app: only one of --size, --fit and --cover can be used. See dfv_app --help.";
            assert_eq!(err(&["convert", "a", "b.png", two[0], "9x9", two[1], "9x9"]), said);
        }
        assert_eq!(err(&["info", "a", "--fit", "9"]), "dfv_app: unknown option '--fit'. See dfv_app --help.");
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
            assert_eq!(convert(&["convert", "a", "b.png", "--crop", "0,0,9,9", "--angle", v]).angle, a);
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
        assert!(convert(&["convert", "a", "b.webp", "--test-webp-refuse"]).testing.webp_refuse);
        assert_eq!(
            c.testing,
            Testing { ram: Some(123456789), bigtiff_from: Some(1000), workers: Some(3), no_overlap: true, dump_pixels: Some(os("p.rgb")), webp_refuse: false }
        );
    }

    #[test]
    fn depth_page_raw_and_the_removals() {
        assert!(convert(&["convert", "a", "b.png", "--depth", "8"]).eight_bits);
        // Counted from 1 on the command line, from 0 after it.
        for (v, page) in [("1", 0), ("12", 11), ("4294967295", u32::MAX - 1)] {
            assert_eq!(convert(&["convert", "a", "b.png", "--page", v]).page, Some(page));
        }
        assert!(convert(&["convert", "a.cr2", "b.jpg", "--raw", "preview"]).raw_preview);
        let removed = |args: &[&str]| convert(&[&["convert", "a", "b.png"], args].concat()).remove;
        assert_eq!(removed(&["--remove-location"]), Remove { location: true, all: false });
        assert_eq!(removed(&["--remove-details"]), Remove { location: !KEEP_LOCATION, all: true });
        assert_eq!(removed(&["--keep-location"]), Remove { location: false, all: false });
        assert_eq!(removed(&["--keep-location", "--remove-location"]), removed(&["--remove-location", "--keep-location"]));
        assert!(removed(&["--keep-location", "--remove-location"]).location);
        assert_eq!(removed(&["--remove-details", "--remove-location"]), Remove { location: true, all: true });
    }

    #[test]
    fn many_files() {
        let b = batch(&["convert", "a.tif", "folder", "--to", "PNG", "--out", "o", "c.jpg"]);
        assert_eq!((b.inputs, b.out), (vec![os("a.tif"), os("folder"), os("c.jpg")], os("o")));
        assert_eq!((b.recurse, b.if_exists, b.json), (false, IfExists::Rename, false));
        assert!(batch(&["convert", "a", "--to", "png", "--out", "o", "--json"]).json);
        // Each file is saved as a single `convert` without options saves it.
        assert_eq!(b.each, Convert { input: os(""), output: os(""), ..convert(&["convert", "a", "b.png"]) });

        for (v, what) in [("skip", IfExists::Skip), ("rename", IfExists::Rename), ("replace", IfExists::Replace)] {
            assert_eq!(batch(&["convert", "a", "--to", "png", "--out", "o", "--if-exists", v]).if_exists, what);
        }
        let b = batch(&[
            "convert", "--recurse", "--to", "jpeg", "--out", "o", "--quality", "80", "--subsampling", "420", "--size", "9x8",
            "--page", "2", "--remove-location", "--trace", "--", "-a",
        ]);
        assert_eq!((b.inputs, b.recurse), (vec![os("-a")], true));
        assert_eq!((b.each.format, b.each.quality, b.each.subsampling), ("jpeg", Some(80), Subsampling::S420));
        assert_eq!((b.each.size, b.each.page, b.each.remove.location, b.each.trace), (Some((9, 8)), Some(1), true, true));
    }

    #[test]
    fn options_anywhere_and_double_dash() {
        let c = convert(&["convert", "--quality", "80", "a.png", "--ppi", "300", "b.jpg", "--trace"]);
        assert_eq!((c.input, c.output, c.quality, c.ppi, c.trace), (os("a.png"), os("b.jpg"), Some(80), Some(300.0), true));
        let c = convert(&["convert", "--box", "5,5,9,9", "--angle", "-30", "--", "-in.png", "-out.png"]);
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
            (&["info", "a", "--quality", "5"], "--quality"),
            (&["info", "a", "--page", "2"], "--page"),
            (&["decode", "a", "--raw", "o", "--depth", "8"], "--depth"),
            (&["decode", "a", "--raw", "o", "--out", "o"], "--out"),
            (&["info", "a", "--remove-location"], "--remove-location"),
            (&["formats", "--trace"], "--trace"),
            (&["formats", "--to", "png"], "--to"),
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
            "--format", "--quality", "--subsampling", "--size", "--fit", "--cover", "--crop", "--box", "--angle", "--ppi",
            "--colour", "--color", "--depth", "--page", "--raw", "--to", "--out", "--if-exists",
            "--test-ram", "--test-bigtiff-from", "--test-workers", "--test-dump-pixels",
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
            (&["convert", "a", "b.jpg", "--page", "1", "--page", "1"], "--page"),
            (&["convert", "a", "--to", "png", "--to", "png"], "--to"),
            (&["convert", "a", "--recurse", "--recurse"], "--recurse"),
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
        let many: &[&str] = &["convert", "a", "--to", "png", "--out", "o", "--angle", "90"];
        for args in [&["convert", "a", "b.png", "--angle", "90"][..], many] {
            assert_eq!(err(args), "dfv_app: --angle needs --crop or --box. See dfv_app --help.");
        }
        assert_eq!(convert(&["convert", "a", "b.png", "--angle", "0"]).angle, 0.0);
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
        // formats::SAVE's keys, in order, then the newer formats that can be written.
        for v in ["jpg", "tif", "raw", ""] {
            for args in [["convert", "a", "b.png", "--format", v], ["convert", "a", "b", "--to", v]] {
                let said = err(&args);
                let start = format!(
                    "dfv_app: {} must be one of jpeg, png, tiff, webp, jxl, avif, jp2, jxr, gif, bmp, tga, qoi, ppm, fits, pdf, ico",
                    args[3]
                );
                assert!(said.starts_with(&start), "{said}");
                assert!(said.ends_with(&format!(", not '{v}'. See dfv_app --help.")), "{said}");
            }
        }
    }

    #[test]
    fn usage_bad_depth_page_raw_and_if_exists() {
        for (opt, must, bad) in [
            ("--depth", "8", &["16", "10", "0", "eight", ""][..]),
            ("--page", "a whole number, 1 or more", &["0", "-1", "1.5", "2-4", "all", "4294967296", ""]),
            ("--raw", "preview", &["Preview", "o.raw", ""]),
            ("--if-exists", "skip, rename or replace", &["overwrite", "Skip", ""]),
        ] {
            for v in bad {
                assert_eq!(
                    err(&["convert", "a", "b.png", opt, v]),
                    format!("dfv_app: {opt} must be {must}, not '{v}'. See dfv_app --help.")
                );
            }
        }
    }

    #[test]
    fn usage_many_files() {
        for (args, said) in [
            (&["convert", "a", "b", "--to", "png"][..], "--to and --out go together: a format, and a folder to save in"),
            (&["convert", "a", "b.png", "--out", "o"], "--to and --out go together: a format, and a folder to save in"),
            (&["convert", "a", "b.png", "--recurse"], "--recurse needs --to and --out"),
            (&["convert", "a", "b.png", "--json"], "--json needs --to and --out"),
            (&["convert", "a", "b.png", "--if-exists", "skip"], "--if-exists needs --to and --out"),
            (&["convert", "a", "--to", "png", "--out", "o", "--format", "png"], "--format and --to can't be used together"),
            (&["convert", "--to", "png", "--out", "o"], "convert needs pictures or folders to read"),
            (&["convert", "a", "--to", "png", "--out", ""], "--out needs a value"),
            (&["convert", "a", "", "--to", "png", "--out", "o"], "unexpected argument ''"),
            (&["convert", "a", "--to", "png", "--out", "o", "--subsampling", "420"], "--subsampling is for JPEG only"),
            (&["convert", "a", "b.png", "--test-webp-refuse"], "--test-webp-refuse is for WebP only"),
        ] {
            assert_eq!(err(args), format!("dfv_app: {said}. See dfv_app --help."), "{args:?}");
        }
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

}
