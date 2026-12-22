//! P6-F10: `DFV_RAW=windows` reads camera RAW with Windows' codec, as before
//! (a file of its own: the variable counts for the whole process).
#![cfg(windows)]

use std::path::PathBuf;

use dfv_engine::{Budget, Store};

#[test]
fn the_hidden_switch_brings_windows_codec_back() {
    let data = std::env::var_os("DFV_BENCH_DATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("..").join("dfv-bench-data"));
    let path = data.join("corpus").join("photo.CR2");
    if !path.is_file() {
        eprintln!("photo.CR2 not in the corpus: skipped");
        return;
    }
    let budget = Budget { ram: 16 << 30, workers: 4 };
    for (value, how, size) in [("windows", "camera RAW via Windows codecs", (5202, 3464)), ("", dfv_engine::raw::HOW, (5184, 3456))] {
        // SAFETY: this process has no other thread that reads the environment now.
        unsafe { std::env::set_var("DFV_RAW", value) };
        let store = Store::open(&path, budget).unwrap();
        assert_eq!((store.header().how.as_str(), (store.header().width, store.header().height)), (how, size));
    }
}
