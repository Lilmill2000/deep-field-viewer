"""Builds the C and C++ libraries the native engine links (docs/PHASE5_DESIGN.md 3.3).

Run by `native\\build_app.ps1 -Deps`, which finds the tools and this Python:

    python -I native\\third_party\\build_deps.py --tools C:\\...\\dev-tools --perl C:\\...\\perl.exe
        [--jobs 12] [--only libwebp ...] [--keep] [--check]

What it does, all offline:

1. Reads `sources.toml` and checks the archive of every source to be linked
   or used as a build tool against its SHA-256. One that is missing or
   differs stops the run, before anything is unpacked, naming its URL.
   "read" sources (references) are never looked at.
2. Builds each library with its own build system from a fresh copy of its
   archive into `out\\<name>-<version>\\` (static libraries in `lib\\`, the
   public headers in `include\\` for whoever writes the bindings, licences,
   `build.log`, and `built.txt`, which `dfv_engine\\build.rs` reads).
   A library already built from the same source, options, shims and tools
   is left alone. `--check` only says what would be built (exit 1 if any).

Every library is built for plain x86-64 (`-march=x86-64`, never
`-march=native`); each picks its faster code at run time.

`-Wa,-muse-unaligned-vector-move` is not optional. On Windows GCC keeps the
stack aligned to 16 bytes only, but still writes a 32- or 64-byte vector it
passes by value with an aligned move (GCC bug 54412, still in 16.2: P5-3a's
probe crashed in 3 of 4 stack positions). The assembler option turns those
moves into unaligned ones, which cost the same on aligned data. The
hand-written NASM code aligns its own stack and is not touched. After each
build the compiled objects are searched for aligned wide moves; one found
stops the build.
"""
import argparse
import dataclasses
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tarfile
import time
import tomllib
from pathlib import Path

HERE = Path(__file__).resolve().parent
SRC = HERE / "src"
OUT = HERE / "out"
SHIM = HERE / "shim"

# Raise when a change to this script's steps (not to a recipe's own options,
# which are hashed) must rebuild everything.
STEPS = 2

C_FLAGS = ["-march=x86-64", "-mtune=generic", "-Wa,-muse-unaligned-vector-move"]


@dataclasses.dataclass
class Shim:
    """One small C or C++ file of `shim\\`, compiled with a library's own headers into a library of its own."""
    lib: str                  # dfv_xxx: out/.../lib/libdfv_xxx.a
    file: str                 # in shim\
    include: tuple = ()       # folders, relative to the source "s/..." or the build tree "b/..."
    flags: tuple = ()


@dataclasses.dataclass
class Recipe:
    name: str                       # its [[source]] in sources.toml ("" for the probe, which has none)
    system: str                     # "cmake", "meson" or "" (shims only)
    options: tuple = ()             # the build system's options
    targets: tuple = ()             # CMake targets to build
    libs: dict = dataclasses.field(default_factory=dict)   # library in the build tree -> the name it is linked by
    headers: dict = dataclasses.field(default_factory=dict)  # folder or file -> place under include\
    licences: tuple = ()            # files kept beside the libraries
    own_licence: tuple = ()         # source files from elsewhere: the licence they open with is kept too
    holders: tuple = ()             # where every source file has its own licence text: the copyright lines in these are kept
    submodules: dict = dataclasses.field(default_factory=dict)  # another source -> its folder in this one
    tools: tuple = ()               # "tool" sources needed
    shims: tuple = ()


# The names the libraries are linked by all start with dfv_: WinLibs has a
# libwebp.a, a liblzma.a and brotli's libraries of its own, which must never
# be taken by mistake.
RECIPES = [
    # AV1 decoder (AVIF, 4.3), 8- and 16-bit, its assembly by NASM. "logging"
    # off: its messages would go to stderr.
    Recipe(
        "dav1d", "meson",
        options=("--buildtype=release", "--default-library=static", "--wrap-mode=nodownload",
                 "-Dbitdepths=8,16", "-Denable_asm=true", "-Denable_tools=false", "-Denable_examples=false",
                 "-Denable_tests=false", "-Denable_docs=false", "-Dlogging=false", "-Dxxhash_muxer=disabled"),
        libs={"src/libdav1d.a": "dfv_dav1d"},
        headers={"s/include/dav1d": "dav1d"},
        licences=("COPYING",),
        own_licence=("src/ext/x86/x86inc.asm",),
        holders=("src/*.[ch]", "src/x86/*", "src/win32/*", "include/*/*.h"),
        tools=("meson",),
        shims=(Shim("dfv_probe_dav1d", "probe_dav1d.c",
                    include=("b", "s", "s/include/dav1d", "s/include", "b/include/dav1d", "b/include"),
                    flags=("-std=c99",)),),
    ),
    # JPEG XL decoder and encoder (4.4, 5.3) with highway, brotli and skcms
    # in the places of its submodules. The options are section 9's, checked
    # against 0.13.0's CMakeLists.txt; it has no JPEGXL_ENABLE_JPEGLI any more
    # (jpegli left the project). It looks for libpng even with its tools off.
    # FJXL_ENABLE_AVX2=0: its fast lossless writer (effort 1 only) has an AVX2
    # copy that it picks by a cpuid of its own, not through highway, so the
    # hold of 3.4 would not reach it (and the copy is 0.2 MB of the exe).
    # Upstream leaves out the AVX-512 copy in the same way.
    Recipe(
        "libjxl", "cmake",
        options=("-DCMAKE_CXX_FLAGS_RELEASE=-O3 -DNDEBUG -DFJXL_ENABLE_AVX2=0",
                 "-DBUILD_TESTING=OFF", "-DBUILD_SHARED_LIBS=OFF", "-DJPEGXL_ENABLE_TOOLS=OFF",
                 "-DJPEGXL_ENABLE_SJPEG=OFF", "-DJPEGXL_ENABLE_BENCHMARK=OFF", "-DJPEGXL_ENABLE_EXAMPLES=OFF",
                 "-DJPEGXL_ENABLE_MANPAGES=OFF", "-DJPEGXL_ENABLE_DOXYGEN=OFF", "-DJPEGXL_ENABLE_OPENEXR=OFF",
                 "-DJPEGXL_ENABLE_PLUGINS=OFF", "-DJPEGXL_ENABLE_JNI=OFF", "-DJPEGXL_ENABLE_DEVTOOLS=OFF",
                 "-DJPEGXL_ENABLE_VIEWERS=OFF", "-DJPEGXL_ENABLE_FUZZERS=OFF", "-DJPEGXL_ENABLE_TCMALLOC=OFF",
                 "-DJPEGXL_ENABLE_SKCMS=ON", "-DJPEGXL_BUNDLE_LIBPNG=OFF", "-DJPEGXL_FORCE_SYSTEM_BROTLI=OFF",
                 "-DJPEGXL_FORCE_SYSTEM_HWY=OFF", "-DCMAKE_DISABLE_FIND_PACKAGE_PNG=ON"),
        targets=("jxl", "jxl_cms", "hwy", "brotlidec", "brotlienc", "brotlicommon"),
        libs={"lib/libjxl.a": "dfv_jxl", "lib/libjxl_cms.a": "dfv_jxl_cms", "third_party/highway/libhwy.a": "dfv_hwy",
              "third_party/brotli/libbrotlidec.a": "dfv_brotlidec", "third_party/brotli/libbrotlienc.a": "dfv_brotlienc",
              "third_party/brotli/libbrotlicommon.a": "dfv_brotlicommon"},
        headers={"b/lib/include/jxl": "jxl"},
        licences=("LICENSE", "PATENTS", "third_party/highway/LICENSE", "third_party/highway/LICENSE-BSD3",
                  "third_party/brotli/LICENSE", "third_party/skcms/LICENSE"),
        submodules={"highway": "third_party/highway", "brotli": "third_party/brotli", "skcms": "third_party/skcms"},
        shims=(Shim("dfv_jxl_shim", "jxl_shim.cc", include=("b/lib/include",), flags=("-std=c++17", "-DJXL_STATIC_DEFINE")),
               Shim("dfv_hwy_shim", "hwy_shim.cc", include=("s/third_party/highway",), flags=("-std=c++17",)),
               Shim("dfv_probe_jxl", "probe_jxl.cc", include=("s/third_party/highway", "b/lib/include"),
                    flags=("-std=c++17", "-DJXL_STATIC_DEFINE",
                           # as libjxl's own CMakeLists sets it for its files
                           "-DHWY_DISABLED_TARGETS=(HWY_AVX3|HWY_AVX3_SPR|HWY_AVX3_ZEN4|HWY_SSSE3)"))),
    ),
    # WebP encoder (5.1). The archive's one library holds the decoder too;
    # the linker takes only the objects that are used. The container's extra
    # chunks are DFV's own to write, so no libwebpmux.
    Recipe(
        "libwebp", "cmake",
        options=("-DBUILD_SHARED_LIBS=OFF", "-DWEBP_ENABLE_SIMD=ON", "-DWEBP_USE_THREAD=ON",
                 "-DWEBP_BUILD_ANIM_UTILS=OFF", "-DWEBP_BUILD_CWEBP=OFF", "-DWEBP_BUILD_DWEBP=OFF",
                 "-DWEBP_BUILD_GIF2WEBP=OFF", "-DWEBP_BUILD_IMG2WEBP=OFF", "-DWEBP_BUILD_VWEBP=OFF",
                 "-DWEBP_BUILD_WEBPINFO=OFF", "-DWEBP_BUILD_LIBWEBPMUX=OFF", "-DWEBP_BUILD_WEBPMUX=OFF",
                 "-DWEBP_BUILD_EXTRAS=OFF"),
        targets=("webp", "sharpyuv"),
        libs={"libwebp.a": "dfv_webp", "libsharpyuv.a": "dfv_sharpyuv"},
        headers={"s/src/webp": "webp"},
        licences=("COPYING", "PATENTS"),
    ),
    # AV1 encoder (AVIF export, 5.2). ENABLE_NASM: else it looks for yasm
    # first, and WinLibs has one. Without git its version comes from its
    # CHANGELOG, not from a repository around it. -O2, not CMake's -O3: that
    # makes 9.2 MB of the exe, mostly plain C that no x86-64 CPU runs, against
    # 5.5, for 4 to 5 % of its speed (P5-3a; -Os: 4.3 MB, but 30 to 40 %).
    Recipe(
        "libaom", "cmake",
        options=("-DCMAKE_C_FLAGS_RELEASE=-O2 -DNDEBUG", "-DBUILD_SHARED_LIBS=0", "-DCONFIG_AV1_ENCODER=1", "-DCONFIG_AV1_DECODER=0",
                 "-DENABLE_NASM=1", "-DENABLE_APPS=0", "-DENABLE_DOCS=0", "-DENABLE_EXAMPLES=0", "-DENABLE_TESTS=0",
                 "-DENABLE_TESTDATA=0", "-DENABLE_TOOLS=0", "-DCONFIG_WEBM_IO=0", "-DCONFIG_LIBYUV=0",
                 "-DCONFIG_RUNTIME_CPU_DETECT=1", "-DGIT_EXECUTABLE=no-git", "-DPERL_EXECUTABLE=@PERL@"),
        targets=("aom",),
        libs={"libaom.a": "dfv_aom"},
        headers={"s/aom": "aom"},
        licences=("LICENSE", "PATENTS", "third_party/fastfeat/LICENSE", "third_party/vector/LICENSE",
                  "third_party/x86inc/LICENSE"),
        shims=(Shim("dfv_probe_aom", "probe_aom.c", include=("b", "s"), flags=("-std=c11",)),),
    ),
    # JPEG 2000 (4.9, 5.5): the library only.
    Recipe(
        "openjpeg", "cmake",
        options=("-DBUILD_SHARED_LIBS=OFF", "-DBUILD_STATIC_LIBS=ON", "-DBUILD_CODEC=OFF", "-DBUILD_TESTING=OFF",
                 "-DBUILD_DOC=OFF", "-DBUILD_JPIP=OFF", "-DOPJ_USE_THREAD=ON"),
        targets=("openjp2",),
        libs={"bin/libopenjp2.a": "dfv_openjp2"},
        headers={"s/src/lib/openjp2/openjpeg.h": "openjpeg.h", "b/src/lib/openjp2/opj_config.h": "opj_config.h"},
        licences=("LICENSE",),
        own_licence=("src/lib/openjp2/ht_dec.c",),
        holders=("src/lib/openjp2/*.[ch]",),
        shims=(Shim("dfv_probe_openjp2", "probe_openjp2.c", include=("s/src/lib/openjp2", "b/src/lib/openjp2"),
                    flags=("-std=c11", "-DOPJ_STATIC")),),
    ),
    # liblzma's decoders (LZMA in TIFF, 4.8). No threads: a strip is one
    # stream.
    Recipe(
        "xz", "cmake",
        options=("-DBUILD_SHARED_LIBS=OFF", "-DBUILD_TESTING=OFF", "-DXZ_ENCODERS=", "-DXZ_THREADS=no", "-DXZ_NLS=OFF",
                 "-DXZ_DOC=OFF", "-DXZ_MICROLZMA_ENCODER=OFF", "-DXZ_MICROLZMA_DECODER=OFF", "-DXZ_LZIP_DECODER=OFF",
                 "-DXZ_TOOL_XZ=OFF", "-DXZ_TOOL_XZDEC=OFF", "-DXZ_TOOL_LZMADEC=OFF", "-DXZ_TOOL_LZMAINFO=OFF",
                 "-DXZ_TOOL_SCRIPTS=OFF"),
        targets=("liblzma",),
        libs={"liblzma.a": "dfv_lzma"},
        headers={"s/src/liblzma/api/lzma.h": "lzma.h", "s/src/liblzma/api/lzma": "lzma"},
        licences=("COPYING", "COPYING.0BSD"),
    ),
    # The C++ probe of 3.3: exceptions across threads, and vectors by value.
    Recipe("", "", shims=(Shim("dfv_probe_cxx", "probe_cxx.cc", flags=("-std=c++17",)),)),
]


class Stop(Exception):
    """Told to the user as it is, without a traceback."""


def sha256(path):
    with open(path, "rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def load_sources(path=HERE / "sources.toml"):
    with open(path, "rb") as f:
        return tomllib.load(f)["source"]


def check_archives(sources, src=SRC):
    """Every "link" and "tool" archive, by name -> (its table, its path); stops at the first that is missing or not the one approved."""
    found = {}
    for s in sources:
        if s["use"] not in ("link", "tool"):
            continue
        path = src / s["dir"] / s["file"]
        what = f'{s["name"]} {s["version"]}'
        if not path.is_file():
            raise Stop(f'{what}: the source archive {path} is missing. It comes from {s["url"]} (SHA-256 {s["sha256"]}).')
        got = sha256(path)
        if got != s["sha256"]:
            raise Stop(f'{what}: {path} is not the approved source: its SHA-256 is {got}, not {s["sha256"]}. '
                       f'Nothing was built. The approved one comes from {s["url"]}.')
        found[s["name"]] = (s, path)
    return found


def unpack(archive, to, only=None):
    """The archive's one top folder becomes `to` (which must not exist yet). `only` picks paths inside it."""
    to.mkdir(parents=True)
    with tarfile.open(archive) as t:
        for m in t:
            top, _, rest = m.name.partition("/")
            if not rest or (only and not only(rest)):
                continue
            if m.issym() or m.islnk():
                continue  # libjxl's 12 links are benchmark scripts; no source needs one
            m.name = rest
            t.extract(m, to, filter="data")


def opening_comment(path):
    """The comment a source file opens with, without the comment marks."""
    lines = []
    for line in path.read_text(encoding="utf-8").splitlines():
        if not re.match(r"\s*(//|/\*|\*|;)", line):
            break
        lines.append(re.sub(r"^\s*[/*;]+ ?|\s*\*+/?$", "", line))
    return "\n".join(lines).strip() + "\n"


def copyright_lines(folder, globs):
    """Every different copyright line of the files, sorted."""
    line = re.compile(r"^[\s/*;]*(Copyright (?:\([cC]\)|\u00a9).*?)[\s*/]*$", re.M)
    found = {" ".join(m.split()) for g in globs for p in folder.glob(g) if p.is_file() for m in line.findall(p.read_text(encoding="utf-8"))}
    return "\n".join(sorted(found)) + "\n"


def kept_licences(r):
    """The files in a built library's `licences` -> where each comes from (`HOLDERS` from several)."""
    kept = {name.replace("/", "-"): name for name in (*r.licences, *r.own_licence)}
    return {**kept, "HOLDERS": None} if r.holders else kept


def move(src, dest):
    """Rename a finished folder. The virus scanner may still be reading the new files in it, which Windows answers with
    "access denied" for a moment."""
    for wait in [0.25] * 40 + [None]:
        try:
            return os.replace(src, dest)
        except PermissionError as e:
            if wait is None:
                raise Stop(f"{src} could not be moved to {dest}: {e}") from e
            time.sleep(wait)


def tool_versions(tools):
    """What the tools say they are: part of each library's key."""
    out = {}
    for name, args in {"gcc": ["--version"], "g++": ["--version"], "as": ["--version"], "nasm": ["-v"], "cmake": ["--version"],
                       "ninja": ["--version"]}.items():
        out[name] = subprocess.run([str(tools[name]), *args], capture_output=True, text=True, check=True).stdout.splitlines()[0]
    return out


class Builder:
    def __init__(self, tools_dir, perl, jobs, keep):
        d = Path(tools_dir)
        gcc_bin = d / "mingw64" / "bin"
        nasm_dir = next(iter(sorted(d.glob("nasm-*"))), gcc_bin)
        self.tools = {"gcc": gcc_bin / "gcc.exe", "g++": gcc_bin / "g++.exe", "as": gcc_bin / "as.exe", "ar": gcc_bin / "ar.exe",
                      "ranlib": gcc_bin / "ranlib.exe", "objdump": gcc_bin / "objdump.exe", "ninja": gcc_bin / "ninja.exe",
                      "cmake": d / "cmake" / "bin" / "cmake.exe", "nasm": nasm_dir / "nasm.exe", "perl": Path(perl)}
        for name, path in self.tools.items():
            if not path.is_file():
                raise Stop(f"The build tool {name} is missing: {path} (PHASE5_DESIGN 0.2).")
        self.jobs, self.keep = jobs, keep
        # Only the build tools and Windows itself on PATH, and none of the
        # variables that change what a compiler or CMake does.
        system = os.environ.get("SystemRoot", r"C:\Windows")
        dirs = [self.tools["cmake"].parent, self.tools["nasm"].parent, gcc_bin, Path(system) / "System32", Path(system)]
        drop = re.compile(r"^(C|CXX|CPP|LD|AS|ASM_\w+)$|^\w*FLAGS$|^CMAKE_|^PKG_CONFIG|^(CPATH|C_INCLUDE_PATH|CPLUS_INCLUDE_PATH|"
                          r"LIBRARY_PATH|CC|MESON\w*|NINJA\w*|PERL\w*|PYTHON\w*|GIT_\w+)$", re.I)
        self.env = {k: v for k, v in os.environ.items() if not drop.match(k)}
        self.env["PATH"] = os.pathsep.join(str(p) for p in dirs)
        self.env["GIT_CEILING_DIRECTORIES"] = str(HERE)
        # The same source gives the same library, byte for byte: NASM writes
        # the time into its objects unless told not to (GCC and ar do not).
        self.env["SOURCE_DATE_EPOCH"] = "0"
        self.env["NASMENV"] = "--reproducible"
        self.versions = tool_versions(self.tools)

    def run(self, log, args, cwd):
        args = [str(a) for a in args]
        with open(log, "a", encoding="utf-8", errors="replace") as f:
            f.write("\n> " + subprocess.list2cmdline(args) + "\n")
            f.flush()
            code = subprocess.run(args, cwd=cwd, env=self.env, stdout=f, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL).returncode
        if code:
            tail = Path(log).read_text(encoding="utf-8", errors="replace").splitlines()[-40:]
            raise Stop(f"{Path(args[0]).name} failed with exit code {code}. The end of {log}:\n" + "\n".join(tail))

    def key(self, r, archives):
        """What a library is built from; built again when any of it changes."""
        used = [n for n in (r.name, *r.submodules, *r.tools) if n]
        what = {"steps": STEPS, "recipe": dataclasses.asdict(r), "flags": C_FLAGS, "tools": self.versions,
                "sources": {n: archives[n][0]["sha256"] for n in used},
                # Git may have checked them out with either line end.
                "shims": {s.file: hashlib.sha256((SHIM / s.file).read_bytes().replace(b"\r\n", b"\n")).hexdigest() for s in r.shims}}
        return hashlib.sha256(json.dumps(what, sort_keys=True).encode()).hexdigest()

    def flags(self, work):
        # The build folder's path (the user's name in it) must not end up in
        # the exe through __FILE__.
        return [*C_FLAGS, f"-ffile-prefix-map={work.as_posix()}=."]

    def build(self, r, archives, dest, key):
        name = r.name or "probe"
        work = OUT / "build" / name
        shutil.rmtree(work, ignore_errors=True)
        s, b, new = work / "s", work / "b", work / "out"
        (new / "lib").mkdir(parents=True)
        log = work / "build.log"
        log.write_text(f"{dest.name}\n", encoding="utf-8")
        if r.name:
            unpack(archives[r.name][1], s)
        for sub, place in r.submodules.items():
            shutil.rmtree(s / place, ignore_errors=True)
            unpack(archives[sub][1], s / place)
        flags = self.flags(work)
        if r.system == "cmake":
            # In quotes: the path may hold a space.
            text = " ".join(f'"{f}"' if " " in f else f for f in flags)
            self.run(log, [self.tools["cmake"], "-S", s, "-B", b, "-G", "Ninja", "-DCMAKE_BUILD_TYPE=Release",
                           f"-DCMAKE_MAKE_PROGRAM={self.tools['ninja'].as_posix()}",
                           f"-DCMAKE_C_COMPILER={self.tools['gcc'].as_posix()}",
                           f"-DCMAKE_CXX_COMPILER={self.tools['g++'].as_posix()}",
                           f"-DCMAKE_ASM_NASM_COMPILER={self.tools['nasm'].as_posix()}",
                           f"-DCMAKE_C_FLAGS={text}", f"-DCMAKE_CXX_FLAGS={text}",
                           *(o.replace("@PERL@", self.tools["perl"].as_posix()) for o in r.options)], work)
            self.run(log, [self.tools["ninja"], "-C", b, "-j", self.jobs, *r.targets], work)
        elif r.system == "meson":
            meson = work / "meson"
            unpack(archives["meson"][1], meson, only=lambda p: p == "meson.py" or p.startswith("mesonbuild/"))
            native = work / "tools.ini"
            quoted = {n: "'" + self.tools[n].as_posix() + "'" for n in ("gcc", "ar", "nasm", "ninja")}
            args = ", ".join("'" + f + "'" for f in flags)
            native.write_text("[binaries]\n" f"c = {quoted['gcc']}\nar = {quoted['ar']}\nnasm = {quoted['nasm']}\nninja = {quoted['ninja']}\n"
                              f"[built-in options]\nc_args = [{args}]\n", encoding="utf-8")
            self.env["NINJA"] = str(self.tools["ninja"])
            # The library's own build tool runs from its folder (not -I).
            self.run(log, [sys.executable, meson / "meson.py", "setup", b, s, "--native-file", native, *r.options], work)
            self.run(log, [self.tools["ninja"], "-C", b, "-j", self.jobs], work)
        for built, lib in r.libs.items():
            shutil.copyfile(b / built, new / "lib" / f"lib{lib}.a")
        for shim in r.shims:
            obj = work / (Path(shim.file).stem + ".obj")
            cc = self.tools["g++" if shim.file.endswith(".cc") else "gcc"]
            inc = [f"-I{ {'s': s, 'b': b}[i.partition('/')[0]] / i.partition('/')[2] }" for i in shim.include]
            self.run(log, [cc, "-O2", "-DNDEBUG", "-Wall", *flags, f"-ffile-prefix-map={SHIM.as_posix()}=shim", *shim.flags, *inc,
                           "-c", SHIM / shim.file, "-o", obj], work)
            self.run(log, [self.tools["ar"], "rcsD", new / "lib" / f"lib{shim.lib}.a", obj], work)
        self.check_moves(log, sorted((new / "lib").glob("*.a")))
        for place, name_in in r.headers.items():
            root, _, rest = place.partition("/")
            path, to = {"s": s, "b": b}[root] / rest, new / "include" / name_in
            to.parent.mkdir(parents=True, exist_ok=True)
            if path.is_dir():
                shutil.copytree(path, to, ignore=lambda d, names: [n for n in names if not n.endswith(".h") and not (Path(d) / n).is_dir()])
            else:
                shutil.copyfile(path, to)
        for kept, place in kept_licences(r).items():
            to = new / "licences" / kept
            to.parent.mkdir(exist_ok=True)
            if place in r.licences:
                shutil.copyfile(s / place, to)
            else:
                to.write_text(opening_comment(s / place) if place else copyright_lines(s, r.holders), encoding="utf-8", newline="\n")
        lines = [f"key {key}"]
        lines += [f'source {n} {archives[n][0]["sha256"]}' for n in (r.name, *r.submodules, *r.tools) if n]
        lines += [f"lib {p.name} {sha256(p)}" for p in sorted((new / "lib").glob("*.a"))]
        (new / "built.txt").write_text("\n".join(lines) + "\n", encoding="utf-8")
        shutil.copyfile(log, new / "build.log")
        shutil.rmtree(dest, ignore_errors=True)
        move(new, dest)
        if not self.keep:
            shutil.rmtree(work, ignore_errors=True)

    def check_moves(self, log, libs):
        """No aligned 256- or 512-bit move to or from memory in a compiled object (GCC bug 54412, see the top). NASM's
        own objects are not compiled ones and align their stack themselves."""
        move = re.compile(r"\tvmov(dqa|dqa32|dqa64|aps|apd)\s+.*%[yz]mm")
        shims = {Path(s.file).stem + ".obj" for r in RECIPES for s in r.shims}
        for lib in libs:
            text = subprocess.run([str(self.tools["objdump"]), "-d", "--no-show-raw-insn", str(lib)], capture_output=True,
                                  text=True, errors="replace", check=True).stdout
            member, bad, compiled, wide, ours = "", {}, 0, 0, False
            for line in text.splitlines():
                if line.endswith("file format pe-x86-64"):
                    member = line.split(":")[0]
                    ours = bool(re.search(r"\.(c|cc|cpp)\.obj$", member)) or member in shims
                    compiled += ours
                elif ours and ("%ymm" in line or "%zmm" in line):
                    wide += 1
                    if "(" in line and move.search(line):
                        bad[member] = bad.get(member, 0) + 1
            with open(log, "a", encoding="utf-8") as f:
                f.write(f"\n{lib.name}: {compiled} compiled objects, {wide} instructions on 256- or 512-bit registers, "
                        f"{sum(bad.values())} aligned moves to or from memory\n")
            if bad:
                raise Stop(f"{lib.name} holds aligned 256- or 512-bit moves that crash on Windows (GCC bug 54412): {bad}")


def up_to_date(dest, key):
    """Built from this very key, and the libraries are still the ones built then."""
    try:
        lines = (dest / "built.txt").read_text(encoding="utf-8").splitlines()
    except OSError:
        return False
    if lines[:1] != [f"key {key}"]:
        return False
    libs = [line.split() for line in lines if line.startswith("lib ")]
    return bool(libs) and all((dest / "lib" / n).is_file() and sha256(dest / "lib" / n) == h for _, n, h in libs)


def main(argv=None):
    p = argparse.ArgumentParser(description="Builds the C and C++ libraries of the native engine.")
    p.add_argument("--tools", required=True)
    p.add_argument("--perl", required=True)
    p.add_argument("--jobs", type=int, default=min(12, os.cpu_count() or 1))
    p.add_argument("--only", nargs="*", metavar="NAME", help="these libraries only (dav1d, libjxl, ..., probe)")
    p.add_argument("--keep", action="store_true", help="keep the build folders (out\\build)")
    p.add_argument("--check", action="store_true", help="build nothing; exit 1 if something is not up to date")
    a = p.parse_args(argv)
    names = [r.name or "probe" for r in RECIPES]
    for n in a.only or ():
        if n not in names:
            raise Stop(f"No library is named {n}: {', '.join(names)}.")
    archives = check_archives(load_sources())
    b = Builder(a.tools, a.perl, a.jobs, a.keep)
    stale = 0
    for r in RECIPES:
        name = r.name or "probe"
        if a.only and name not in a.only:
            continue
        dest = OUT / (f'{name}-{archives[name][0]["version"]}' if r.name else name)
        key = b.key(r, archives)
        if up_to_date(dest, key):
            print(f"{dest.name}: already built", flush=True)
            continue
        if a.check:
            print(f"{dest.name}: to be built", flush=True)
            stale += 1
            continue
        t = time.perf_counter()
        b.build(r, archives, dest, key)
        size = sum(f.stat().st_size for f in (dest / "lib").glob("*.a"))
        print(f"{dest.name}: built in {time.perf_counter() - t:.0f} s ({size / 1e6:.1f} MB of static libraries)", flush=True)
    if not a.keep:
        try:
            (OUT / "build").rmdir()  # only when empty
        except OSError:
            pass
    return 1 if stale else 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except Stop as e:
        print(f"build_deps: {e}", file=sys.stderr)
        sys.exit(2)
