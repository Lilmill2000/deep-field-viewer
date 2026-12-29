#!/bin/bash
# The C and C++ compiler and linker for Windows on Arm (P6-N3f): llvm-mingw, whose
# clang and lld run here on x86-64, into ~/dev-tools-arm/llvm-mingw, which
# DFV_LLVM_MINGW then names. Not beside the other tools: it has a cache of its own,
# so that who builds for x86-64 alone never waits for it. 14 days old on 2026-12-29.
# The hash is the one GitHub tells of the release's file. Its version stands in
# third_party/notices.toml too, whose texts are of what it links into the program.
set -euo pipefail
mkdir -p ~/dev-tools-arm ~/fetched-arm
cd ~/fetched-arm
curl -fsSL --proto =https --retry 3 -o llvm.zip \
  "https://github.com/mstorsjo/llvm-mingw/releases/download/20261215/llvm-mingw-20261215-ucrt-x86_64.zip"
echo "3a8a99a53ba23f48e8f9c41214e3170a97aeb1b0b7d9dd2eb4e2c514669a2797  llvm.zip" | sha256sum -c -
# (Without the other processors' libraries and the debugger.)
7z x -y -bd llvm.zip -o"$(cygpath -w ~/dev-tools-arm)" '-x!llvm-mingw-*/i686-w64-mingw32' '-x!llvm-mingw-*/armv7-w64-mingw32' \
  '-x!llvm-mingw-*/arm64ec-w64-mingw32' '-xr!*lldb*' '-x!llvm-mingw-*/python' > /dev/null
mv ~/dev-tools-arm/llvm-mingw-20261215-ucrt-x86_64 ~/dev-tools-arm/llvm-mingw
cd ~ && rm -rf ~/fetched-arm
~/dev-tools-arm/llvm-mingw/bin/aarch64-w64-mingw32-clang.exe --version | head -2
~/dev-tools-arm/llvm-mingw/bin/aarch64-w64-mingw32-windres.exe --version | head -1
# What the program takes in has to be there as a library to link, not only as a DLL.
ls -l ~/dev-tools-arm/llvm-mingw/aarch64-w64-mingw32/lib/{libc++,libunwind,libwinpthread}.a
# (Nothing it needs was left out above.)
cat > ~/try.cc <<'END'
#include <windows.h>
#include <arm_neon.h>
#include <stdexcept>
#include <thread>
int main() {
  try { std::thread([] {}).join(); throw std::runtime_error("x"); } catch (const std::exception&) { return vaddvq_u8(vdupq_n_u8(1)); }
}
END
~/dev-tools-arm/llvm-mingw/bin/aarch64-w64-mingw32-clang++.exe -static -O2 "$(cygpath -w ~/try.cc)" -o "$(cygpath -w ~/try.exe)"
rm ~/try.cc ~/try.exe
du -sm ~/dev-tools-arm/*
