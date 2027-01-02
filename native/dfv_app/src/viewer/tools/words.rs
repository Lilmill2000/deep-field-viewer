//! The panel's and the save's words, 1.1.0's own (deep_field_viewer.py). The
//! tests hold every one of them against `tables/words.txt`, which
//! `tables/make.py` takes from the Python program itself.

use dfv_engine::export::formats::SaveFormat;
use dfv_engine::export::{Lost, Saved};
use dfv_engine::text::thousands;

use crate::cmd_info::py_g;
use crate::viewer::words::ctrl;

// --- The settings (new: 1.1.0 has none) -------------------------------------------

pub const SETTINGS: &str = "Settings";
pub const SMOOTH_PICTURES: &str = "Smooth pictures when zoomed in";
pub const THUMBNAILS_MISSING: &str = "Show thumbnails for files that Windows has none for (PSD, EXR, FITS, PDF and others)";
pub const THUMBNAILS_ALL: &str = "Use Deep Field Viewer for all picture thumbnails, and for PDF, EPS and SVG";
pub const THUMBNAILS_NOTE: &str = "Windows makes the thumbnails of common pictures itself. Thumbnails you already have stay until the file changes.";

// --- The panel, from top to bottom ----------------------------------------------

pub const IMAGE: &str = "Image";
pub const NO_IMAGE: &str = "No image open";

pub const OUTPUT_SIZE: &str = "Output size";
pub const RESOLUTION: &str = "Resolution";
pub const RESOLUTION_TIP: &str = "A picture of so many pixels: a screen, a wallpaper, a web page";
pub const PRINT: &str = "Print";
pub const PRINT_TIP: &str = "A print of so many inches at a chosen PPI";
pub const FREEFORM: &str = "Freeform";
pub const FREEFORM_TIP: &str = "Drag the box's corners and edges to any shape; saved at its own pixels";
/// The last choice of the two lists of sizes.
pub const CUSTOM: &str = "Custom";
pub const SWAP: &str = "Swap W/H";
pub const WIDTH: &str = "Width";
pub const HEIGHT: &str = "Height";

pub const SIZE: &str = "Size";
/// Inches, the short side first.
pub const SIZES: [&str; 15] = [
    "8 x 10", "8 x 12", "11 x 14", "12 x 18", "16 x 20", "16 x 24", "20 x 30", "24 x 36", "24 x 48", "30 x 40", "30 x 45",
    "32 x 48", "40 x 60", "48 x 72", "48 x 96",
];
pub const INCHES: &str = "in";
pub const PPI: &str = "PPI";
/// Keeps the crop's own pixels.
pub const NATIVE: &str = "Native (no resampling)";
pub const PPI_CHOICES: [&str; 10] = ["180", "240", "300", "360", "450", "600", "720", "900", "1200", NATIVE];

pub const SCREEN: &str = "Screen";
/// Pixels, and what such a screen is called (`screen`).
pub const SCREENS: [(&str, &str); 11] = [
    ("1920 x 1080", "Full HD"),
    ("2560 x 1440", "QHD"),
    ("3840 x 2160", "4K UHD"),
    ("5120 x 2880", "5K"),
    ("7680 x 4320", "8K"),
    ("1920 x 1200", "16:10"),
    ("2560 x 1600", "16:10"),
    ("3440 x 1440", "ultrawide"),
    ("5120 x 1440", "super ultrawide"),
    ("1366 x 768", "laptop"),
    ("1080 x 1920", "portrait / phone"),
];
pub const PIXELS: &str = "px";

pub const SCALE: &str = "Scale";
/// Behind the number.
pub const PERCENT: &str = " %";
pub const OF_THE_BOX: &str = "of the box's own pixels";

pub const CROP: &str = "Crop";
pub const CROP_TIP: &str = "Tick to crop; unticked, Export saves the whole picture as it is";
pub const LARGEST: &str = "Largest";
pub const CENTRE: &str = "Center";
pub const ANGLE: &str = "Angle";
/// Behind the number.
pub const DEGREES: &str = "\u{b0}";
pub const CLOCKWISE: &str = "(+ = clockwise)";
pub const LEVEL: &str = "Level";
pub const THIRDS: &str = "Thirds grid";
pub const SAFE: &str = "Trim-safe line (\u{bc}\")";

pub const OUTPUT_FILE: &str = "Output file";
pub const FORMAT: &str = "Format";
pub const QUALITY: &str = "Quality";
pub const LOSSLESS: &str = "Lossless";
pub const COLOUR: &str = "Colour";
/// `Colour::Auto`, `Colour::Srgb`.
pub const COLOURS: [&str; 2] = ["Auto (keep sRGB / Adobe RGB)", "Convert to sRGB"];
pub const LINEAR: &str = "Linear-light shrinking";
pub const ABOUT: &str = "?";
/// Not 1.1.0's.
pub const NO_LOCATION: &str = "Remove location";
pub const NO_LOCATION_TIP: &str = "Leave out where the picture was taken, and the camera maker's own notes, which may say it too";
pub const NO_DETAILS: &str = "Remove all details";
pub const NO_DETAILS_TIP: &str = "Leave out all that the camera and other programs noted: place, date, camera, title, copyright";
/// The tip of the tick box and of its "?". (Its first line was bold.)
pub const LINEAR_HELP: &str = "Linear-light shrinking\n\n\
    Only matters when the export is smaller than the box: each new pixel is then an average of several of the \
    original's.\n\n\
    Normally that average is taken of the numbers as the file stores them, which are squeezed (gamma-encoded) to suit \
    screens. Averaged that way, small bright points come out darker and smaller than they should: faint stars fade into \
    the background.\n\n\
    Linear-light averages the actual amounts of light instead, so stars and other fine bright detail keep their \
    brightness. It isn't an edit: nothing else about the colours or tones changes, and on most pictures the difference \
    is hard to see. Leave it off unless the picture is a star field or has fine bright detail on dark.";

/// The last group's title.
pub const EXPORT: &str = "Export";
pub const PREVIEW_BUTTON: &str = "Preview\u{2026}";
pub const PREVIEW_TIP: &str = "See what this format and quality do to the picture before saving: the saved result beside \
    the original, zoomed and panned together";
pub const EXPORT_BUTTON: &str = "Export\u{2026}";
pub const CANCEL: &str = "Cancel";
pub const OPEN_RESULT: &str = "Open result";
pub const SHOW_IN_FOLDER: &str = "Show in folder";

/// The status line while there is a crop box.
pub const CROP_HINT: &str = concat!("Drag the box to move it, a corner to resize (Freeform: an edge too), the round handle to \
    turn it (Shift snaps to 15\u{b0})  \u{b7}  drag outside the box to pan  \u{b7}  scroll zooms, Shift+scroll resizes \
    the box, ", ctrl!(), "+scroll turns it  \u{b7}  arrow keys nudge");

/// A line of the list of screens.
pub fn screen((pixels, name): (&str, &str)) -> String {
    format!("{pixels}  ({name})")
}

/// What is said of the picture. `profile`: its colour profile's name.
pub fn picture(name: &str, (w, h): (u32, u32), bits: u8, profile: Option<&str>, shown_as_srgb: bool) -> String {
    let depth = if bits <= 8 { String::new() } else { format!(", {bits}-bit (shown as 8-bit)") };
    let srgb = if shown_as_srgb { " (shown as sRGB)" } else { "" };
    format!("{name}\n{}{depth}\n{}{srgb}", pixels(w, h), profile.unwrap_or("no colour profile"))
}

// --- The read-outs ----------------------------------------------------------------

/// Python's `f"{x:,.1f}"` for `decimals` 1, and so on.
pub fn commas(x: f64, decimals: usize) -> String {
    let all = format!("{x:.decimals$}");
    // (The sign on its own: "-0" is a number without one.)
    let (sign, digits) = all.split_at(all.starts_with('-') as usize);
    let (whole, rest) = digits.split_at(digits.find('.').unwrap_or(digits.len()));
    match whole.parse() {
        Ok(n) => format!("{sign}{}{rest}", thousands(n)),
        // Infinite, or longer than any size there is.
        Err(_) => all,
    }
}

/// `4,000 × 3,000 px`.
pub fn pixels(w: u32, h: u32) -> String {
    format!("{} \u{d7} {} px", thousands(w.into()), thousands(h.into()))
}

/// An angle to two decimals, as the panel has it.
pub fn degrees(angle: f64) -> f64 {
    // (Rounded in decimals, as Python does; + 0.0 makes -0 a plain 0.)
    format!("{angle:.2}").parse().unwrap_or(angle) + 0.0
}

/// The same in words, without zeros at its end.
pub fn angle(angle: f64) -> String {
    py_g(degrees(angle))
}

/// The crop's size, and its angle unless it is level.
pub fn source(w: f64, h: f64, turned: Option<f64>) -> String {
    let turned = turned.map_or(String::new(), |a| format!(", turned {}\u{b0}", angle(a)));
    format!("{} \u{d7} {} source px{turned}", commas(w, 0), commas(h, 0))
}

pub fn detail(ppi: f64) -> String {
    format!("Source detail at this size: {} PPI", commas(ppi, 0))
}

pub fn output(w: u32, h: u32) -> String {
    let all = w as u128 * h as u128;
    let megabytes = (all * 3) as f64 / (1u64 << 20) as f64;
    format!("Output: {} ({} MP, {} MB raw)", pixels(w, h), commas(all as f64 / 1e6, 1), commas(megabytes, 0))
}

pub fn whole_picture((w, h): (u32, u32)) -> String {
    format!("No crop: the whole picture is exported as it is, {}.", pixels(w, h))
}

pub const EVERY_PIXEL: &str = "Every pixel kept, no resampling.";
pub const EVERY_SOURCE_PIXEL: &str = "Every source pixel kept, no resampling.";
pub const SAME_COUNT: &str = "Same pixel count as the crop (turning resamples it).";

/// None: the format holds a picture of this size.
pub fn too_big(format: &SaveFormat, w: u32, h: u32, print: bool) -> Option<String> {
    let (most, of) = if format.max_side != 0 && w.max(h) as u64 > format.max_side {
        (format.max_side, "px a side")
    } else if format.max_pixels != 0 && w as u64 * h as u64 > format.max_pixels {
        (format.max_pixels, "pixels in all")
    } else {
        return None;
    };
    let or = if print { ", or a lower PPI." } else { "." };
    Some(format!("Too big for {} (limit {} {of}): use TIFF or PNG{or}", format.name(), thousands(most.into())))
}

pub fn blown_up(times: f64, free: bool) -> String {
    let fix = if free { "Lower the scale." } else { "Make the box bigger." };
    format!("The box is smaller than the output: blown up {times:.2}\u{d7}, so it will look soft. {fix}")
}

pub fn scaled_down(times: f64) -> String {
    format!("Scaled down {}\u{d7} from the source: full sharpness.", commas(times, 1))
}

pub fn upsampling(times: f64, native: f64) -> String {
    format!(
        "Upsampling {times:.2}\u{d7}: bigger file, no extra detail. Real detail tops out at {} PPI.",
        commas(native, 0)
    )
}

pub fn labs_warn(below: f64) -> String {
    format!("Below {below} PPI: most print labs warn here.")
}

pub fn below_usual(below: f64) -> String {
    format!("Below the usual recommended {below} PPI.")
}

pub fn shrunk(share: f64) -> String {
    format!("Shrunk to {:.0}% of the box's width: full sharpness.", share * 100.0)
}

/// Not Python's: see the top of `model.rs`.
pub const TOO_BIG: &str = "Too big to save: use a smaller size.";
pub const ENTER_PPI: &str = "Enter a PPI number, or pick Native.";
pub const NO_BOX: &str = "There is no crop box.";

// --- Saving -------------------------------------------------------------------------

// --- Several pictures dropped on the panel (not 1.1.0's; more of it in `crate::words`) ---

/// The group's title.
pub const MANY: &str = "Dropped pictures";
/// The folder they are saved in, beside the first of them.
pub const CONVERTED: &str = "Converted";
/// The button's words, by what it does then; the first while they are only offered.
pub fn convert_many(n: usize) -> String {
    format!("Convert {} picture{}", thousands(n as i128), if n == 1 { "" } else { "s" })
}
pub const STOP_MANY: &str = "Stop";
/// Neither in their folder nor in Pictures can anything be saved; and the title of the
/// dialog it opens.
pub const CHOOSE_FOLDER: &str = "Choose a folder\u{2026}";
pub const FOLDER_TITLE: &str = "Folder for the converted pictures";
pub const OK: &str = "OK";

/// How many names of the pictures are listed.
const NAMED: usize = 8;

/// The first of the `n` pictures by name.
pub fn names(n: usize, names: impl Iterator<Item = String>) -> String {
    if n == 0 {
        return "No picture was found in it.".into();
    }
    // (One more takes the line that would say so.)
    let few = if n == NAMED + 1 { n } else { NAMED };
    let mut all: Vec<String> = names.take(few).collect();
    if n > few {
        all.push(format!("and {} more", thousands((n - few) as i128)));
    }
    all.join("\n")
}

/// "JPEG, quality 90". `quality`: None if it has none.
pub fn format_as(format: &SaveFormat, quality: Option<u8>, lossless: bool) -> String {
    match quality {
        _ if lossless => format!("{}, lossless", format.name()),
        Some(quality) => format!("{}, quality {quality}", format.name()),
        None => format.name().into(),
    }
}

/// `cropping`: there may be a crop box, which is not for them.
pub fn many_go(folder: &str, format: &str, cropping: bool) -> String {
    let whole = if cropping { " The whole pictures are saved: the crop box isn't used for them." } else { "" };
    format!("They will be saved as {format} in\n{folder}\nA file that is there already stays: the new one gets a number after its name.{whole}")
}

/// The status line while the panel is closed.
pub fn converting(so_far: &str, stops: bool) -> String {
    if stops { "Stopping\u{2026}".into() } else { format!("Converting: {so_far}  (Esc stops)") }
}

/// Behind the line that says how many are saved.
pub fn many_failed(n: usize) -> String {
    format!("  \u{b7}  {} couldn't be saved", thousands(n as i128))
}

/// `parts` with a line between them, no more than `most`.
pub fn first_of(parts: &[String], most: usize) -> String {
    let mut text = parts.iter().take(most).map(|p| p.trim_end()).collect::<Vec<_>>().join("\n\n");
    if parts.len() > most {
        text += &format!("\n\nand {} more", thousands((parts.len() - most) as i128));
    }
    text
}

/// They are being converted, and the window is closed or others are dropped.
pub const STILL_CONVERTING: &str = "The pictures dropped before are still being converted.";
pub const STILL_CONVERTING_MORE: &str =
    "Let them be finished and close then, or stop and close now: those that are saved by then stay.";
pub const CLOSES_WHEN_CONVERTED: &str = "The window closes when the pictures are converted.";
/// The panel is closed, and offers them again with another folder.
pub const ANOTHER_FOLDER: &str = "The panel (C) offers to save them in another folder.";
pub const MANY_SAVED_MEANWHILE: &str = "The pictures are converted now.";

/// The titles of the two dialogs that ask for a name.
pub const EXPORT_TITLE: &str = "Export";
pub const SAVE_AS_TITLE: &str = "Save as";
pub const OVERWRITE: &str = "Pick a different name: that would overwrite the original.";

/// A format in the list of such a dialog.
pub fn filter(format: &SaveFormat) -> String {
    format!("{} (*{})", format.label, format.ext)
}

/// The box that asks for the quality when the whole picture is saved as something else.
pub fn options_title(format: &SaveFormat) -> String {
    format!("Save as {}", format.name())
}

/// `lost`: what the format doesn't keep (`export::loses`), of which the bits are told, and
/// that one of two pictures is left out.
pub fn options(name: &str, (w, h): (u32, u32), lost: &[Lost]) -> String {
    let bits = |l: &&Lost| matches!(l, Lost::Bits(_) | Lost::Depth(..) | Lost::Floats(_) | Lost::Scaled(_) | Lost::Shared(_));
    let other = |l: &&Lost| matches!(l, Lost::Still | Lost::Film);
    let told = lost.iter().find(bits).into_iter().chain(lost.iter().find(other));
    let told = told.map(|l| format!("\n{}", l.words())).collect::<String>();
    format!("{name}\n{}{told}", pixels(w, h))
}

/// Behind the words for a file that is saved: which of two pictures it lacks. (What
/// else is lost was told before; not every way to save tells it.)
pub fn left_out(lost: &[Lost]) -> String {
    let of = |l: &Lost| match l {
        Lost::Still => Some("  \u{b7}  without the still picture beside the animation"),
        Lost::Film => Some("  \u{b7}  without the animation beside the picture"),
        _ => None,
    };
    lost.iter().filter_map(of).collect()
}

pub const LOSSLESS_EXACT: &str = "Lossless (every pixel exact, bigger file)";
pub const SAVE: &str = "Save";

/// These three are not 1.1.0's. The name typed got an ending, and is a file's now.
pub fn replace(name: &str) -> String {
    format!("{name} already exists.\nDo you want to replace it?")
}

/// The file may take `most` bytes, and the disk has `left`.
pub fn little_room(name: &str, most: u64, left: u64) -> String {
    format!(
        "There may be too little room for {name}: it can take up to {}, and the disk has {} left.\n\nSave it anyway?",
        bytes(most as f64),
        bytes(left as f64)
    )
}

/// As `SAVE_AS_WAITS_FOR_RAW` in the viewer's words.
pub const EXPORT_WAITS_FOR_RAW: &str = "Opening Export once the RAW data is in\u{2026}";

/// `name`: the new file's, here and below.
pub fn saving(name: &str, format: &SaveFormat) -> String {
    if format.can_cancel {
        return format!("Saving {name}\u{2026}  (Esc cancels)");
    }
    format!(
        "Saving {name}\u{2026}  ({} is encoded in one go and can't be stopped part-way: Esc only takes effect when that \
         has finished)",
        format.name()
    )
}

/// `format`: None while only a preview is made.
pub fn cancelling(format: Option<&SaveFormat>) -> String {
    match format {
        Some(f) if !f.can_cancel => format!(
            "Cancelling\u{2026}  {} can't be stopped part-way, so this waits for its encoder to finish; nothing will be \
             saved.",
            f.name()
        ),
        _ => "Cancelling\u{2026}".into(),
    }
}

pub const CANCELLED: &str = "Save cancelled.";

pub fn not_saved(name: &str) -> String {
    format!("{name} was not saved.")
}

/// `why`: `error::plain_words`.
pub fn save_failed(name: &str, why: &str) -> String {
    format!("Couldn't save {name}:\n{why}")
}

/// A common limit of the labs that prints are sent to.
const UPLOAD_LIMIT: u64 = 2 << 30;

/// `print`: a crop box was exported while the mode was Print. The whole picture is
/// never a print, whatever the mode: no PPI is named then, and no limit of the labs.
pub fn saved(name: &str, file: &Saved, print: bool) -> String {
    let at = if print { format!(" at {} PPI", commas(file.ppi, 0)) } else { String::new() };
    let warning = if print && file.bytes > UPLOAD_LIMIT {
        "  \u{b7}  over 2 GB, more than many print labs accept: lower the PPI or use JPEG"
    } else {
        ""
    };
    format!(
        "Saved {name}  \u{b7}  {}{at}  \u{b7}  {}  \u{b7}  {:.1} s  \u{b7}  colour: {}{warning}",
        pixels(file.width, file.height),
        bytes(file.bytes as f64),
        file.seconds,
        file.colour
    )
}

/// A file's size. (A number with a fraction, as the estimate under a preview is.)
pub fn bytes(n: f64) -> String {
    let megabytes = n / (1u64 << 20) as f64;
    if megabytes >= 1024.0 {
        format!("{:.2} GB", megabytes / 1024.0)
    } else {
        format!("{} MB", commas(megabytes, 1))
    }
}

/// The status line while the export's preview is made, and after it. (What stands in
/// the preview's own window is in `preview.rs`.)
pub fn previewing(format: &SaveFormat) -> String {
    format!("Making a preview of the {} export\u{2026}  (Esc cancels)", format.name())
}

/// `what`: the format with its quality, as over the preview: "JPEG, quality 90".
pub fn preview_ready(what: &str) -> String {
    format!("Preview ready: {what}.")
}

/// In front of what is said of an animation's preview.
pub const FIRST_OF_FILM: &str = "This is the first frame, by itself; the saved file has all of them.  ";
/// Behind the size told there, which is that of what is shown.
pub const SIZE_OF_FILM: &str = "the size of the file with all the frames is known only once it is saved.";
/// The same where a still picture is shown that is none of the frames.
pub const STILL_OF_FILM: &str = "This is the still picture beside the animation; the saved file has the animation's frames instead.  ";

pub const PREVIEW_CANCELLED: &str = "Preview cancelled.";
/// It failed; a box says why (`preview_failed`).
pub const NO_PREVIEW: &str = "No preview.";

/// `why`: `error::plain_words`.
pub fn preview_failed(why: &str) -> String {
    format!("Couldn't make the preview:\n{why}")
}

/// The window is closed while a file is saved: what is asked, and the three answers.
pub fn still_saving(name: &str) -> String {
    format!("{name} is still being saved.")
}

pub fn still_saving_more(format: &SaveFormat) -> String {
    if format.can_cancel {
        return "Let the save finish and close then, or stop it and close now: nothing is saved if it is stopped.".into();
    }
    format!(
        "{} is encoded in one go and can't be stopped part-way, so either way the window closes when its encoder has \
         finished. Let it finish to keep the file; stop it and nothing is saved.",
        format.name()
    )
}

pub const FINISH_THEN_CLOSE: &str = "Finish saving, then close";
pub const STOP_AND_CLOSE: &str = "Stop saving and close";
pub const KEEP_OPEN: &str = "Keep the window open";

/// It has come to its end while that is asked. (1.1.0 goes on saying the first.)
pub fn saved_meanwhile(name: &str) -> String {
    format!("{name} is saved now.")
}

pub const NOTHING_IN_THE_WAY: &str = "The window can be closed.";

pub fn closes_when_saved(name: &str) -> String {
    format!("Saving {name}\u{2026}  The window closes when it is saved.")
}

pub fn closes_when_stopped(format: &SaveFormat) -> String {
    if format.can_cancel {
        return "Cancelling\u{2026}  The window closes when the save has stopped.".into();
    }
    format!(
        "Cancelling\u{2026}  {} can't be stopped part-way: the window closes when its encoder has finished, and nothing \
         will be saved.",
        format.name()
    )
}

const SYSTEM: &str = if cfg!(windows) {
    "Windows"
} else if cfg!(target_os = "macos") {
    "macOS"
} else {
    "The system"
};

/// `why`: the system's own words, here and below.
pub fn cannot_open(name: &str, why: &str) -> String {
    format!(
        "{SYSTEM} couldn't open {name} ({why}). The file may have been moved or deleted, or no program is set up to open \
         this kind of file."
    )
}

pub fn cannot_show(path: &str, why: &str) -> String {
    format!("{SYSTEM} couldn't open the folder ({why}). The file is at:\n{path}")
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::PathBuf;

    use dfv_engine::export::formats::save;
    use dfv_engine::export::Phases;

    use super::*;

    fn table() -> Vec<(&'static str, String)> {
        let lines = include_str!("tables/words.txt").lines();
        // (1.1.0 saved every picture as 8-bit.)
        let now = |text: &str| text.replace("\\n", "\n").replace("(shown and saved as 8-bit)", "(shown as 8-bit)");
        lines.map(|l| l.split_once('\t').unwrap()).map(|(what, text)| (what, now(text))).collect()
    }

    /// Every text that stands on 1.1.0's panel is here, and no other.
    #[test]
    fn the_panel_has_the_same_words() {
        let all = |what: &str| table().into_iter().filter(|t| t.0 == what).map(|t| t.1).collect::<BTreeSet<_>>();
        let mut texts: BTreeSet<String> = [
            IMAGE, NO_IMAGE, OUTPUT_SIZE, RESOLUTION, PRINT, FREEFORM, CUSTOM, SWAP, WIDTH, HEIGHT, SIZE, INCHES, PPI, SCREEN,
            PIXELS, SCALE, PERCENT, OF_THE_BOX, CROP, LARGEST, CENTRE, ANGLE, DEGREES, CLOCKWISE, LEVEL, THIRDS, SAFE,
            OUTPUT_FILE, FORMAT, QUALITY, LOSSLESS, COLOUR, LINEAR, ABOUT, EXPORT, PREVIEW_BUTTON, EXPORT_BUTTON, CANCEL,
            OPEN_RESULT, SHOW_IN_FOLDER,
        ]
        .map(String::from)
        .into();
        texts.extend(SIZES.iter().chain(&PPI_CHOICES).chain(&COLOURS).map(|s| s.to_string()));
        texts.extend(SCREENS.map(screen));
        assert_eq!(texts, all("panel"));
        let tips = [RESOLUTION_TIP, PRINT_TIP, FREEFORM_TIP, CROP_TIP, LINEAR_HELP, PREVIEW_TIP];
        assert_eq!(BTreeSet::from(tips.map(String::from)), all("tip"));
    }

    #[test]
    fn a_save_is_told_in_the_same_words() {
        let [tiff, webp, jxl] = ["tiff", "webp", "jxl"].map(|key| save(key).unwrap());
        let name = "new.tif";
        let size = (12345, 678);
        let file = |width, height, ppi, bytes, seconds| Saved {
            path: PathBuf::from(name),
            width,
            height,
            ppi,
            bytes,
            seconds,
            resampler: None,
            colour: "kept sRGB".into(),
            from_ram: true,
            format: tiff.label,
            lost: Vec::new(),
            pictures: 1,
            phases: Phases::default(),
        };
        let big = 2u64 << 30;
        let why = "No such file or directory";
        let mut ours: Vec<(&str, String)> = vec![
            ("hint", CROP_HINT.replace(ctrl!(), "Ctrl")),
            ("picture", picture("a.tif", size, 8, None, false)),
            ("picture", picture("a.tif", size, 16, Some("Display P3"), true)),
            ("picture", picture("a.tif", size, 12, None, false)),
            ("export title", EXPORT_TITLE.into()),
            ("export filter", filter(tiff)),
            ("save as title", SAVE_AS_TITLE.into()),
            ("options", options("new.webp", size, &[])),
            ("options", options("new.webp", size, &[Lost::Transparency, Lost::Bits(16)])),
            ("options title", options_title(webp)),
            ("options lossless", LOSSLESS_EXACT.into()),
            ("options button", SAVE.into()),
            ("options button", CANCEL.into()),
            ("overwrite", OVERWRITE.into()),
            ("no box", NO_BOX.into()),
            ("saving tiff", saving(name, tiff)),
            ("saved", saved(name, &file(10800, 7200, 300.4, 123_456_789, 2.25), false)),
            ("saving jxl", saving("new.jxl", jxl)),
            ("saved print", saved(name, &file(10800, 7200, 1200.0, big, 2.25), true)),
            ("saved big print", saved(name, &file(10800, 7200, 300.4, big + 1, 2.25), true)),
            ("saved big", saved(name, &file(10800, 7200, 300.4, 5_555_555_555, 61.05), false)),
            ("saved small", saved(name, &file(1, 1, 300.4, 99, 0.0), false)),
            ("cancelled", CANCELLED.into()),
            ("not saved", not_saved(name)),
            ("save failed", save_failed(name, "The reason is given in these words.")),
        ];
        for (format, name, cancel, finish, stop) in [
            (tiff, name, "cancelling tiff", "closing finish tiff", "closing stop tiff"),
            (jxl, "new.jxl", "cancelling jxl", "closing finish jxl", "closing stop jxl"),
        ] {
            ours.extend([
                (cancel, cancelling(Some(format))),
                ("closing", still_saving(name)),
                ("closing more", still_saving_more(format)),
                ("closing button", FINISH_THEN_CLOSE.into()),
                ("closing button", KEEP_OPEN.into()),
                ("closing button", STOP_AND_CLOSE.into()),
                (finish, closes_when_saved(name)),
                (stop, closes_when_stopped(format)),
            ]);
        }
        ours.extend([
            ("cancelling a preview", cancelling(None)),
            ("previewing", previewing(jxl)),
            ("preview ready", preview_ready("JPEG XL, quality 90")),
            ("preview cancelled", PREVIEW_CANCELLED.into()),
            ("no preview", NO_PREVIEW.into()),
            ("preview failed", preview_failed("The reason is given in these words.")),
            ("cannot open", cannot_open("new.docx", why)),
            ("cannot show", cannot_show("x/new.docx", why)),
        ]);
        let theirs = table().into_iter().filter(|t| !["panel", "tip"].contains(&t.0) && !t.0.starts_with("bytes "));
        // (1.1.0 was for Windows only, and says so.)
        let theirs: Vec<_> = theirs.map(|(what, text)| (what, text.replace("Windows couldn't", &format!("{SYSTEM} couldn't")))).collect();
        assert_eq!(ours, theirs);
    }

    /// Which of two pictures is left out is told in the box that asks, and once it is saved.
    #[test]
    fn what_is_beside_is_told() {
        let of = |lost: &[Lost]| (options("a.webp", (5, 4), lost).lines().count(), left_out(lost));
        assert_eq!(of(&[Lost::Transparency]), (2, String::new()));
        assert_eq!(of(&[Lost::Bits(16), Lost::Still]), (4, "  \u{b7}  without the still picture beside the animation".into()));
        assert_eq!(of(&[Lost::Film]), (3, "  \u{b7}  without the animation beside the picture".into()));
    }

    #[test]
    fn a_files_size_is_told_in_the_same_words() {
        let mut sizes = 0;
        for (what, text) in table() {
            let Some(n) = what.strip_prefix("bytes ") else { continue };
            assert_eq!(bytes(n.parse().unwrap()), text, "{n}");
            sizes += 1;
        }
        assert_eq!(sizes, 10);
    }

    #[test]
    fn numbers_as_python_writes_them() {
        // f"{x:,.0f}", f"{x:,.1f}", and round(x, 2) without zeros.
        for (x, no, one) in [
            (0.5, "0", "0.5"),
            (1.5, "2", "1.5"),
            (999.95, "1,000", "1,000.0"),
            (1234567.25, "1,234,567", "1,234,567.2"),
            (1e21, "1,000,000,000,000,000,000,000", "1,000,000,000,000,000,000,000.0"),
            (f64::INFINITY, "inf", "inf"),
            (-0.5, "-0", "-0.5"),
            (-0.0, "-0", "-0.0"),
            (-1234.75, "-1,235", "-1,234.8"),
            (f64::NEG_INFINITY, "-inf", "-inf"),
        ] {
            assert_eq!((commas(x, 0).as_str(), commas(x, 1).as_str()), (no, one));
        }
        for (x, text) in [(3.4, "3.4"), (-0.004, "0"), (0.005, "0.01"), (0.015, "0.01"), (-179.996, "-180"), (90.0, "90")] {
            assert_eq!(angle(x), text);
        }
    }
}
