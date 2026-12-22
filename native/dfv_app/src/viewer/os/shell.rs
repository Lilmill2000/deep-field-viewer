//! "Show in folder" and "Open result" on Linux and macOS: item L4 fills this in.

use std::path::Path;

/// Open the file's folder with the file selected. False when that failed.
pub fn reveal(path: &Path) -> bool {
    let _ = path;
    false
}

/// Open the file with the program the user has chosen for its kind.
pub fn open_with_default(path: &Path) -> bool {
    let _ = path;
    false
}
