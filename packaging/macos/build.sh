#!/usr/bin/env bash
# Builds the macOS download into build/release (P6-R4, docs/PHASE6_DESIGN.md 7.4):
#   DeepFieldViewer-<version>-macOS.dmg    one app for Intel Macs and Apple Silicon, macOS 11 or later
#
#     packaging/macos/build.sh half                    the program for this kind of Mac, into native/target/package/release
#     packaging/macos/build.sh package ARM64 X86_64    the .dmg from both, looked through
#
# native/third_party/build_deps.py builds for the Mac it runs on, so each half is built on its own kind of Mac
# (package-macos.yml has the steps); `package` runs on any. `half` needs that script's libraries, and Rust in the
# version whose licences are shipped. Both need Xcode's command line tools and Python 3.11 or later.
#
# The signature: Apple's, when DFV_SIGN_IDENTITY names a "Developer ID Application" certificate in the keychain;
# else ad hoc, which Apple Silicon asks for at least, and macOS then wants "Open Anyway" at the first start.
# Notarised as well when DFV_NOTARY_KEY (the .p8 file of an App Store Connect key), DFV_NOTARY_KEY_ID and
# DFV_NOTARY_ISSUER are there. (Bash as old as macOS' own, 3.2, runs this.)
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."
export MACOSX_DEPLOYMENT_TARGET=11.0
APP="Deep Field Viewer"
ID=io.github.lilmill2000.deep-field-viewer
stop() { echo "$*" >&2; exit 1; }
[ "$(uname -s)" = Darwin ] || stop "This needs a Mac"

half() {
    local rust
    rust="$(python3 packaging/unix.py rust macos)"
    [ "$(rustc -V | cut -d' ' -f2)" = "$rust" ] ||
        stop "The licences shipped are those of Rust $rust, and this is $(rustc -V): set RUSTUP_TOOLCHAIN, or make them again (native/third_party/notices.py)"
    # NASM writes no oldest macOS into its objects unless told to: libjpeg-turbo's, as build_deps.py does for the others.
    export NASMENV="!--before!build_version macos,11,0"
    # Panics name their source files: by these names, not by where they lie here. (Of two that fit, the later one counts.)
    CARGO_ENCODED_RUSTFLAGS="$(printf '%s\x1f%s\x1f%s' "--remap-path-prefix=$HOME=home" \
        "--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}/registry/src=crates" "--remap-path-prefix=$PWD=dfv")"
    export CARGO_ENCODED_RUSTFLAGS
    (cd native && cargo build -p dfv_app --bin dfv_app --release --locked --target-dir target/package)
    python3 packaging/filetypes.py --check --app native/target/package/release/dfv_app
    python3 native/ci/needs.py native/target/package/release/dfv_app --macos 11.0
}

notarised() {
    [ -n "${DFV_NOTARY_KEY:-}" ] || return 0
    [ -n "${DFV_SIGN_IDENTITY:-}" ] || stop "Apple notarises only what a Developer ID has signed: DFV_SIGN_IDENTITY is missing"
    # (submit --wait ends with 0 when Apple refuses, too: its answer is read.)
    xcrun notarytool submit "$1" --key "$DFV_NOTARY_KEY" --key-id "$DFV_NOTARY_KEY_ID" --issuer "$DFV_NOTARY_ISSUER" \
        --wait --timeout 30m --output-format json | tee build/notary.json
    python3 -c 'import json, sys; sys.exit(json.load(open("build/notary.json"))["status"] != "Accepted")' || stop "Apple refused it"
    xcrun stapler staple "$2"
}

package() {
    local arm="$1" intel="$2" dmg epoch
    [ "$(lipo -archs "$arm")" = arm64 ] || stop "$arm is for $(lipo -archs "$arm"), not arm64"
    [ "$(lipo -archs "$intel")" = x86_64 ] || stop "$intel is for $(lipo -archs "$intel"), not x86_64"
    epoch="$(git log -1 --format=%ct 2> /dev/null || true)"
    [ -n "$epoch" ] || epoch="$(date +%s)"
    export SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-$epoch}"
    # (Nothing of an earlier build stays beside this one's.)
    rm -rf build/dmg build/universal build/release
    mkdir -p build/release
    lipo -create -output build/universal "$arm" "$intel"
    chmod 755 build/universal
    # (An Apple Silicon Mac starts nothing unsigned, and the program writes its own icon now.)
    codesign --force --sign - build/universal
    python3 packaging/filetypes.py --check --app build/universal
    python3 packaging/unix.py macos build/universal build

    dmg="build/release/$(python3 packaging/unix.py names | sed -n 's/^dmg=//p')"
    if [ -n "${DFV_SIGN_IDENTITY:-}" ]; then
        codesign --force --options runtime --timestamp --sign "$DFV_SIGN_IDENTITY" --identifier "$ID" "build/dmg/$APP.app"
        # The app has its ticket in itself: once it is copied out of the .dmg, it opens without the net.
        ditto -c -k --keepParent "build/dmg/$APP.app" build/app.zip
        notarised build/app.zip "build/dmg/$APP.app"
    else
        codesign --force --sign - --identifier "$ID" "build/dmg/$APP.app"
    fi
    # (ULMO: LZMA, which macOS reads from 10.15 on. A machine at work may keep the new disk busy for a moment.)
    local tries=0
    until hdiutil create -quiet -ov -volname "$APP" -srcfolder build/dmg -fs HFS+ -format ULMO "$dmg"; do
        tries=$((tries + 1))
        [ $tries -lt 5 ] || stop "hdiutil made no $dmg"
        sleep 5
    done
    if [ -n "${DFV_SIGN_IDENTITY:-}" ]; then
        codesign --force --timestamp --sign "$DFV_SIGN_IDENTITY" "$dmg"
        notarised "$dmg" "$dmg"
    fi
    python3 packaging/check_package.py macos "$dmg"
    (cd build/release && shasum -a 256 -- *)
}

case "${1:-}" in
    half) half ;;
    package) [ $# -eq 3 ] || stop "$0 package ARM64 X86_64"; package "$2" "$3" ;;
    *) stop "$0 half|package: see its head" ;;
esac
