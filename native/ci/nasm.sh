#!/bin/bash
# NASM for the jobs of native.yml on x86-64 Linux and Macs: ~/nasm/nasm, from its own source by hash unless the cache has
# brought it, on the PATH of the steps that follow. NASM and NASM_SHA256 are the workflow's.
# (Each job that builds the libraries calls this. What only another job of the same run keeps isn't there yet.)
set -euo pipefail

if [ ! -x ~/nasm/nasm ]; then
    mkdir -p ~/nasm/src && cd ~/nasm/src
    curl -fsSL --retry 3 -o ../nasm.tar.xz "https://www.nasm.us/pub/nasm/releasebuilds/$NASM/nasm-$NASM.tar.xz" ||
        curl -fsSL --retry 3 -o ../nasm.tar.xz "https://ftp.osuosl.org/pub/blfs/conglomeration/nasm/nasm-$NASM.tar.xz" # (the same file: its hash is checked)
    echo "$NASM_SHA256  ../nasm.tar.xz" | $(command -v sha256sum || echo shasum -a 256) -c -
    tar -xf ../nasm.tar.xz --strip-components=1
    ./configure > /dev/null
    make -j4 nasm > /dev/null
    cp nasm ..
    cd ..
    rm -rf src nasm.tar.xz
fi
~/nasm/nasm -v
echo ~/nasm >> "$GITHUB_PATH"
# For libjpeg-turbo, as build_deps.py does for the others.
if [ "$RUNNER_OS" = macOS ]; then echo "NASMENV=!--before!build_version macos,11,0" >> "$GITHUB_ENV"; fi
