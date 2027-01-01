#!/bin/sh
# Tries the finished Linux packages on a system as it comes, in a container of package-linux.yml (P6-R3):
#
#     try.sh convert FOLDER    every package in FOLDER says its version and formats, and converts a picture there
#                              and back: no display, and nothing installed for it
#     try.sh window FOLDER     installs Xvfb and what the window loads, and has every package show a picture there
#
# FOLDER is only read. Plain sh and coreutils: Debian 10 has no more. "window" installs packages, so it runs on
# GitHub's machines only.
set -eu
what="$1" folder="$(cd "$2" && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
cd "$work"
stop() { echo "FAILED: $*" >&2; exit 1; }

# shellcheck source=/dev/null
. /etc/os-release
echo "$PRETTY_NAME, $(uname -m), $(ldd --version 2>&1 | head -n 1)"

# A picture of 64 x 48 pixels that needs nothing to make: 9,216 digits.
{ printf 'P6\n64 48\n255\n'; seq 1 3000 | tr -d '\n' | head -c 9216; } > a.ppm

mkdir tar
for f in "$folder"/*.tar.gz; do tar -xzf "$f" -C tar; done
set -- tar/*/dfv
for f in "$folder"/*.AppImage; do
    [ ! -e "$f" ] || { cp "$f" .; chmod 755 "$(basename "$f")"; set -- "$@" "./$(basename "$f")"; }
done

# The program with nothing in its environment but what is named here. (No FUSE in a container: the AppImage
# unpacks itself for each start.)
bare() { env -i PATH=/usr/bin:/bin APPIMAGE_EXTRACT_AND_RUN=1 "$@"; }

convert() {
    bare "$1" --version || stop "$1 --version"
    bare "$1" formats > formats.txt || stop "$1 formats"
    [ "$(wc -l < formats.txt)" -gt 40 ] || stop "$1 formats says little"
    bare "$1" convert a.ppm b.png || stop "$1 convert to PNG"
    bare "$1" convert b.png c.tif || stop "$1 convert to TIFF"
    bare "$1" convert c.tif d.jxl --lossless || stop "$1 convert to JPEG XL"
    bare "$1" convert d.jxl e.webp --lossless || stop "$1 convert to WebP"
    bare "$1" convert e.webp f.ppm || stop "$1 convert to PPM"
    [ "$(sha256sum < a.ppm)" = "$(sha256sum < f.ppm)" ] || stop "$1: the picture came back as another one"
    # Without a display the window can't open: one line that says so, and code 5.
    code=0
    bare "$1" b.png > said.txt 2>&1 || code=$?
    [ "$code" -eq 5 ] || stop "$1 without a display ended with $code: $(cat said.txt)"
    [ "$(wc -l < said.txt)" -eq 1 ] || stop "$1 without a display said: $(cat said.txt)"
    rm -f ./?.png ./?.tif ./?.jxl ./?.webp f.ppm
    echo "$1: converts, and says that there is no display"
}

window() {
    bare "$1" convert a.ppm b.png
    rm -f trace.jsonl
    # (Not by "bare": $! would be a shell of its own around the program.)
    env -i PATH=/usr/bin:/bin APPIMAGE_EXTRACT_AND_RUN=1 DISPLAY=:77 HOME="$work" DFV_TRACE="$work/trace.jsonl" "$1" b.png > said.txt 2>&1 &
    viewer=$!
    n=0
    until grep -q '"error":null.*"first_paint_done":[0-9]' trace.jsonl 2> /dev/null; do
        n=$((n + 1))
        kill -0 $viewer 2> /dev/null || stop "$1 ended by itself: $(cat said.txt)"
        [ $n -lt 100 ] || stop "$1 shows nothing after 20 s: $(cat said.txt trace.jsonl 2> /dev/null)"
        sleep 0.2
    done
    kill $viewer
    wait $viewer || true
    echo "$1: shows a picture in its window"
}

install_what_a_desktop_has() {
    [ "${GITHUB_ACTIONS:-}" = true ] || stop "this installs packages: on GitHub's machines only"
    case "$ID" in
        fedora)
            dnf install -yq xorg-x11-server-Xvfb libX11 libX11-xcb libXcursor libXi libxkbcommon libxkbcommon-x11 fontconfig dejavu-sans-fonts ;;
        *)
            # Debian 10 has moved to the archive, whose lists are out of date by now.
            if [ "$VERSION_ID" = 10 ]; then
                echo 'deb http://archive.debian.org/debian buster main' > /etc/apt/sources.list
                echo 'Acquire::Check-Valid-Until "false";' > /etc/apt/apt.conf.d/99old
            fi
            apt-get update -q
            apt-get install -yq --no-install-recommends xvfb libx11-6 libx11-xcb1 libxcursor1 libxi6 libxkbcommon0 libxkbcommon-x11-0 fontconfig fonts-dejavu-core ;;
    esac > installed.txt 2>&1 || { tail -n 20 installed.txt; stop "Xvfb isn't to be had"; }
}

case "$what" in
    convert) for p in "$@"; do convert "$p"; done ;;
    window)
        install_what_a_desktop_has
        Xvfb :77 -screen 0 1280x800x24 -nolisten tcp > xvfb.txt 2>&1 &
        n=0
        until [ -S /tmp/.X11-unix/X77 ]; do n=$((n + 1)); [ $n -lt 50 ] || stop "Xvfb: $(cat xvfb.txt)"; sleep 0.2; done
        for p in "$@"; do window "$p"; done ;;
    *) stop "convert or window" ;;
esac
