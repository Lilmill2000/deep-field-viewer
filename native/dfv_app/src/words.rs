//! Every string the command line prints (PHASE2_DESIGN §3.3 and Appendix A).
//! The usage problems are the `{problem}` of `usage`; the texts are the
//! design's, word for word.

/// The whole usage error line (exit 2, stderr).
pub fn usage(problem: &str) -> String {
    format!("dfv_app: {problem}. See dfv_app --help.")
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

pub fn bad_angle(v: &str) -> String {
    format!("--angle must be a number of degrees, not '{v}'")
}

pub fn bad_ppi(v: &str) -> String {
    format!("--ppi must be a number from 1 to 25,400,000, not '{v}'")
}

pub fn bad_colour(v: &str) -> String {
    format!("--colour must be auto or srgb, not '{v}'")
}

pub fn bad_format(v: &str) -> String {
    format!(
        "--format must be one of jpeg, png, tiff, webp, jxl, avif, jp2, jxr, gif, bmp, tga, qoi, ppm, fits, pdf, ico, not '{v}'"
    )
}

pub fn format_from_name(name: &str) -> String {
    format!("can't tell the format from the name '{name}': add --format")
}

// Not listed in §3.3: a file name too many, and the hidden test options' values.

pub fn unexpected_argument(v: &str) -> String {
    format!("unexpected argument '{v}'")
}

pub fn bad_test_bytes(opt: &str, v: &str) -> String {
    format!("{opt} must be a whole number of bytes, not '{v}'")
}

pub fn bad_test_workers(v: &str) -> String {
    format!("--test-workers must be a whole number from 1 to 1024, not '{v}'")
}

// --- Help and version (§3.3) -------------------------------------------------

pub const HELP: &str = "\
Deep Field Viewer, native command line.

Usage:
  dfv_app convert <in> <out> [--format KEY] [--quality N] [--lossless]
                  [--subsampling 444|422|420] [--size WxH]
                  [--crop X,Y,W,H | --box CX,CY,W,H] [--angle DEG]
                  [--ppi N] [--linear] [--colour auto|srgb] [--trace]
  dfv_app decode <in> --raw <out.raw> [--trace]
  dfv_app info <in> [--json] [--trace]
  dfv_app --help | -h
  dfv_app --version

convert   saves the picture <in> as <out>, as Deep Field Viewer's Save does.
decode    writes the decoded pixels of <in> to <out.raw> (8-bit RGB), with
          a .json beside it (and a .icc when the picture has a profile).
info      tells what <in> is, from its header, without decoding it.

Options of convert:
  --format KEY         jpeg, png, tiff, webp, jxl, avif, jp2, jxr, gif, bmp,
                       tga, qoi, ppm, fits, pdf or ico (default: from <out>'s
                       extension)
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

Other options:
  --json               info: print the facts as one line of JSON
  --trace              print timings as one line of JSON, last
  --                   ends the options (for file names starting with -)

Exit codes: 0 done, 1 the picture could not be opened, read or saved,
2 usage error, 3 not yet done by this tool, 4 cancelled.
";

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
    format!("Not yet: this tool can't save {fmt_name} yet. Deep Field Viewer's window can.")
}

/// A.3 row 2: the engine can't read this picture yet (`needs_fallback`).
pub fn not_yet_read(name: &str, reason: &str) -> String {
    format!("Not yet: this tool can't read {name} yet. Deep Field Viewer's window can.
({reason})")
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

/// A note on stderr: the load's warning.
pub fn note(text: &str) -> String {
    format!("Note: {text}")
}

/// A.4, for `decode` and `info`.
pub const CANCELLED: &str = "Cancelled.";

/// A.4, for `convert`.
pub const CANCELLED_SAVE: &str = "Cancelled: nothing was saved.";

/// A.1's second note: the window's save summary (deep_field_viewer.py:2740).
pub fn note_bits(bits: u8) -> String {
    note(&format!("The {bits}-bit original is saved with 8 bits per channel."))
}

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

// --- Not yet, rows 3-5 (Appendix A.3, exit 3) ------------------------------------

/// A.3 row 3: Python would stream the picture through libvips.
pub const NOT_YET_MEMORY: &str = "Not yet: there isn't the free memory to make this picture in memory, and this \
tool can't yet write it piece by piece. Deep Field Viewer's window can.";

/// A.3 row 4: dfv_core refused (`what`: resampler, PNG writer, JPEG encoder).
pub fn not_yet_core(what: &str, words: &str) -> String {
    format!("Not yet: this tool's own {what} couldn't do this ({words}). Deep Field Viewer's window can.")
}

/// A.3 row 5: a colour conversion the engine can't match.
pub fn not_yet_colour(profile: Option<&str>) -> String {
    let which = match profile {
        Some(name) => format!("the colour profile {name}"),
        None => "this picture's colour profile".to_string(),
    };
    format!("Not yet: this tool can't yet convert {which} to sRGB. Deep Field Viewer's window can.")
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn not_yet_rows() {
        assert!(NOT_YET_MEMORY.contains("in memory, and this tool can't yet write it"));
        assert_eq!(
            not_yet_colour(Some("Table RGB")),
            "Not yet: this tool can't yet convert the colour profile Table RGB to sRGB. Deep Field Viewer's window can."
        );
    }
}
