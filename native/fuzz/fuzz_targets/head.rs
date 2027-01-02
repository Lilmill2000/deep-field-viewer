//! Any bytes as a request: read at once and in pieces it is the same one, or none.
#![no_main]

#[path = "../../dfv_server/tests/common/fake.rs"]
mod fake;

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    if let [piece, input @ ..] = data {
        fake::holds(input, *piece as usize % 64 + 1);
    }
});
