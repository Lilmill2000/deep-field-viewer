#!/usr/bin/env bash
# Builds the engine's packages for Linux into build/server (docs/ENGINE_DESIGN.md 9). It publishes nothing.
#
#     packaging/server/build.sh program    dfv-server and libdeepfield.so, into native/target/package/release
#     packaging/server/build.sh package    dfv-server-<version>-linux-<x64|arm64>.tar.gz and the library's
#     packaging/server/build.sh image      the container, as dfv-server:<version> in this machine's Docker, looked at
#
# `program` runs where packaging/linux/build.sh's does: in the manylinux_2_28 container, with the libraries of
# native/third_party/build_deps.py and the Rust and GCC whose licences are shipped.
# `image` fetches the DejaVu fonts, if DFV_DEJAVU doesn't name their archive, and the base of the Dockerfile.
# No HEVC decoder is in any of these. DFV_PRIVATE=1 with `program` and `image` builds one in, for yourself alone: its
# name ends in -private, and it must not be given to others.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."

DEJAVU=https://github.com/dejavu-fonts/dejavu-fonts/releases/download/version_2_37/dejavu-fonts-ttf-2.37.tar.bz2
DEJAVU_SHA256=fa9ca4d13871dd122f61258a80d01751d603b4d3ee14095d65453b4e846e17d7
MOST_MB=120     # of the container, unpacked

stop() { echo "$*" >&2; exit 1; }
case "$(uname -m)" in
    x86_64) arch=x64 ;;
    aarch64) arch=arm64 ;;
    *) stop "No package is made for $(uname -m)" ;;
esac
private="${DFV_PRIVATE:+-private}"
built="native/target/package$private/release"
out=build/server
epoch="$(git log -1 --format=%ct 2> /dev/null || date +%s)"
export SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-$epoch}"

build_program() {
    local rust gcc features=()
    rust="$(python3 packaging/unix.py rust "$arch")"
    [ "$(rustc -V | cut -d' ' -f2)" = "$rust" ] || stop "The licences shipped are those of Rust $rust, and this is $(rustc -V): set RUSTUP_TOOLCHAIN"
    gcc="$(gcc -dumpversion)"
    [ "${gcc%%.*}" = 14 ] || stop "The licences shipped are those of GCC 14's libstdc++, and this is $gcc"
    [ -z "$private" ] || features=(--features bundled-hevc)
    CARGO_ENCODED_RUSTFLAGS="$(printf '%s\x1f%s\x1f%s' "--remap-path-prefix=$HOME=home" \
        "--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}/registry/src=crates" "--remap-path-prefix=$PWD=dfv")"
    export CARGO_ENCODED_RUSTFLAGS
    # Each by itself: built together, dfv_core's own C functions would be among the library's.
    for crate in dfv_server dfv_lib; do
        (cd native && cargo build -p "$crate" --release --locked --target-dir "target/package$private" "${features[@]}")
    done
    python3 native/ci/needs.py "$built/dfv-server" "$built/libdeepfield.so" --glibc 2.28 --gcc 8.0.0
}

package() {
    [ -z "$private" ] || stop "No package is made of a private build"
    rm -rf "$out/release"
    python3 packaging/server/pack.py server "$built/dfv-server" "$arch" "$out/release"
    python3 packaging/server/pack.py library "$built/libdeepfield.so" "linux-$arch" "$out/release"
    (cd "$out/release" && ls -l && sha256sum -- *)
}

image() {
    local version name fonts="${DFV_DEJAVU:-$out/dejavu.tar.bz2}" size
    version="$(python3 packaging/server/pack.py names | sed -n 's/^version=//p')$private"
    name="dfv-server:$version"
    mkdir -p "$out"
    [ -f "$fonts" ] || curl -fsSL --proto '=https' --retry 3 -o "$fonts" "$DEJAVU"
    echo "$DEJAVU_SHA256  $fonts" | sha256sum -c --quiet - || stop "$fonts is not DejaVu 2.37"
    rm -rf "$out/context" "$out/fonts"
    mkdir "$out/fonts"
    tar -xjf "$fonts" -C "$out/fonts" --strip-components=1
    python3 packaging/server/pack.py context "$built/dfv-server" "$arch" "$out/fonts" "$out/context"
    docker build --label "org.opencontainers.image.version=$version" --label org.opencontainers.image.licenses=MIT \
        --label org.opencontainers.image.source=https://github.com/Lilmill2000/deep-field-viewer \
        --label "org.opencontainers.image.title=dfv-server" -t "$name" -f packaging/server/Dockerfile "$out/context"
    # Unpacked, as it lies in a container. (What `docker images` says depends on how Docker keeps them.)
    size="$(docker export "$(docker create --name "dfv-size-$$" "$name")" | wc -c)"
    docker rm -v "dfv-size-$$" > /dev/null
    echo "$name: $((size / 1000000)) MB unpacked"
    [ "$size" -le $((MOST_MB * 1000000)) ] || stop "That is more than $MOST_MB MB"
}

case "${1:-}" in
    program) build_program ;;
    package) package ;;
    image) image ;;
    *) stop "$0 program|package|image: see its head" ;;
esac
