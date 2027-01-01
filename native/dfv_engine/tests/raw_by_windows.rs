//! P6-F10: `DFV_RAW=windows` reads camera RAW with Windows' codec, as before
//! (a file of its own: the variable counts for the whole process).
#![cfg(windows)]

mod common;

use std::path::PathBuf;

use common::fixture::{self, Want};
use dfv_engine::{Budget, Kind, Store};

#[test]
fn the_hidden_switch_brings_windows_codec_back() {
    let data = std::env::var_os("DFV_BENCH_DATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("..").join("dfv-bench-data"));
    // SAFETY: this process has no other thread that reads the environment now.
    unsafe { std::env::set_var("DFV_RAW", "windows") };
    // T17's fixtures, which are TIFFs, as Python has them of the same codec. (The inks
    // come out black: Python takes the RGBA that Windows makes of them for inks.)
    let list = fixture::named(&["wic_raw_"]);
    assert_eq!(fixture::check_all(&list, Kind::Raw, |_| Want::Python { tolerance: 0 }).len(), 14);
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
