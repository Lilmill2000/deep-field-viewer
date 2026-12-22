//! `dfv_app formats [--json]`: every kind with its extensions, its MIME type
//! and what can be done with it, from `dfv_engine::kinds`. Item F4 fills this
//! in; R1 makes the packages' file types from the JSON.

/// Print the list, as a table to read or as JSON. Gives the exit code.
pub fn run(json: bool) -> i32 {
    let _ = json;
    crate::tell(&crate::words::not_yet("list the formats"));
    crate::EXIT_NOT_YET
}
