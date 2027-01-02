//! What `dfv_app.exe` and its console helper (`bin/dfv_console.rs`) must judge
//! alike. Both are built with this file, so there is no second copy.

/// The lone-path rule (PHASE3_DESIGN §2.1), by how many words there are and
/// the first of them: none opens the viewer empty; exactly one that does not
/// start with `-` and is not a command opens it on that file. Anything else is
/// the command line.
pub fn opens_viewer(words: usize, first: &[u8]) -> bool {
    match words {
        0 => true,
        1 => !first.starts_with(b"-") && !matches!(first, b"convert" | b"decode" | b"info" | b"formats" | b"thumbnails"),
        _ => false,
    }
}

/// Ctrl+C this many milliseconds after the first one, or later, is a second
/// one: it ends the program without waiting for its work.
pub const AGAIN: u64 = 500;

/// What the helper has made for the program it starts, by its process number:
/// `b'j'` the job the program is in, `b'c'` the event that says Ctrl+C was
/// pressed. The program finds them by its parent's number.
#[cfg(windows)]
#[inline(never)]
pub fn name(what: u8, mut helper: u32) -> [u16; 13] {
    let mut name = [b'D', b'F', b'V', what, 0, 0, 0, 0, 0, 0, 0, 0, 0].map(u16::from);
    for to in &mut name[4..12] {
        *to = b'a' as u16 + (helper & 15) as u16;
        helper >>= 4;
    }
    name
}
