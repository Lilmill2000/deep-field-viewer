//! Any text as the options of a request: what is taken comes back the same from the line
//! that a worker gets.
#![no_main]

use dfv_jobs::options::{parse, Ask, Route};

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else { return };
    for route in [Route::Info, Route::Thumbnail, Route::Convert] {
        if let Ok(ask) = parse(route, text) {
            let line = ask.to_line();
            assert!(!line.contains(char::is_control), "{line:?}");
            assert_eq!(Ask::from_line(&line).as_ref(), Ok(&ask), "{line:?}");
        }
    }
    let _ = Ask::from_line(text);
});
