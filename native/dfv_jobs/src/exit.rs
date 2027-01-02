//! How a command ends (PHASE2_DESIGN 2.6): its program's exit code, and a picture's
//! among many.

pub const EXIT_DONE: i32 = 0;
/// The picture could not be opened, read or saved.
pub const EXIT_FAILED: i32 = 1;
pub const EXIT_USAGE: i32 = 2;
pub const EXIT_NOT_YET: i32 = 3;
pub const EXIT_CANCELLED: i32 = 4;
