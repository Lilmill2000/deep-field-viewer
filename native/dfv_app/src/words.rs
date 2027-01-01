//! Every string the command line prints (PHASE2_DESIGN §3.3 and Appendix A).
//! The usage problems are the `{problem}` of `usage`; the texts are the
//! design's, word for word.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use dfv_engine::export::extra::TABLE;
use dfv_engine::export::{formats, Lost};
use dfv_engine::meta::KEEP_LOCATION;

use crate::find::Left;

/// The name to type to start this program: its own file's.
pub fn program() -> String {
    typed(std::env::args_os().next())
}

/// `first`, the program as it was started, without its folder and without
/// Windows' ".exe" (or its console helper's ".com"); quoted if it has a space.
fn typed(first: Option<OsString>) -> String {
    let path = first.unwrap_or_default();
    let path = Path::new(&path);
    let ending = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe") || e.eq_ignore_ascii_case("com"));
    let name = if ending { path.file_stem() } else { path.file_name() };
    let name = name.map_or("dfv_app".into(), |n| n.to_string_lossy());
    if name.contains(' ') {
        format!("\"{name}\"")
    } else {
        name.into_owned()
    }
}

/// The viewer was started where there is no screen (Linux and macOS: over ssh,
/// say, or in a container). `why`: the system's own words.
#[cfg(unix)]
#[cfg_attr(test, allow(dead_code))]
pub fn no_screen(why: &str) -> String {
    let p = program();
    format!("{p}: there is no screen here to show a picture on ({why}). To convert pictures {p} needs none: see {p} --help.")
}

/// The screen is there, but gives no window.
#[cfg(unix)]
#[cfg_attr(test, allow(dead_code))]
pub fn no_window(why: &str) -> String {
    format!("{}: the window can't be opened ({why})", program())
}

/// The window was there, and the screen's server went away under it.
#[cfg(unix)]
#[cfg_attr(test, allow(dead_code))]
pub fn screen_lost(why: &str) -> String {
    format!("{}: the screen went away ({why})", program())
}

/// The whole usage error line (exit 2, stderr).
pub fn usage(problem: &str) -> String {
    let p = program();
    format!("{p}: {problem}. See {p} --help.")
}

// --- Usage problems (§3.3) -------------------------------------------------

pub fn no_command() -> String {
    "no command given".into()
}

pub fn unknown_command(v: &str) -> String {
    format!("unknown command '{v}'")
}

pub fn convert_needs_files() -> String {
    "convert needs a picture to read and a file to write".into()
}

/// `decode` and `info`.
pub fn needs_picture(cmd: &str) -> String {
    format!("{cmd} needs a picture to read")
}

pub fn decode_needs_raw() -> String {
    "decode needs --raw and a file to write the pixels to".into()
}

pub fn unknown_option(v: &str) -> String {
    format!("unknown option '{v}'")
}

pub fn needs_value(opt: &str) -> String {
    format!("{opt} needs a value")
}

pub fn given_twice(opt: &str) -> String {
    format!("{opt} is given twice")
}

pub fn bad_quality(v: &str) -> String {
    format!("--quality must be a whole number from 1 to 100, not '{v}'")
}

pub fn bad_subsampling(v: &str) -> String {
    format!("--subsampling must be 444, 422 or 420, not '{v}'")
}

pub fn subsampling_jpeg_only() -> String {
    "--subsampling is for JPEG only".into()
}

pub fn bad_size(v: &str) -> String {
    format!("--size must be WIDTHxHEIGHT in whole pixels, at least 1 each, not '{v}'")
}

pub fn bad_crop(v: &str) -> String {
    format!("--crop must be X,Y,WIDTH,HEIGHT in pixels, with WIDTH and HEIGHT over 0, not '{v}'")
}

pub fn bad_box(v: &str) -> String {
    format!(
        "--box must be CENTRE_X,CENTRE_Y,WIDTH,HEIGHT in pixels, with WIDTH and HEIGHT over 0, not '{v}'"
    )
}

pub fn crop_and_box() -> String {
    "--crop and --box can't be used together".into()
}

pub fn angle_needs_a_crop() -> String {
    "--angle needs --crop or --box".into()
}

pub fn bad_angle(v: &str) -> String {
    format!("--angle must be a number of degrees, not '{v}'")
}

pub fn bad_ppi(v: &str) -> String {
    format!("--ppi must be a number from 1 to 25,400,000, not '{v}'")
}

pub fn bad_colour(v: &str) -> String {
    format!("--colour must be auto or srgb, not '{v}'")
}

/// `opt`: `--format` or `--to`.
pub fn bad_format(opt: &str, v: &str) -> String {
    format!("{opt} must be one of {}, not '{v}'", format_keys().join(", "))
}

pub fn format_from_name(name: &str) -> String {
    format!("can't tell the format from the name '{name}': add --format")
}

// The switches of PHASE6_DESIGN 5.2 and 6.

pub fn bad_depth(v: &str) -> String {
    format!("--depth must be 8, not '{v}'")
}

pub fn bad_page(v: &str) -> String {
    format!("--page must be a whole number, 1 or more, not '{v}'")
}

/// `convert`'s `--raw`.
pub fn bad_raw(v: &str) -> String {
    format!("--raw must be preview, not '{v}'")
}

pub fn bad_if_exists(v: &str) -> String {
    format!("--if-exists must be skip, rename or replace, not '{v}'")
}

pub fn convert_needs_any() -> String {
    "convert needs pictures or folders to read".into()
}

pub fn to_and_out() -> String {
    "--to and --out go together: a format, and a folder to save in".into()
}

pub fn format_and_to() -> String {
    "--format and --to can't be used together".into()
}

/// An option for many files without `--to` and `--out`.
pub fn many_only(opt: &str) -> String {
    format!("{opt} needs --to and --out")
}

// Not listed in §3.3: a file name too many, and the hidden test options' values.

pub fn unexpected_argument(v: &str) -> String {
    format!("unexpected argument '{v}'")
}

pub fn bad_test_bytes(opt: &str, v: &str) -> String {
    format!("{opt} must be a whole number of bytes, not '{v}'")
}

pub fn webp_refuse_webp_only() -> String {
    "--test-webp-refuse is for WebP only".into()
}

pub fn bad_test_workers(v: &str) -> String {
    format!("--test-workers must be a whole number from 1 to 1024, not '{v}'")
}

// --- Help and version (§3.3) -------------------------------------------------

/// The keys of `--format` and `--to`: 1.1.0's sixteen, and each newer format
/// once its writer is built.
fn format_keys() -> Vec<&'static str> {
    TABLE.iter().map(|r| r.key).filter(|key| formats::save(key).is_some()).collect()
}

/// The switch about the place and what it does, by what is done without it.
const LOCATION: (&str, &str) = if KEEP_LOCATION {
    (
        "--remove-location",
        "  --remove-location    leave out where the picture was taken (kept unless this
                       is given), and the camera maker's own notes, which may
                       say it too",
    )
} else {
    (
        "--keep-location",
        "  --keep-location      keep where the picture was taken (left out unless this
                       is given)",
    )
};

pub fn help() -> String {
    let p = program();
    let (location, about_location) = LOCATION;
    let keys: Vec<String> = format_keys().chunks(12).map(|line| line.join(", ")).collect();
    let keys = keys.join(",\n  ");
    format!(
        "\
Deep Field Viewer, native command line.

Usage:
  {p} convert <in> <out> [--format KEY] [--quality N] [--lossless]
      [--subsampling 444|422|420] [--size WxH]
      [--crop X,Y,W,H | --box CX,CY,W,H] [--angle DEG]
      [--ppi N] [--linear] [--colour auto|srgb] [--depth 8]
      [--page N] [--raw preview] [{location}] [--remove-details]
      [--trace]
  {p} convert <files or folders>... --to KEY --out FOLDER [--recurse]
      [--if-exists skip|rename|replace] [any option above but --format]
  {p} convert <files or folders>... --out NAME.pdf|NAME.tif [--recurse]
      [--if-exists skip|rename|replace] [any option above but --format]
  {p} decode <in> --raw <out.raw> [--trace]
  {p} info <in> [--json] [--trace]
  {p} formats [--json]
  {p} --help | -h
  {p} --version

convert   saves the picture <in> as <out>, as Deep Field Viewer's Save does;
          with --to and --out, many pictures into one folder; with --out
          NAME.pdf or NAME.tif, all as the pages of that one file. An
          animation stays one in GIF, WebP and PNG, and all pages of a file
          are saved in PDF and TIFF.
decode    writes the decoded pixels of <in> to <out.raw> (8-bit RGB), with
          a .json beside it (and a .icc when the picture has a profile).
info      tells what <in> is, from its header, without decoding it.
formats   lists the kinds of pictures, and what can be done with each.

Options of convert:
  --format KEY         the format to save in (default: from <out>'s extension)
  --quality N          1 to 100 (default: the format's own, JPEG 95)
  --lossless           lossless, for the formats that have it
  --subsampling S      JPEG colour subsampling: 444 (default), 422 or 420
  --size WxH           the saved size in pixels (default: the crop's size)
  --crop X,Y,W,H       save only this part: top-left corner and size, in
                       pixels of the picture
  --box CX,CY,W,H      the same, given by its centre and size
  --angle DEG          turn the crop by this many degrees, clockwise
  --ppi N              the resolution to record, 1 to 25,400,000
                       (default: the picture's own, else 96)
  --linear             average in linear light when shrinking
  --colour auto|srgb   auto keeps the picture's colour profile (default);
                       srgb converts to sRGB (--color works too)
  --depth 8            save 8 bits a channel, also where the picture and the
                       format have more (transparency is kept)
  --page N             the page to save, of a file with several (the first
                       is 1), or a single picture of an animation (1).
                       Without it all are saved, where the format has pages;
                       else the first, but with --to each as a file of its
                       own, NAME-001.jpg and so on
  --raw preview        save the camera's own JPEG inside a RAW file, not the
                       sensor's data (with a note if it holds none)
{about_location}. Titles, captions and keywords aren't
                       searched: one that names the place stays
  --remove-details     leave out all EXIF, XMP and IPTC data, the location
                       too

Many pictures at once:
  --to KEY             the format to save them in
  --out FOLDER         the folder to save them in; NAME.pdf or NAME.tif: the
                       file that they become the pages of, in the order given
  --recurse            go into the folders inside the folders given, too
  --if-exists WHAT     when a file of the new name is there: skip the picture,
                       rename (save it beside that file; the default) or
                       replace (another picture given is never replaced: the
                       new one then gets a number)

KEY is one of:
  {keys}

Other options:
  --json               info: print the facts as one line of JSON; formats:
                       print the list as JSON; convert with --to: print a
                       line of JSON for each picture as it is done, and one
                       with the sums at the end
  --trace              print timings as one line of JSON, last
  --                   ends the options (for file names starting with -)

Exit codes: 0 done, 1 the picture (or one of many) could not be opened, read
or saved, 2 usage error, 3 not yet done by this tool, 4 cancelled.
"
    )
}

/// `dfv_app {version} (dfv_core {a.b})`.
pub fn version() -> String {
    let core = dfv_core::dfv_version();
    format!(
        "dfv_app {} (dfv_core {}.{})",
        env!("CARGO_PKG_VERSION"),
        core >> 16,
        core & 0xFFFF
    )
}

// --- Not yet (Appendix A.3, exit 3) ----------------------------------------

/// A.3 row 1: a format the native code does not write.
pub fn not_yet_format(fmt_name: &str) -> String {
    format!("Not yet: this tool can't save {fmt_name} yet.")
}

// --- Failures (Appendix A.2, exit 1) -----------------------------------------

/// The window's frame for an error opening the picture (deep_field_viewer.py:2042).
pub fn cant_open(name: &str, words: &str) -> String {
    format!("Can't open {name}:
{words}")
}

/// The window's frame for an error reading the pixels (deep_field_viewer.py:2094).
pub fn couldnt_read(name: &str, words: &str) -> String {
    format!("Couldn't read {name}:
{words}")
}

/// The window's frame for an error saving (deep_field_viewer.py:2809).
pub fn couldnt_save(name: &str, words: &str) -> String {
    format!("Couldn't save {name}:
{words}")
}

/// Nothing can be saved in the folder.
pub fn no_folder(folder: &str, why: &str) -> String {
    format!("Can't save into the folder {folder} ({why}).")
}

/// `decode --raw` refuses to write over the picture it reads (§7.1; a usage error).
pub fn decode_over_picture() -> String {
    "decode --raw would write over the picture itself".into()
}

/// `decode --raw x.json` (or `.icc`): the dump's own .json or .icc would
/// replace the pixels (a usage error).
pub fn decode_raw_named_like_side() -> String {
    "decode --raw needs a name that doesn't end in .json or .icc (those are written beside it)".into()
}

// --- Notes and cancel (Appendix A.1, A.4) --------------------------------------

/// A note on stderr: the load's warning, or what the new file doesn't have.
pub fn note(text: &str) -> String {
    format!("Note: {text}")
}

/// `convert` of a file of several pages, without `--page`.
pub fn one_page_of(pages: dfv_engine::how::Count) -> String {
    format!("The file has {pages} pages, and the first is saved.{ANOTHER_PAGE}")
}

/// `convert` of one that moves, into a format that has no animation.
pub fn one_of_film(h: &dfv_engine::Header) -> &'static str {
    if h.still_shown() {
        "This picture moves, and only the still picture beside its animation is saved."
    } else {
        "This picture moves, and only its first frame is saved."
    }
}

/// (Left out in the window.)
pub const ANOTHER_PAGE: &str = " --page saves another.";

/// A.4, for `decode` and `info`.
pub const CANCELLED: &str = "Cancelled.";

/// A.4, for `convert`.
pub const CANCELLED_SAVE: &str = "Cancelled: nothing was saved.";

// --- Success (Appendix A.1) ----------------------------------------------------

/// `f"{x:,.{places}f}"`: the digits of the whole part grouped by threes.
fn grouped(x: f64, places: usize) -> String {
    let text = format!("{x:.places$}");
    let (whole, frac) = match text.split_once('.') {
        Some((w, f)) => (w, Some(f)),
        None => (text.as_str(), None),
    };
    let (sign, digits) = match whole.strip_prefix('-') {
        Some(d) => ("-", d),
        None => ("", whole),
    };
    let mut out = String::from(sign);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    if let Some(f) = frac {
        out.push('.');
        out.push_str(f);
    }
    out
}

/// `_fmt_bytes` (deep_field_viewer.py:328-329).
pub fn fmt_bytes(n: u64) -> String {
    const GIB: u64 = 1 << 30;
    if n >= GIB {
        format!("{:.2} GB", n as f64 / GIB as f64)
    } else {
        format!("{} MB", grouped(n as f64 / (1u64 << 20) as f64, 1))
    }
}

/// The window's status line after a save (deep_field_viewer.py:2790-2795),
/// without the print-mode parts.
pub fn saved(name: &str, w: u32, h: u32, bytes: u64, seconds: f64, colour: &str) -> String {
    format!(
        "Saved {name}  \u{b7}  {} \u{d7} {} px  \u{b7}  {}  \u{b7}  {seconds:.1} s  \u{b7}  colour: {colour}",
        grouped(w as f64, 0),
        grouped(h as f64, 0),
        fmt_bytes(bytes)
    )
}

/// After `saved`: how many `pictures` are in the file.
pub fn with_several(pictures: u32, moves: bool) -> String {
    format!("  \u{b7}  {} {}", grouped(pictures as f64, 0), if moves { "frames" } else { "pages" })
}

// --- Many pictures (PHASE6_DESIGN 6.5) ---------------------------------------------

/// `n` in groups of three, and "picture" or "pictures".
fn pictures(n: usize) -> String {
    format!("{} picture{}", grouped(n as f64, 0), if n == 1 { "" } else { "s" })
}

pub fn out_is_a_file(out: &str) -> String {
    format!("--out must be a folder to save the pictures in, and '{out}' is a file's name")
}

/// While one picture is converted: how much of it is done, 0 to 1. (Always as long.)
pub fn share_done(share: f64) -> String {
    format!("{:3.0} %", (share * 100.0).floor())
}

/// While folders are looked through, `n` pictures found so far.
pub fn looking(n: usize) -> String {
    format!("Looking through folders: {}", pictures(n))
}

/// How far it is, on one line that is written over and over.
pub fn so_far(ended: usize, all: usize, failed: usize) -> String {
    let failed = if failed > 0 { format!("  \u{b7}  {} couldn't be saved", grouped(failed as f64, 0)) } else { String::new() };
    format!("{} of {}{failed}", grouped(ended as f64, 0), pictures(all))
}

/// `text`, about the picture `path`.
pub fn of_picture(path: &str, text: &str) -> String {
    let lines: Vec<String> = text.lines().map(|l| if l.is_empty() { l.into() } else { format!("  {l}") }).collect();
    format!("{path}\n{}\n", lines.join("\n"))
}

/// `files`: how many they are saved as, more where some have pages. `single`: the pages
/// saved of others, of which not all are.
pub fn saved_many(n: usize, files: usize, single: usize, out: &str, bytes: u64, seconds: f64) -> String {
    let many = |n: usize| grouped(n as f64, 0);
    let single = match (n, single) {
        (0, 0) => return "No picture was saved.".into(),
        (_, 0) => String::new(),
        (0, 1) => "1 page".into(),
        (0, single) => format!("{} pages", many(single)),
        (_, 1) => " and 1 page of another".into(),
        (_, single) => format!(" and {} pages of others", many(single)),
    };
    let files = if files > n { format!(" ({} files, one for each page)", many(files)) } else { String::new() };
    let whole = if n > 0 { pictures(n) } else { String::new() };
    format!("Saved {whole}{files}{single} in {out}  \u{b7}  {}  \u{b7}  {seconds:.1} s", fmt_bytes(bytes))
}

/// Why page `n` (from 1) of `of` couldn't be saved. `saved`: how many are.
pub fn of_page(n: u32, of: u32, said: &str, saved: usize) -> String {
    let saved = if saved > 0 { format!("\n{}", some_pages(saved, of)) } else { String::new() };
    format!("Page {n} of {of}: {said}{saved}")
}

/// Of a file whose pages become files, when it was stopped or one failed.
pub fn some_pages(saved: usize, of: u32) -> String {
    format!("{} of {} pages {} saved.", grouped(saved as f64, 0), grouped(of as f64, 0), if saved == 1 { "is" } else { "are" })
}

/// `files` pictures were saved as the pages of the file `at`.
pub fn saved_book(at: &str, pages: u32, files: usize, bytes: u64, seconds: f64) -> String {
    let count = with_several(pages, false).replace(" 1 pages", " 1 page");
    format!("Saved {} in {at}{count}  \u{b7}  {}  \u{b7}  {seconds:.1} s", pictures(files), fmt_bytes(bytes))
}

/// `--if-exists skip`.
pub fn skipped_book(at: &str) -> String {
    format!("Skipped: {at} is there already.")
}

/// All pictures given go into one file, and one of them can't.
pub fn no_book(out: &str) -> String {
    format!("{out} isn't saved: it would lack this picture.")
}

pub fn skipped(n: usize) -> String {
    format!("{} skipped: a file of the new name is there already.", pictures(n))
}

pub fn failed(n: usize) -> String {
    format!("{} couldn't be saved; why is told above.", pictures(n))
}

pub fn cancelled_many(left: usize) -> String {
    format!("Cancelled: {} not saved.", pictures(left))
}

/// What a walk through the folders left out: how many, and the first few.
pub fn left_out(why: Left, paths: &[&PathBuf]) -> String {
    let n = paths.len();
    let mut text = match why {
        Left::OnlineOnly => format!("{} left out: online only, and opening one downloads it.", pictures(n)),
        Left::LinkToFolder if n == 1 => "1 link to a folder not followed.".into(),
        Left::LinkToFolder => format!("{} links to folders not followed.", grouped(n as f64, 0)),
        Left::OddName if n == 1 => "1 folder left out: its name ends in a dot or a space, and this system can't find it so.".into(),
        Left::OddName => {
            format!("{} folders left out: their names end in a dot or a space, and this system can't find them so.", grouped(n as f64, 0))
        }
    };
    text += &first_few(paths);
    text + "\n"
}

/// The first few of `paths`, a line each.
fn first_few(paths: &[&PathBuf]) -> String {
    const FEW: usize = 5;
    let (n, mut text) = (paths.len(), String::new());
    for path in paths.iter().take(FEW) {
        text += &format!("\n  {}", path.to_string_lossy());
    }
    if n > FEW {
        text += &format!("\n  and {} more", grouped((n - FEW) as f64, 0));
    }
    text
}

/// Files that a run which was ended, or is still at work, has left.
pub fn unfinished(paths: &[&PathBuf]) -> String {
    let n = paths.len();
    let files = if n == 1 { "1 unfinished file was".into() } else { format!("{} unfinished files were", grouped(n as f64, 0)) };
    let text = first_few(paths);
    format!("{files} in the folder before. If nothing else is being saved there now, delete what is left of them:{text}\n")
}

/// With `replace`: pictures whose new name is that of another picture given.
pub fn numbered(n: usize) -> String {
    format!("{} saved with a number after the name: another one given has that name, and is never written over.", pictures(n))
}

/// What `n` pictures of many lost.
pub fn note_lost_of_many(lost: Lost, n: usize) -> String {
    let (n, are) = (pictures(n), if n == 1 { "is" } else { "are" });
    note(&match lost {
        Lost::Bits(bits) => format!("{n} with more bits per channel (up to {bits}) {are} saved with 8."),
        Lost::Depth(bits, to) => format!("{n} with more bits per channel (up to {bits}) {are} saved with {to}."),
        Lost::Floats(_) => format!("{n} of floats {are} saved with 16 bits per channel; what is brighter than white becomes white."),
        Lost::Scaled(_) => format!("{n} of floats {are} saved with 16 bits per channel, on the scale that shows them."),
        Lost::Shared(bits) => format!("{n} with more bits per channel (up to {bits}): Radiance HDR keeps about 8 bits of detail in each colour."),
        Lost::Transparency => format!("{n} with transparency: what can be seen through becomes white."),
        Lost::Half => format!("{n} with transparency {are} saved with each pixel either seen through or not."),
        Lost::Details(..) => format!("{} ({n})", lost.words()),
        Lost::Still => format!("{n} with a still picture beside the animation: that picture is left out."),
        Lost::Film => format!("{n} with an animation beside the picture: that animation is left out."),
        _ => format!("{n}: {}", lost.words()),
    })
}

/// Where there are more pictures than there is memory for their names.
pub const NO_ROOM_FOR_MORE: &str = "There isn't enough free memory for so many pictures. Convert fewer in one go.";

/// A file of that name wasn't there when the names were given out.
pub const BROKE: &str = "This picture can't be converted: the program made a mistake.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_program_by_its_own_file_name() {
        for (started, name) in [
            ("dfv_app", "dfv_app"),
            ("dfv_app.exe", "dfv_app"),
            ("bin/dfv_app.EXE", "dfv_app"),
            ("some folder/Deep Field Viewer.com", "\"Deep Field Viewer\""),
            ("/opt/deep-field-viewer-2.0", "deep-field-viewer-2.0"),
            ("", "dfv_app"),
        ] {
            assert_eq!(typed(Some(started.into())), name, "{started}");
        }
        assert_eq!(typed(None), "dfv_app");
        assert_eq!(usage("x"), format!("{0}: x. See {0} --help.", program()));
    }

    #[test]
    fn success_line_as_the_window_writes_it() {
        assert_eq!(fmt_bytes(1536 * 1024), "1.5 MB");
        assert_eq!(fmt_bytes(1000 * 1024 * 1024), "1,000.0 MB");
        assert_eq!(fmt_bytes(3 << 30), "3.00 GB");
        assert_eq!(grouped(1234567.0, 0), "1,234,567");
        assert_eq!(grouped(999.0, 0), "999");
        assert_eq!(
            saved("a.png", 5202, 300, 2 << 20, 0.25, "kept sRGB IEC61966-2.1"),
            "Saved a.png  \u{b7}  5,202 \u{d7} 300 px  \u{b7}  2.0 MB  \u{b7}  0.2 s  \u{b7}  colour: kept sRGB IEC61966-2.1"
        );
    }
}
