#!/bin/sh
# run.sh TARGET SECONDS [JOBS]: what `cargo fuzz run` does, with the compiler that is there.
set -eu
cd "$(dirname "$0")"
target=$1 seconds=$2 jobs=${3:-1}
host=$(rustc -vV | sed -n 's/^host: //p')
export RUSTC_BOOTSTRAP=1 # (for -Zsanitizer)
export RUSTFLAGS="--cfg fuzzing -Zsanitizer=address -Cpasses=sancov-module -Cllvm-args=-sanitizer-coverage-level=4 -Cllvm-args=-sanitizer-coverage-inline-8bit-counters -Cllvm-args=-sanitizer-coverage-pc-table -Cllvm-args=-sanitizer-coverage-trace-compares -Cdebug-assertions"
# (--target: build scripts are left alone.)
cargo build --release --locked --target "$host" --bin "$target"
mkdir -p "corpus/$target" "artifacts/$target"
bin=$(find "target/$host/release" -maxdepth 1 -name "$target" -type f)
exec "$bin" -max_total_time="$seconds" -max_len=4096 -timeout=10 -rss_limit_mb=2048 -jobs="$jobs" -workers="$jobs" -artifact_prefix="artifacts/$target/" "corpus/$target" "seeds/$target"
