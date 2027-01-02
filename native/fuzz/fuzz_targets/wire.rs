//! Any bytes as what a worker says.
#![no_main]

use dfv_server::wire;

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    let mut got = data.to_vec();
    while let Ok(Some(said)) = wire::take(&mut got) {
        for key in ["width", "memory", "note", "fault"] {
            let value = said.get(key).unwrap_or("");
            assert!(value.len() <= wire::MOST && !value.contains(char::is_control));
            let _ = said.number(key, 1 << 30).map(|n| assert!(n <= 1 << 30));
        }
    }
});
