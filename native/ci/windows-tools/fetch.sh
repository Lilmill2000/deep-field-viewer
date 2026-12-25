#!/bin/bash
# The tools of action.yml into ~/dev-tools, each checked before it is used.
set -euo pipefail
mkdir -p ~/dev-tools ~/fetched
cd ~/fetched

get() { # file, address, SHA-256
  curl -fsSL --proto =https --retry 3 -o "$1" "$2"
  echo "$3  $1" | sha256sum -c -
}
get gcc.7z "https://github.com/brechtsanders/winlibs_mingw/releases/download/16.2.0posix-23.1.3-14.0.0-msvcrt-r3/winlibs-x86_64-posix-seh-gcc-16.2.0-mingw-w64msvcrt-14.0.0-r3.7z" \
  e74df1e528fe6506646edb1c1b06de3e9a78fbb79b45dad6e284161bba4138fb
get cmake.zip "https://github.com/Kitware/CMake/releases/download/v4.5.1/cmake-4.5.1-windows-x86_64.zip" \
  bfe6eadb245dc8213e0d3feea316b520cb2aae92f5667ffd76059ba6b05c430c

# Without Fortran, Objective-C, link-time optimization, manuals and Python:
# half a gigabyte that would be kept for nothing.
7z x -y -bd gcc.7z -o"$(cygpath -w ~/dev-tools)" '-x!mingw64/share' '-x!mingw64/lib/python*' '-x!mingw64/include/python*' \
  '-xr!f951.exe' '-xr!cc1obj*.exe' '-xr!lto1.exe' '-xr!lto-dump.exe' '-xr!doxygen.exe' '-xr!cppcheck.exe' '-xr!clang*' > /dev/null
7z x -y -bd cmake.zip -o"$(cygpath -w ~/dev-tools)" '-x!cmake-*/doc' '-x!cmake-*/man' > /dev/null
mv ~/dev-tools/cmake-4.5.1-windows-x86_64 ~/dev-tools/cmake

# (By the program's own hash: that is what was approved.)
curl -fsSL --proto =https --retry 3 -o nasm.zip "https://www.nasm.us/pub/nasm/releasebuilds/3.02/win64/nasm-3.02-win64.zip"
7z x -y -bd nasm.zip -o"$(cygpath -w ~/dev-tools)" > /dev/null
echo "04ec2385879f7e1c45dbe76c4020970555de48eeb97c23f59620ede061328f51 *$HOME/dev-tools/nasm-3.02/nasm.exe" | sha256sum -c -
cd ~ && rm -rf ~/fetched
~/dev-tools/mingw64/bin/gcc.exe --version | head -1
~/dev-tools/cmake/bin/cmake.exe --version | head -1
~/dev-tools/nasm-3.02/nasm.exe -v
du -sm ~/dev-tools/*
