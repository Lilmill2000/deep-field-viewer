//! Every user-facing string of the engine, verbatim from the Python engine
//! (design Appendix B). Fixed texts are consts; texts with numbers or words
//! in them are functions. Apostrophes are plain `'`. Where Python's text names
//! Windows or a drive, the other systems have words of their own (P6-S5;
//! `tests/windows_only.rs` looks for more).

use crate::foreign::Foreign;
use crate::text::{py_cut, py_first_line, py_strip, size_words, thousands};

// ---------------------------------------------------------------------------
// B.1 First look (imaging.py:716-738)
// ---------------------------------------------------------------------------

/// FileNotFound.
#[cfg(windows)]
pub const GONE: &str = "This file is no longer there. It may have been moved, renamed or deleted, or its drive unplugged.";
#[cfg(not(windows))]
pub const GONE: &str = "This file is no longer there. It may have been moved, renamed or deleted, or its disk unplugged.";

/// A drive that went away while a file was read from it, or that can't read a part of it
/// (Os; new, P6-S6).
#[cfg(windows)]
pub const DRIVE_WENT: &str = "This file could only be read in part: its drive or network folder went away meanwhile, or can't read the rest of it. Check that it is connected and try again.";

/// A folder (Value).
pub const FOLDER: &str = "This is a folder, not a picture.";

/// Permission.
pub const LOCKED: &str = "This file can't be read just now: another program has it open and isn't sharing it, or you don't have permission to read it. Close it in the other program (or wait until that has finished saving) and try again.";

/// Any other OS error (Os); `strerror` is the CRT's `strerror(errno)` text.
#[cfg(windows)]
pub fn system_couldnt_read(strerror: &str) -> String {
    format!("Windows couldn't read this file ({strerror}). Check that its drive is connected and try again.")
}
#[cfg(not(windows))]
pub fn system_couldnt_read(strerror: &str) -> String {
    format!("This file couldn't be read ({strerror}). Check that its disk is connected and try again.")
}

/// An empty file (Damaged).
pub const EMPTY: &str = "This file is empty (0 bytes): there is no picture in it. It was probably not saved or copied completely, so get a fresh copy.";

// ---------------------------------------------------------------------------
// B.2 Warnings
// ---------------------------------------------------------------------------

/// `Store::open_range`: the embedded picture asked for lies outside the file (new, P3-9).
pub const EMBEDDED_OUTSIDE: &str = "This file is damaged or incomplete: the small picture inside it lies past the end of the file. Get a fresh copy of the file if you can.";
/// imaging.py:663.
pub const DAMAGED_PART: &str = "This file is damaged or incomplete: part of the picture is missing or wrong. Get a fresh copy of the file if you can.";

/// A PICT that is more than pictures (new, P6-F17).
pub const PICT_LEFT_OUT: &str = "This file also holds lines, shapes or text, which this viewer can't draw: only the pictures in it are shown.";
/// Any EPS that is shown (new, P6-F17).
pub const EPS_PREVIEW: &str = "This is only the small preview that the file has with it: the drawing itself is written in PostScript, which this viewer can't draw.";

/// `Store::again_to_save` (new, P6-V9): the file isn't the one that was opened.
pub const CHANGED: &str = "This picture's file has been changed since it was opened. The picture is too big for the free memory, so it is read from its file again to be saved, and what is there now may be another picture. Open the file again, then save it.";
/// `export::save` (P6-E5 with M2): the same, of one with more than 8-bit RGB, which is read for the save.
pub const CHANGED_MEANWHILE: &str = "This picture's file was changed after it was opened to be saved, and what is there now may be another picture. Open the file again, then save it.";

/// imaging.py:665, with `{said}` filled in.
pub fn damaged_read(said: &str) -> String {
    format!("This file is slightly damaged ({said}), but the whole picture could still be read. Get a fresh copy of the file if anything looks wrong.")
}

/// A camera RAW shown by the camera's own preview, as its sensor data can't
/// be read (P6-F10). `cut`: the file's end is missing.
pub fn raw_is_preview(cut: bool) -> String {
    let why = if cut {
        "This camera RAW file is incomplete: its end is missing"
    } else {
        "The sensor data of this camera RAW file can't be read: it is damaged, or of a variety this viewer doesn't read"
    };
    format!("{why}. This is the camera's own preview instead. Get a fresh copy of the file if you can.")
}

/// A camera RAW shown by the camera's own preview, as it is too big for the memory
/// (P6-F20b).
pub const RAW_TOO_BIG: &str = "This camera RAW file needs more memory to be developed than is free now, so this is the camera's own preview instead. Close other programs or other pictures and open it again to see the picture made from its sensor data.";

/// The camera's own JPEG was asked for (`How::camera_preview`), and the sensor's data is
/// what was read (P6-F10b).
pub const RAW_WITHOUT_JPEG: &str = "This camera RAW file holds no JPEG of the camera's that can be read, so this is the picture made from its sensor data.";

/// formats.py:120.
pub const INCOMPLETE: &str = "This file is incomplete: its end is missing, so part of the picture is blank or wrong. Get a fresh copy of the file if you can.";

/// dfv_core's PNG warning (`png/read/mod.rs`, WARNED).
pub const PNG_WARNED: &str = "This PNG file is damaged (a checksum does not match, or its end is missing): parts of the picture may be wrong.";

/// The words in `PNG_WARNED`'s first parenthesis, the `said` of `damaged_read`.
pub const PNG_WARNED_SAID: &str = "a checksum does not match, or its end is missing";

// ---------------------------------------------------------------------------
// B.3 Errors raised by open and load
// ---------------------------------------------------------------------------

/// A PNG header claiming more pixels than the file can hold (Damaged; imaging.py:756-759),
/// or another's (`big::Source::holds`).
pub fn png_size_claim(w: u64, h: u64) -> String {
    format!(
        "The file says the picture is {} x {} px, but the file is far too small to hold that many pixels. It is damaged or only partly downloaded: get a fresh copy of it.",
        thousands(w.into()),
        thousands(h.into())
    )
}

/// Width or height 0 (Value; imaging.py:815-816).
pub const NO_PIXELS: &str = "The file says the picture has no pixels, so there is nothing to show. It is probably damaged.";

/// A file that has to be unpacked whole and does not fit (TooBig; imaging.py:853-857).
/// `spare` is `max(0, share - nbytes)`, already clamped by the caller or here.
pub fn unpacked_whole(w: u64, h: u64, scratch: f64, spare: f64) -> String {
    format!(
        "This picture is {} x {} px, and its kind of file has to be unpacked whole to be read, which takes about {} of memory, but only {} can be spared. Close other programs to free memory, or convert the picture to TIFF or PNG and open that.",
        thousands(w.into()),
        thousands(h.into()),
        size_words(scratch),
        size_words(spare.max(0.0))
    )
}

/// A picture that is wanted whole, and is too big for that (TooBig;
/// `Store::open`).
pub fn too_big_to_hold(w: u64, h: u64, need: f64, spare: f64) -> String {
    format!(
        "This picture is {} x {} px and needs about {} of memory to be read whole, but only {} can be spared. Close other programs to free memory and try again.",
        thousands(w.into()),
        thousands(h.into()),
        size_words(need),
        size_words(spare.max(0.0))
    )
}

/// No room on the disk for the scratch file of a picture that is too big for
/// the memory (`reduced::spill_frame`).
pub fn no_room_to_unpack(bytes: u64) -> String {
    format!(
        "{NO_ROOM_TO_UNPACK}: it takes about {}. Free some disk space, or close other programs to free memory, and try again.",
        size_words(bytes as f64)
    )
}

/// How `no_room_to_unpack` begins.
pub const NO_ROOM_TO_UNPACK: &str = "This picture is too big for the free memory, so it is unpacked to the disk first, and there is no room for that";

/// The scratch file of such a picture can't be made, though there may be room.
pub const NO_PLACE_TO_UNPACK: &str = "This picture is too big for the free memory, so it is unpacked to the disk first, and that failed: the folder for temporary files is missing or can't be written to. Mend that, or close other programs to free memory, and try again.";

/// `_to_vips` (TooBig).
pub const TOO_BIG_FOR_ROWS: &str = "This picture is too big for the free memory, and this kind of file can't be read a few rows at a time. Close other programs to free memory and try again.";

/// `_damaged`, unsupported variety (Unreadable; imaging.py:1654-1656). Its `said`
/// is `[f"zune-jpeg: {said}"]` in the native port (`libvips: ` in Python).
pub const VARIETY_CANT_DECODE: &str = "This file is of a variety this viewer can't decode. Try opening it in the program that made it and saving it again, or as a TIFF or PNG.";

/// The words in a decoder's message that mean "a variety not supported", not damage
/// (imaging.py `_NOT_DAMAGE`); matched against `said.lower()`.
pub const NOT_DAMAGE: [&str; 4] = ["unsupported", "not supported", "not been built in", "not built"];

/// An SVG that asks for more than any drawing (TooBig; `svg/`).
pub const SVG_TOO_MUCH: &str = "This SVG drawing is too complicated to show: it is a small file, but asks for more work and memory than this computer can give it. If a program made it, export it from there as a PNG and open that.";

/// An SVG with more text than is read (TooBig; `svg/read.rs`).
pub fn svg_too_long(most: u64) -> String {
    format!("This SVG drawing is too big to open: it has more than {} of text. Export it as a PNG from a drawing program and open that.", size_words(most as f64))
}

/// A size asked for that is more than is drawn (TooBig; `svg.rs`).
pub fn svg_too_large(w: u64, h: u64, most: u64) -> String {
    format!(
        "A drawing can't be made {} x {} px: the most is {} px a side. Ask for a smaller size.",
        thousands(w.into()),
        thousands(h.into()),
        thousands(most.into())
    )
}

/// A PDF that opens with a password only (Unreadable; `pdf/doc.rs`).
pub const PDF_LOCKED: &str = "This PDF can't be opened without its password. Open it in a PDF program that asks for the password, and save or print it from there without one.";

/// A PDF locked in a way that isn't known here (Unreadable; `pdf/doc.rs`).
pub const PDF_SEALED: &str = "This PDF is protected in a way that this program can't read. Open it in the PDF program it is meant for, and print it from there to a new PDF.";

/// A page that asks for more than any page (TooBig; `pdf/`).
pub const PDF_TOO_MUCH: &str = "This page is too complicated to show: it asks for more work than any page should. If you can, save the PDF again from the program that made it.";

/// Letters are left out of a page (`pdf/page.rs`).
pub const PDF_NO_FONT: &str = "Some letters of this page aren't shown: the PDF doesn't hold their font, and this computer has none with such letters.";

/// `said` for `_damaged` when the decoder said nothing.
pub const NO_REASON_GIVEN: &str = "no reason given";

/// `_damaged`, otherwise (Damaged; imaging.py:1657-1659).
pub fn damaged_said(said: &str) -> String {
    format!("This file is damaged or incomplete: it can't be read all the way through, so the picture can't be shown whole. Get a fresh copy of the file.\n(What the reader said: {said})")
}

/// Memory, `_png_again` (imaging.py:1728-1729).
pub const NO_MEMORY_TO_READ: &str = "There wasn't enough free memory to read this picture. Close other programs to free memory and open it again.";

/// Rows `y0+1 ..= y1` of a slab PNG can't be decoded (Damaged; imaging.py:1497-1500).
pub fn png_slab_damaged(y0: u64, y1: u64) -> String {
    format!(
        "Part of this PNG file is damaged: the pixels from row {} to row {} can't be decoded, so the picture can't be shown whole. Get a fresh copy of the file.",
        thousands(i128::from(y0) + 1),
        thousands(y1.into())
    )
}

/// A file shorter than its header says (Damaged; formats.py:1529-1534).
pub fn incomplete(kind: &str, have: u64, need: u128) -> String {
    format!(
        "This {kind} file is incomplete: it holds {} of the {} bytes its header describes, so it was cut short while being saved, copied or downloaded. If another program is still writing it, wait for that to finish and open it again; otherwise get a fresh copy of the file.",
        thousands(have.into()),
        thousands(need.min(i128::MAX as u128) as i128)
    )
}

/// A TIFF that ends before its last row (Damaged; imaging.py:617-619).
pub const TIFF_SHORT_READ: &str = "This TIFF file is incomplete: it ends before the last of its rows, so it was cut short while being saved, copied or downloaded. Get a fresh copy of the file.";

/// A TIFF strip or tile that can't be decoded (Damaged; imaging.py:1442-1445):
/// rows `row+1 ..= min(h, row+seg_h)`.
pub fn tiff_piece_damaged(row: u64, seg_h: u64, h: u64) -> String {
    format!(
        "Part of this TIFF file is damaged: the pixels from row {} to row {} can't be decoded, so the picture can't be shown whole. Get a fresh copy of the file.",
        thousands(i128::from(row) + 1),
        thousands(h.min(row.saturating_add(seg_h)).into())
    )
}

/// The planner's note on a refused TIFF: `str(p).strip().splitlines()[0][:160]`
/// (imaging.py:803).
pub fn tiff_note(text: &str) -> String {
    py_cut(py_first_line(py_strip(text)), 160).to_string()
}

/// Every reader turned down a file that starts like a TIFF (Damaged; imaging.py:804-808).
/// `note` comes from `tiff_note`; an empty note adds nothing.
pub fn tiff_cant_open(note: &str) -> String {
    let mut s = String::from("This TIFF file can't be opened: it is damaged, or it has not been completely saved or copied yet. If another program is still writing it, wait for that to finish and try again; otherwise get a fresh copy of the file.");
    if !note.is_empty() {
        s.push_str("\n(What the reader said: ");
        s.push_str(note);
        s.push(')');
    }
    s
}

/// A whole-read TIFF listing too few pieces (Damaged; imaging.py:1058-1062; T15).
pub fn tiff_too_few_pieces(w: u64, h: u64, listed: u64, needed: u64) -> String {
    format!(
        "This TIFF file is damaged or incomplete: it says the picture is {} x {} px, but it lists the data of only {} of the {} pieces a picture that size is stored in. Get a fresh copy of the file.",
        thousands(w.into()),
        thousands(h.into()),
        thousands(listed.into()),
        thousands(needed.into())
    )
}

/// The same of a kind that is read by its tiles, where the memory doesn't do for that
/// either: those of a row of them, or `one` that is all of the picture (TooBig; `big`).
pub fn pieces_too_big(kind: &str, w: u64, h: u64, one: bool, need: f64, budget: f64) -> String {
    format!(
        "This {kind} picture is {} x {} px and {}. That needs about {} of memory, but only {} can be spared. Close other programs to free memory, or convert the picture to TIFF and open that.",
        thousands(w.into()),
        thousands(h.into()),
        if one { "stored in one piece, so it has to be decoded whole" } else { "made of large tiles, and those that lie side by side have to be decoded together" },
        size_words(need),
        size_words(budget.max(0.0))
    )
}

/// `formats._check_need` (TooBig; formats.py:243-254): `need` bytes asked,
/// `budget` bytes allowed. The whole-TIFF room text is this with kind "TIFF".
///
/// (Most HEIC and AVIF files can be, by their tiles: with them it is the picture that can't.)
pub fn check_need(kind: &str, w: u64, h: u64, need: f64, budget: f64) -> String {
    let what = if matches!(kind, "HEIC" | "HEIF" | "AVIF") { "picture" } else { "format" };
    format!(
        "This {kind} picture is {} x {} px and needs about {} of memory to open, but only {} can be spared, and this {what} can't be read piece by piece. Close other programs to free memory, or convert the picture to TIFF and open that.",
        thousands(w.into()),
        thousands(h.into()),
        size_words(need),
        size_words(budget.max(0.0))
    )
}

/// `formats._slurp` (TooBig; formats.py:481-484): a file too big to read into
/// memory (used by the mapping fallback, design §6).
pub fn slurp_too_big(kind: &str, size: u64) -> String {
    format!(
        "This {kind} file is {:.1} GB, which is more memory than can be spared to open it, and this format can't be read piece by piece. Close other programs to free memory, or convert the picture to TIFF and open that.",
        size as f64 / (1024.0 * 1024.0 * 1024.0)
    )
}

/// Internal (a library's words, not for the user as is; jpeg_parallel.py:850).
pub const JPEG_RUN_WRONG_SIZE: &str = "a run of JPEG rows decoded to the wrong size";

/// Internal (imaging.py:1282).
pub const VIPS_CANT_SHOW: &str = "libvips can't show this file as it should look";

// ---------------------------------------------------------------------------
// B.4 "Not a picture" and "can't be opened" (formats.py:1410-1445)
// ---------------------------------------------------------------------------

/// formats.py:1410-1411.
pub const NOT_A_PICTURE: &str = "This file isn't a picture this viewer can read: its contents don't match any picture format it knows, whatever the file's name says.";

/// A file that is no picture, or of a kind that no version opens (P6-F4).
#[cold]
pub fn foreign(what: Foreign) -> String {
    let doesnt = "Deep Field Viewer doesn't open";
    match what {
        Foreign::Drawing(a) => format!("This is {a} file, a drawing or a page, which {doesnt}. Open it in the program that made it and export it as a PNG or SVG."),
        Foreign::Packed(a) => format!("This is {a} file, a kind of picture {doesnt}. Open it in a program for such files and save it as a TIFF or PNG."),
        Foreign::Volume(a) => format!("This is {a} volume, a body in many slices, which {doesnt}. Open it in a program for such files and export its slices as TIFF or PNG."),
        Foreign::Video => format!("This is a video or a sound, and {doesnt} these, only pictures. Open it in a video player."),
    }
}

/// `_unreadable("heif")`'s reason (formats.py:1426-1439): `have` says, for
/// each of the Store packages named `names`, whether it is installed (None:
/// it can't be found out, which counts as not).
#[cfg(windows)]
pub fn heic_unreadable(have: &[Option<bool>], names: &[&str]) -> String {
    if have.iter().all(|h| *h == Some(true)) {
        return "Windows' HEIF and HEVC extensions are installed but can't read this HEIC file: it is damaged, or of a kind they don't support. Get a fresh copy of the file, or convert it to JPEG on the phone or computer it came from.".to_string();
    }
    let missing: Vec<String> =
        names.iter().zip(have).filter(|(_, found)| **found != Some(true)).map(|(name, _)| format!("\"{name}\"")).collect();
    format!(
        "This is a HEIC photo, which opens through Windows' own codecs. Install {} from the Microsoft Store, then open the file again.",
        missing.join(" and ")
    )
}

/// The same on Linux, where neither the system nor this program decodes HEVC.
#[cfg(all(unix, not(target_os = "macos")))]
pub const HEIC_NEEDS_LIBHEIF: &str = "This is a HEIC photo, which opens through the system's own decoder. Install libheif with its HEVC part (on Debian and Ubuntu the packages \"libheif1\" and \"libheif-plugin-libde265\"), then open the file again.";

/// The picture of a HEIC file is whole, but the file isn't as it should be.
pub const HEIC_ODD_FILE: &str = "This HEIC file is damaged or incomplete behind its picture. The picture itself is all there.";

/// `_unreadable(kind)`'s generic reason, for a kind whose display name is
/// `name` (None: "This file can't…"). Kind None and `raw?` use `NOT_A_PICTURE`;
/// HEIF has its own text (`heic_unreadable`), and RAW will (P5-9).
pub fn unreadable_kind(name: Option<&str>) -> String {
    let what = match name {
        Some(n) => format!("{n} file"),
        None => "file".to_string(),
    };
    format!("This {what} can't be opened: it is damaged, or of a variety this viewer doesn't read. Try opening it in the program that made it and saving it again, or as a TIFF or PNG.")
}

/// A kind of picture, or a variety of one, this version does not read
/// (PHASE5_DESIGN 4.10; new, no Python text): `name` is the kind's display
/// name, `variety` what is not read ("indexed Photoshop", or the kind's
/// name again for a whole kind). Unreadable, final.
pub fn dropped_kind(name: &str, variety: &str) -> String {
    format!(
        "This {name} file can't be opened: this version of Deep Field Viewer doesn't read {variety} pictures. Open it in the program that made it and save it as a TIFF or PNG."
    )
}

/// A kind that other systems' versions read and this one doesn't yet, as `why`
/// (P6-S4). It has `DROPPED_WORDS`. Unreadable, final.
pub fn not_here_yet(name: &str, system: &str, why: &str) -> String {
    format!(
        "This {name} file can't be opened: this version of Deep Field Viewer doesn't read {name} pictures on {system} yet, as {why}. Convert it to JPEG on the phone or computer it came from."
    )
}

/// The words every dropped-kind message has (`dropped_kind`), by which the
/// sweep (bench/format_check.py) knows a refusal is on the drop list.
pub const DROPPED_WORDS: &str = "this version of Deep Field Viewer doesn't read";

/// The line that joins an `Unreadable`'s reason and its readers' words (formats.py:114).
pub const READERS_SAID: &str = "\n\nWhat the readers said:\n";

// ---------------------------------------------------------------------------
// B.5 plain_words wrappers (deep_field_viewer.py:117-136)
// ---------------------------------------------------------------------------

/// `_NO_MEMORY["open"]`.
pub const NO_MEMORY_OPEN: &str = "There isn't enough free memory to open this picture. Close other programs or other pictures and try again.";
/// `_NO_MEMORY["read"]`.
pub const NO_MEMORY_READ: &str = "The computer ran out of free memory while this picture was loading. Close other programs or other pictures and open it again.";
/// `_NO_MEMORY["save"]`.
pub const NO_MEMORY_SAVE: &str = "There isn't enough free memory to save this. Close other programs and try again, or save as TIFF or PNG, which need very little.";

/// So little that the program can't begin.
pub const NO_MEMORY_START: &str = "There isn't enough free memory to start Deep Field Viewer. Close other programs and try again.";

/// A crop so small that no pixel is left.
pub const NOTHING_TO_SAVE: &str = "There is nothing to save: what is cut out is less than half a pixel wide or high.";

/// `_UNEXPECTED["open"]`.
pub const UNEXPECTED_OPEN: &str = "This file couldn't be opened. It may be damaged, or of a kind this viewer can't read: try opening it in the program that made it and saving it again as a TIFF or PNG.";
/// `_UNEXPECTED["read"]`.
pub const UNEXPECTED_READ: &str = "This file couldn't be read all the way through, so it can't be shown. It is probably damaged or incomplete: get a fresh copy of it if you can.";
/// `_UNEXPECTED["save"]`.
pub const UNEXPECTED_SAVE: &str = "The file couldn't be written, so nothing was saved. Try again; if it happens again, save in another format or to another folder.";
/// `_UNEXPECTED["start"]`.
pub const UNEXPECTED_START: &str = "A part of this program couldn't be started, so it can't open or save pictures. Install Deep Field Viewer again to repair it.";

/// `_DISK_FULL`.
#[cfg(windows)]
pub const DISK_FULL: &str = "The disk is full, so the file couldn't be saved. Free some space on it, or save to another drive.";
#[cfg(not(windows))]
pub const DISK_FULL: &str = "The disk is full, so the file couldn't be saved. Free some space on it, or save to another disk.";

/// `who` in the wrapper line, for save.
pub const WHO_WRITER: &str = "What the writer said";
/// `who` in the wrapper line, for start.
pub const WHO_START: &str = "What went wrong";
/// `who` in the wrapper line, for anything else.
pub const WHO_READER: &str = "What the reader said";

// ---------------------------------------------------------------------------
// B.6 dfv_core PNG errors (passed through by the engine; mod.rs:161-175)
// ---------------------------------------------------------------------------

pub const PNG_NOT_PNG: &str = "This is not a PNG file.";
pub const PNG_BAD_HEADER: &str = "This PNG file is damaged (its header makes no sense).";
pub const PNG_TOO_BIG: &str = "This PNG file is too big to open.";
pub const PNG_BAD_DATA: &str = "This PNG file is damaged (its pixel data cannot be unpacked).";
pub const PNG_CUT_SHORT: &str = "This PNG file is cut short.";
pub const PNG_NO_MEMORY: &str = "There is not enough free memory to open this PNG file.";
pub const PNG_UNREADABLE: &str = "The PNG file could not be read to its end.";

// ---------------------------------------------------------------------------
// Appendix A.3: the CRT's strerror texts, as Python's OSError.strerror gives them
// ---------------------------------------------------------------------------

/// The CRT's `strerror(errno)` (MSVC/UCRT errno numbers), for the errnos the
/// UCRT `_dosmaperr` table can give; None for any other.
pub fn crt_strerror(errno: i32) -> Option<&'static str> {
    Some(match errno {
        1 => "Operation not permitted", // EPERM
        2 => "No such file or directory", // ENOENT
        5 => "Input/output error",      // EIO
        7 => "Arg list too long",       // E2BIG
        8 => "Exec format error",       // ENOEXEC
        9 => "Bad file descriptor",     // EBADF
        10 => "No child processes",     // ECHILD
        11 => "Resource temporarily unavailable", // EAGAIN
        12 => "Not enough space",       // ENOMEM
        13 => "Permission denied",      // EACCES
        17 => "File exists",            // EEXIST
        18 => "Improper link",          // EXDEV
        22 => "Invalid argument",       // EINVAL
        24 => "Too many open files",    // EMFILE
        28 => "No space left on device", // ENOSPC
        32 => "Broken pipe",            // EPIPE
        41 => "Directory not empty",    // ENOTEMPTY
        42 => "Illegal byte sequence",  // EILSEQ (Windows error 1113; checked with Python 2026-12-12)
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_get_thousands_separators() {
        assert_eq!(
            png_size_claim(20000, 20000),
            "The file says the picture is 20,000 x 20,000 px, but the file is far too small to hold that many pixels. It is damaged or only partly downloaded: get a fresh copy of it."
        );
        assert!(incomplete("TIFF", 1234, 1234567)
            .starts_with("This TIFF file is incomplete: it holds 1,234 of the 1,234,567 bytes its header describes,"));
        assert!(png_slab_damaged(0, 1280).contains("from row 1 to row 1,280 can't"));
        assert!(tiff_piece_damaged(1000, 128, 1100).contains("from row 1,001 to row 1,100 can't"));
        assert!(tiff_piece_damaged(0, 128, 1100).contains("from row 1 to row 128 can't"));
    }

    #[test]
    fn sizes_in_words() {
        let mib = 1024.0 * 1024.0;
        let s = unpacked_whole(40000, 30000, 3.0 * 1024.0 * mib, -5.0);
        assert!(s.contains("about 3.0 GB of memory, but only 1 MB can be spared."), "{s}");
        let s = check_need("TIFF", 100000, 100000, 30e9, 2.5 * mib);
        assert!(s.starts_with("This TIFF picture is 100,000 x 100,000 px and needs about 27.9 GB of memory to open, but only 2 MB can be spared,"), "{s}");
        assert!(slurp_too_big("FITS", 3 * 1024 * 1024 * 1024).starts_with("This FITS file is 3.0 GB, which"));
    }

    #[test]
    fn unreadable_kind_names() {
        assert!(unreadable_kind(Some("JPEG")).starts_with("This JPEG file can't be opened: it is damaged,"));
        assert!(unreadable_kind(None).starts_with("This file can't be opened: it is damaged,"));
    }

    #[test]
    fn tiff_replacement_note() {
        assert_eq!(tiff_note("  first line\r\nsecond\n"), "first line");
        assert_eq!(tiff_note(&"x".repeat(200)).len(), 160);
        assert!(tiff_cant_open("").ends_with("get a fresh copy of the file."));
        assert!(tiff_cant_open("bad strip").ends_with("get a fresh copy of the file.\n(What the reader said: bad strip)"));
    }

    #[test]
    fn png_warning_said_is_its_parenthesis() {
        let open = PNG_WARNED.find('(').unwrap();
        let close = PNG_WARNED.find(')').unwrap();
        assert_eq!(&PNG_WARNED[open + 1..close], PNG_WARNED_SAID);
    }

    #[test]
    fn strerror_table() {
        assert_eq!(crt_strerror(2), Some("No such file or directory"));
        assert_eq!(crt_strerror(13), Some("Permission denied"));
        assert_eq!(crt_strerror(28), Some("No space left on device"));
        assert_eq!(crt_strerror(42), Some("Illegal byte sequence"));
        assert_eq!(crt_strerror(9999), None);
    }
}
