#!/usr/bin/env bash
# Builds the Linux downloads into build/release (P6-R3, docs/PHASE6_DESIGN.md 7.4):
#   DeepFieldViewer-<version>-Linux-<x64|arm64>.tar.gz    unpack anywhere and run
#   DeepFieldViewer-<version>-Linux-<x64|arm64>.AppImage  one file that runs
#
#     packaging/linux/build.sh program                     the program, into native/target/package/release
#     packaging/linux/build.sh package [--program FILE] [--out DIR] [--fetch]
#                                                          both downloads from it, looked through
#
# `program` runs where the C library is as old as the oldest the program runs on: in the manylinux_2_28
# container, as native.yml does (package-linux.yml has the steps). It needs native/third_party/build_deps.py's
# libraries, and Rust and GCC in the versions whose licences are shipped.
# `package` runs on any Linux of the same processor with Python 3.11 or later, binutils and squashfs-tools.
# The AppImage begins with a program of the AppImage project, its runtime: the one named below, from
# DFV_APPIMAGE_RUNTIME, or with --fetch from that project's release page. Without it no AppImage is made.
# --out (build): where AppDir, runtime and release go; AppDir and release are emptied first. Nothing is installed, and nothing else comes from the net.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."

# https://github.com/AppImage/type2-runtime/releases/tag/20251108 (read there on 2026-12-25; the notices name what is in it).
# "continuous" is newer, but its files change under the same address.
RUNTIME=20251108
case "$(uname -m)" in
    x86_64) arch=x64 machine=x86_64 runtime_sha256=2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d ;;
    aarch64) arch=arm64 machine=aarch64 runtime_sha256=00cbdfcf917cc6c0ff6d3347d59e0ca1f7f45a6df1a428a0d6d8a78664d87444 ;;
    *) echo "No package is made for $(uname -m)" >&2; exit 1 ;;
esac
stop() { echo "$*" >&2; exit 1; }

stage="${1:-}"
[ $# -eq 0 ] || shift
program=native/target/package/release/dfv_app
out=build
fetch=
while [ $# -gt 0 ]; do
    case "$1" in
        --program) program="${2:?--program FILE}"; shift 2 ;;
        --out) out="${2:?--out DIR}"; shift 2 ;;
        --fetch) fetch=yes; shift ;;
        *) stop "What is $1? See the head of $0" ;;
    esac
done

build_program() {
    local rust gcc
    rust="$(python3 packaging/unix.py rust "$arch")"
    [ "$(rustc -V | cut -d' ' -f2)" = "$rust" ] ||
        stop "The licences shipped are those of Rust $rust, and this is $(rustc -V): set RUSTUP_TOOLCHAIN, or make them again (native/third_party/notices.py)"
    gcc="$(gcc -dumpversion)"
    [ "${gcc%%.*}" = 14 ] || stop "The licences shipped are those of GCC 14's libstdc++, and this is $gcc (native/third_party/notices.toml)"
    # Panics name their source files: by these names, not by where they lie here. (Of two that fit, the later one counts.)
    CARGO_ENCODED_RUSTFLAGS="$(printf '%s\x1f%s\x1f%s' "--remap-path-prefix=$HOME=home" \
        "--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}/registry/src=crates" "--remap-path-prefix=$PWD=dfv")"
    export CARGO_ENCODED_RUSTFLAGS
    (cd native && cargo build -p dfv_app --bin dfv_app --release --locked --target-dir target/package)
}

package() {
    local release="$out/release" runtime="${DFV_APPIMAGE_RUNTIME:-}" name epoch checks=()
    [ -f "$program" ] || stop "No program at $program: build it first ($0 program)"
    # The time of every file in the packages: the commit's, so that the same source gives the same package.
    epoch="$(git log -1 --format=%ct 2> /dev/null || true)"
    [ -n "$epoch" ] || epoch="$(date +%s)"
    export SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-$epoch}"
    python3 packaging/filetypes.py --check --app "$program"
    # (Nothing of an earlier build stays beside this one's.)
    rm -rf "$out/AppDir" "$release"
    python3 packaging/unix.py linux "$program" "$arch" "$out" "$release"

    if [ -z "$runtime" ] && [ -n "$fetch" ]; then
        runtime="$out/runtime-$machine-$RUNTIME"
        curl -fsSL --proto '=https' --retry 3 -o "$runtime" \
            "https://github.com/AppImage/type2-runtime/releases/download/$RUNTIME/runtime-$machine"
    fi
    if [ -n "$runtime" ]; then
        echo "$runtime_sha256  $runtime" | sha256sum -c --quiet - || stop "$runtime is not the runtime of $RUNTIME"
        name="$release/$(python3 packaging/unix.py names | sed -n "s/^appimage_$arch=//p")"
        rm -f "$name.squashfs"
        # (zstd: the runtime reads it, and it unpacks several times faster than gzip. mksquashfs takes the time from SOURCE_DATE_EPOCH.)
        mksquashfs "$out/AppDir" "$name.squashfs" -root-owned -noappend -comp zstd -Xcompression-level 19 -no-xattrs -no-progress -quiet
        cat "$runtime" "$name.squashfs" > "$name"
        rm "$name.squashfs"
        chmod 755 "$name"
        checks=(--runtime "$runtime")
    else
        echo "No AppImage: its runtime isn't here (DFV_APPIMAGE_RUNTIME, or --fetch)"
    fi
    python3 packaging/check_package.py linux "$arch" "$out" "$release" "${checks[@]}"
    (cd "$release" && sha256sum -- *)
}

case "$stage" in
    program) build_program ;;
    package) package ;;
    *) stop "$0 program|package: see its head" ;;
esac
