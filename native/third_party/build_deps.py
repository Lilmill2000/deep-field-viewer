"""Builds the C and C++ libraries the native engine links (docs/PHASE5_DESIGN.md 3.3; for Linux and macOS
docs/PHASE6_DESIGN.md 7.1).

On Windows run by `native\\build_app.ps1 -Deps`, which finds the tools and this Python:

    python -I native\\third_party\\build_deps.py --tools C:\\...\\dev-tools --perl C:\\...\\perl.exe
        [--jobs 12] [--only libwebp ...] [--keep] [--check]

On Linux and macOS by hand; the tools (gcc and g++, or Xcode's clang; CMake,
Ninja, perl and, on x86-64, NASM) are those on PATH, looked for in the folder
DFV_TOOLS first:

    python3 -I native/third_party/build_deps.py [--fetch] [...]

It builds for the system it runs on; on Windows with `--target
aarch64-pc-windows-gnullvm` (`-Deps -Arm`) for Windows on Arm, whose tools run on
any 64-bit Windows. What it does, all offline (but for `--fetch`):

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
   All but x86-64 Windows' libraries stand in `out/<target>/<name>-<version>/`.

`--fetch` first downloads the archives that are missing, from the addresses in
`sources.toml` and checked like the others: for a machine that builds and
throws all away again (native.yml's). `--key` only prints a hash of all that
the libraries are built from, for that machine's cache.

Every library is built for plain x86-64 or Armv8-A (`-march=x86-64`, never
`-march=native`); each picks its faster code at run time. `TARGETS` holds what
differs between the systems.

`-Wa,-muse-unaligned-vector-move` is not optional. On Windows GCC keeps the
stack aligned to 16 bytes only, but still writes a 32- or 64-byte vector it
passes by value with an aligned move (GCC bug 54412, still in 16.2: P5-3a's
probe crashed in 3 of 4 stack positions). The assembler option turns those
moves into unaligned ones, which cost the same on aligned data. The
hand-written NASM code aligns its own stack and is not touched. After each
build the compiled objects are searched for aligned wide moves; one found
stops the build. (Linux and macOS align the stack as such a vector asks.)
"""
import argparse
import dataclasses
import hashlib
import json
import os
import platform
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
class Target:
    """What one system's build differs in; the recipes are the same for all."""
    flags: list                     # for every C and C++ file
    options: dict = dataclasses.field(default_factory=dict)  # more options, by library ("cmake": for all that CMake builds)
    cc: str = "gcc"
    cxx: str = "g++"
    nasm: bool = True               # x86's assembler
    env: dict = dataclasses.field(default_factory=dict)
    edits: dict = dataclasses.field(default_factory=dict)    # more edits of sources, by library


WINDOWS = "x86_64-pc-windows-gnu"
WINDOWS_ARM = "aarch64-pc-windows-gnullvm"
# Position independent, as a Linux program is; without -fPIC's rule that
# another library may take a function's place, which keeps GCC from inlining.
_LINUX = ["-fPIC", "-fno-semantic-interposition"]
# libjxl's CMakeLists.txt turns C++ exceptions off everywhere but on Windows.
# std::vector throws all the same when memory runs out, jxl_shim.cc catches it,
# and code built so would free nothing on the way: up to a whole picture lost
# each time (P6-S3). CMake's own rule for a C++ file, with the last word.
_UNIX = {"cmake": ("-DCMAKE_POSITION_INDEPENDENT_CODE=ON",), "libaom": ("-DCONFIG_PIC=1",),
         "libjxl": ("-DCMAKE_CXX_COMPILE_OBJECT=<CMAKE_CXX_COMPILER> <DEFINES> <INCLUDES> <FLAGS> -fexceptions -o <OBJECT> -c <SOURCE>",)}
# libaom's files ask glibc for its own functions in their first lines; mem.h comes
# before those, with glibc's headers. Without this GCC 13 warns, and 14 stops.
_GLIBC = {**_UNIX, "libaom": (*_UNIX["libaom"], "-DAOM_EXTRA_C_FLAGS=-D_GNU_SOURCE")}
# The oldest macOS the program runs on (1.1); 11 is the first on Apple's own
# processors. (cargo takes it from MACOSX_DEPLOYMENT_TARGET, as native.yml sets it.)
_MACOS = {"MACOSX_DEPLOYMENT_TARGET": "11.0", "ZERO_AR_DATE": "1"}
# No Mac has SVE outside its SME mode, so nothing would ever call that code.
_NO_SVE = {"libaom": (*_UNIX["libaom"], "-DENABLE_SVE=0", "-DENABLE_SVE2=0"),
           "libjxl": (*_UNIX["libjxl"], *(f"-DJPEGXL_ENABLE_HWY_{t}=OFF" for t in ("SVE", "SVE2", "SVE2_128")))}
# With clang on x86-64 skcms gets AVX2 and AVX-512 copies that it picks by a
# cpuid of its own, which DFV_SIM_CPU does not hold (as FJXL_ENABLE_AVX2 below);
# GCC's builds have none. Its CMake takes these answers instead of asking.
_NO_WIDE_SKCMS = {"libjxl": (*_UNIX["libjxl"], "-DCXX_MAVX2_SUPPORTED=OFF", "-DCXX_MAVX512F_SUPPORTED=OFF")}
# Built on an x86-64 machine: CMake has to be told for what, and the resource compiler (its own test asks for one).
_ARM_WINDOWS = {"cmake": ("-DCMAKE_SYSTEM_NAME=Windows", "-DCMAKE_SYSTEM_PROCESSOR=ARM64", "-DCMAKE_RC_COMPILER=@WINDRES@")}
# libaom knows I8MM only by the flag for SVE's own copy of it, so a Snapdragon, which has the one without the other,
# would go without. Windows 11 has had a flag for it since 24H2; an older one answers no to a number it doesn't know.
_PLAIN_I8MM = (("aom_ports/aarch64_cpudetect.c", """  if (IsProcessorFeaturePresent(PF_ARM_SVE_I8MM_INSTRUCTIONS_AVAILABLE)) {
    flags |= HAS_NEON_I8MM;
""", """  if (IsProcessorFeaturePresent(PF_ARM_SVE_I8MM_INSTRUCTIONS_AVAILABLE) ||
      IsProcessorFeaturePresent(66 /* PF_ARM_V82_I8MM_INSTRUCTIONS_AVAILABLE */)) {
    flags |= HAS_NEON_I8MM;
"""),)
TARGETS = {
    WINDOWS: Target(C_FLAGS),
    # By llvm-mingw's clang (GCC has no released port to it). What of these CPUs is newer than the first of them the
    # libraries ask Windows for (IsProcessorFeaturePresent); highway, in libjxl, asks on Linux and macOS alone and
    # keeps to NEON here.
    WINDOWS_ARM: Target(["-march=armv8-a"], _ARM_WINDOWS, "aarch64-w64-mingw32-clang", "aarch64-w64-mingw32-clang++",
                        nasm=False, edits={"libaom": _PLAIN_I8MM}),
    "x86_64-unknown-linux-gnu": Target(["-march=x86-64", "-mtune=generic", *_LINUX], _GLIBC),
    "aarch64-unknown-linux-gnu": Target(["-march=armv8-a", *_LINUX], _GLIBC, nasm=False),
    # clang takes a Core 2 for the oldest Mac unless told otherwise.
    # NASM writes no oldest macOS into its objects unless told to, and the linker remarks on each.
    "x86_64-apple-darwin": Target(["-march=x86-64", "-mtune=generic"], {**_UNIX, **_NO_WIDE_SKCMS}, "clang", "clang++",
                                  env={**_MACOS, "NASMENV": "!--reproducible!--before!build_version macos,11,0"}),
    # Here clang's own choice, an M1, is the oldest there is.
    "aarch64-apple-darwin": Target([], {**_UNIX, **_NO_SVE}, "clang", "clang++", nasm=False, env=_MACOS),
}


def this_target():
    """The target built for unless told otherwise: the machine's own (on Windows x86-64, whose tools Arm runs too)."""
    cpu = {"amd64": "x86_64", "arm64": "aarch64"}.get(platform.machine().lower(), platform.machine().lower())
    name = {"win32": WINDOWS, "linux": f"{cpu}-unknown-linux-gnu", "darwin": f"{cpu}-apple-darwin"}.get(sys.platform)
    if name not in TARGETS:
        raise Stop(f"The libraries are built for {', '.join(TARGETS)}, not for {sys.platform} on {cpu}.")
    return name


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
    edits: tuple = ()               # (source file, what stands in it once, what it becomes)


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
        holders=("src/*.[ch]", "src/x86/*", "src/arm/*.*", "src/arm/64/*", "src/win32/*", "include/*/*.h"),
        tools=("meson",),
        shims=(Shim("dfv_probe_dav1d", "probe_dav1d.c",
                    include=("b", "s", "s/include/dav1d", "s/include", "b/include/dav1d", "b/include"),
                    flags=("-std=c99",)),
               # A picture can be given up inside.
               Shim("dfv_dav1d_shim", "dav1d_shim.c",
                    include=("b", "s", "s/include/dav1d", "s/include", "b/include/dav1d", "b/include"),
                    flags=("-std=c99",))),
        # Two faults of its memory that 1.6.0 (22 Dec 2026) mends, as it mends them (1 Jan 2027): a row written below the
        # block where a movement points just above the picture (cb287e947e), and 16 bytes read at the end of the loop
        # filter's levels, which had room for 3 more (cc82b78aea). 1.6.0 itself has other threads than dav1d_shim.c knows.
        edits=(*((f"src/x86/{file}.asm", "    cmp             topextq, bhq\n    cmovg           topextq, r3\n",
                  "    cmp             topextq, bhq\n    cmovns          topextq, r3\n")
                 for file in ("mc_avx2", "mc_sse", "mc16_avx2", "mc16_sse")),
               ("src/decode.c", "dav1d_alloc_aligned(ALLOC_LF, 2 * level_bytes + 3, 64)",
                "dav1d_alloc_aligned(ALLOC_LF, 2 * level_bytes + 16, 64)")),
    ),
    # JPEG XL decoder and encoder (4.4, 5.3) with highway, brotli and skcms
    # in the places of its submodules. The options are section 9's, checked
    # against 0.13.0's CMakeLists.txt; it has no JPEGXL_ENABLE_JPEGLI any more
    # (jpegli left the project). It looks for libpng even with its tools off.
    # FJXL_ENABLE_AVX2=0: its fast lossless writer (effort 1 only) has an AVX2
    # copy that it picks by a cpuid of its own, not through highway, so the
    # hold of 3.4 would not reach it (and the copy is 0.2 MB of the exe).
    # Upstream leaves out the AVX-512 copy in the same way.
    # JPEGXL_ENABLE_TRANSCODE_JPEG=OFF, and the first edits (25 Dec 2026): a
    # JPEG packed again without loss is never asked for, neither made nor given
    # back as a JPEG. (Such a JPEG XL is decoded to pixels as ever.)
    Recipe(
        "libjxl", "cmake",
        options=("-DCMAKE_CXX_FLAGS_RELEASE=-O3 -DNDEBUG -DFJXL_ENABLE_AVX2=0",
                 "-DJPEGXL_ENABLE_TRANSCODE_JPEG=OFF", "-DBUILD_TESTING=OFF", "-DBUILD_SHARED_LIBS=OFF", "-DJPEGXL_ENABLE_TOOLS=OFF",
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
        # P6-F20b, 25 Dec 2026: very large pictures, in the memory there is. The
        # pixels are the same. (a) The planes of the whole picture are taken only
        # when it will be decoded whole: they were, 4 bytes for every sample, and
        # given back unused. (b) A palette without differences, over the whole
        # picture, is undone group by group, as a colour transform alone was.
        # (c) With every pass at hand the coefficients of a picture in passes are
        # not kept. (d) A frame's groups can be decoded a row of them at a time, in
        # any order, again and again (`JxlDecoderDfv...`, for `jxl/rows.rs`).
        edits=(
            ("lib/jxl/encode.cc", """                         "Frame input is already closed");
  }

  std::unique_ptr<jxl::jpeg::JPEGData> jpeg_data;
""", """                         "Frame input is already closed");
  }
#if 1
  return JXL_API_ERROR(frame_settings->enc, JXL_ENC_ERR_NOT_SUPPORTED, "Left out");
}
#else

  std::unique_ptr<jxl::jpeg::JPEGData> jpeg_data;
"""),
            ("lib/jxl/encode.cc", """  return JxlErrorOrStatus::Success();
}

static bool CanDoFastLossless(""", """  return JxlErrorOrStatus::Success();
}
#endif

static bool CanDoFastLossless("""),
            ("lib/jxl/enc_frame.cc", "    if (jpeg_data) {\n      JXL_RETURN_IF_ERROR(ComputeJPEGTranscodingData(",
             "    if (false) {\n      JXL_RETURN_IF_ERROR(ComputeJPEGTranscodingData("),
            ("lib/jxl/modular/encoding/encoding.cc", """      continue;  // skip empty channels
    }
    JXL_RETURN_IF_ERROR(DecodeModularChannelMAANS(
""", """      continue;  // skip empty channels
    }
    JXL_RETURN_IF_ERROR(channel.shrink());
    JXL_RETURN_IF_ERROR(DecodeModularChannelMAANS(
"""),
            # (A plane without rows knows whose memory it will take.)
            ("lib/jxl/image.cc", """  if (xsize_ == 0 || ysize_ == 0) {
    return true;
""", """  if (xsize_ == 0 || ysize_ == 0) {
    bytes_ = AlignedMemory(memory_manager);
    return true;
"""),
            ("lib/jxl/memory_manager_internal.h", """  // Copy disallowed.
  AlignedMemory(const AlignedMemory& other) = delete;
""", """  // None yet.
  explicit AlignedMemory(JxlMemoryManager* memory_manager)
      : allocation_(nullptr),
        memory_manager_(memory_manager),
        address_(nullptr) {}

  // Copy disallowed.
  AlignedMemory(const AlignedMemory& other) = delete;
"""),
            ("lib/jxl/memory_manager_internal.cc", "  if (memory_manager_ == nullptr) return;\n",
             "  if (memory_manager_ == nullptr || allocation_ == nullptr) return;\n"),
            ("lib/jxl/dec_modular.h", "  bool use_full_image = true;\n", """  bool use_full_image = true;

 public:
  // Whether the groups give the picture's pixels, each its own.
  bool dfv_by_groups = false;
  // It is refused unless they do.
  bool dfv_rows = false;

 private:
"""),
            ("lib/jxl/dec_modular.cc", """                    metadata.bit_depth.bits_per_sample, nb_chans + nb_extra));

""", """                    metadata.bit_depth.bits_per_sample, 0));
  // (The planes are taken below, or as the channel is decoded.)
  for (size_t c = 0; c < nb_chans + nb_extra; c++) {
    JXL_ASSIGN_OR_RETURN(Channel channel, Channel::Create(memory_manager, 0, 0));
    channel.w = frame_dim.xsize;
    channel.h = frame_dim.ysize;
    channel.component = c;
    gi.channel.emplace_back(std::move(channel));
  }

"""),
            ("lib/jxl/dec_modular.cc", "      JXL_RETURN_IF_ERROR(gi.channel[c].shrink(xsize_shifted, ysize_shifted));\n",
             "      gi.channel[c].w = xsize_shifted;\n      gi.channel[c].h = ysize_shifted;\n"),
            ("lib/jxl/dec_modular.cc", """    JXL_RETURN_IF_ERROR(
        gi.channel[c].shrink(DivCeil(frame_dim.xsize_upsampled, ecups),
                             DivCeil(frame_dim.ysize_upsampled, ecups)));
""", """    gi.channel[c].w = DivCeil(frame_dim.xsize_upsampled, ecups);
    gi.channel[c].h = DivCeil(frame_dim.ysize_upsampled, ecups);
"""),
            ("lib/jxl/dec_modular.cc", """    if (gi.transform.size() == 1 && gi.transform[0].id == TransformId::kRCT) {
      global_transform = gi.transform;
      gi.transform.clear();
      // TODO(jon): also move no-delta-palette out (trickier though)
    }
  }
""", """    bool local = true;
    for (const Transform& t : gi.transform) {
      local &= t.id == TransformId::kRCT ||
               (t.id == TransformId::kPalette && t.nb_deltas == 0 &&
                t.predictor == Predictor::Zero);
    }
    if (local) {
      global_transform = gi.transform;
      gi.transform.clear();
    }
  }
  dfv_by_groups = gi.transform.empty() && !have_something && all_same_shift;
  for (size_t c = gi.nb_meta_channels; c < gi.channel.size(); c++) {
    // (An eighth of the size and less comes with the groups of the DC.)
    if (std::min(gi.channel[c].hshift, gi.channel[c].vshift) >= 3) {
      dfv_by_groups = false;
    }
  }
  if (!dfv_by_groups) {
    if (dfv_rows) return JXL_FAILURE("The picture has to be decoded whole");
    for (Channel& channel : gi.channel) JXL_RETURN_IF_ERROR(channel.shrink());
  }
"""),
            ("lib/jxl/dec_modular.cc", """    for (auto& ch : full_image.channel) {
      // keep metadata on channels around, but dealloc their planes
      ch.plane = Plane<pixel_type>();
    }
""", """    for (size_t c = full_image.nb_meta_channels; c < full_image.channel.size();
         c++) {
      // keep metadata on channels around, but dealloc their planes
      full_image.channel[c].plane = Plane<pixel_type>();
    }
"""),
            ("lib/jxl/dec_modular.cc", """    for (const auto& t : global_transform) {
      JXL_RETURN_IF_ERROR(t.Inverse(gi, global_header.wp_header));
    }
""", """    for (size_t i = 0; i < full_image.nb_meta_channels; i++) {
      const Channel& meta = full_image.channel[i];
      JXL_ASSIGN_OR_RETURN(Channel copy,
                           Channel::Create(memory_manager_, meta.w, meta.h,
                                           meta.hshift, meta.vshift));
      JXL_RETURN_IF_ERROR(CopyImageTo(meta.plane, &copy.plane));
      gi.channel.insert(gi.channel.begin() + i, std::move(copy));
    }
    gi.nb_meta_channels = full_image.nb_meta_channels;
    for (size_t i = global_transform.size(); i-- > 0;) {
      JXL_RETURN_IF_ERROR(
          global_transform[i].Inverse(gi, global_header.wp_header));
    }
"""),
            ("lib/jxl/dec_frame.cc", "    bool store = frame_header_.passes.num_passes > 1;\n",
             "    bool store = frame_header_.passes.num_passes > 1 && !dfv_all_passes_;\n"),
            ("lib/jxl/dec_frame.cc", """  if (dc_global_sec != num) {
    Status dc_global_status""", """  if (ac_global_sec != num) {
    // Whether every group will be decoded at one go.
    dfv_all_passes_ =
        progressive_detail_ < JxlProgressiveDetail::kLastPasses &&
        std::all_of(desired_num_ac_passes.begin(), desired_num_ac_passes.end(),
                    [this](size_t n) {
                      return n == frame_header_.passes.num_passes;
                    });
    dfv_all_passes_ |= modular_frame_decoder_.dfv_rows;
  }
  if (dc_global_sec != num) {
    Status dc_global_status"""),
            ("lib/jxl/dec_frame.cc", "Status FrameDecoder::Flush() {\n", """bool FrameDecoder::DfvRowsBegin() {
  const FrameHeader& h = frame_header_;
  bool alone = h.blending_info.mode == BlendMode::kReplace &&
               !h.custom_size_or_origin && !h.CanBeReferenced() &&
               h.frame_type != FrameType::kDCFrame && !decoded_->IsJPEG();
  for (const auto& info : h.extra_channel_blending_info) {
    alone &= info.mode == BlendMode::kReplace;
  }
  if (!alone || frame_dim_.num_groups == 1 || decoded_dc_global_) return false;
  modular_frame_decoder_.dfv_rows = true;
  dec_state_->shared_storage.frame_dim.dfv_rows = true;
  return true;
}

Status FrameDecoder::DfvRow(size_t row,
                            const std::vector<Span<const uint8_t>>& parts) {
  const size_t across = frame_dim_.xsize_groups;
  const size_t passes = frame_header_.passes.num_passes;
  JXL_ENSURE(row < frame_dim_.ysize_groups && decoded_ac_global_);
  JXL_ENSURE(parts.size() == frame_dim_.num_groups * passes);
  if (row != dfv_next_) {
    // From here on anew.
    for (size_t g = 0; g < frame_dim_.num_groups; g++) {
      dec_state_->render_pipeline->ClearDone(g);
    }
  }
  dfv_next_ = static_cast<size_t>(-1);
  const auto prepare_storage = [&](size_t num_threads) -> Status {
    return PrepareStorage(num_threads, frame_dim_.num_groups);
  };
  const auto process_group = [&](size_t x, size_t thread) -> Status {
    const size_t g = row * across + x;
    decoded_passes_per_ac_group_[g] = 0;
    PassesReaders readers = {};
    std::vector<std::unique_ptr<BitReader>> own;
    for (size_t i = 0; i < passes; i++) {
      own.push_back(
          jxl::make_unique<BitReader>(parts[i * frame_dim_.num_groups + g]));
      readers[i] = own.back().get();
    }
    Status status =
        ProcessACGroup(g, readers, passes, GetStorageLocation(thread, g),
                       /*force_draw=*/false, /*dc_only=*/false);
    for (auto& reader : own) {
      bool within = reader->AllReadsWithinBounds();
      if (!reader->Close() || !within) status = JXL_FAILURE("out of bounds");
    }
    return status;
  };
  JXL_RETURN_IF_ERROR(RunOnPool(pool_, 0, across, prepare_storage,
                                process_group, "DfvRow"));
  dfv_next_ = row + 1;
  return true;
}

Status FrameDecoder::Flush() {
"""),
            ("lib/jxl/dec_frame.h", "  // Number of completed passes where section decoding should pause.\n", """  // All passes of all groups are decoded at one go.
  bool dfv_all_passes_ = false;
  // The row of groups that goes on where the last one ended.
  size_t dfv_next_ = 0;

 public:
  // DFV: the frame's groups a row of them at a time. Called before the first
  // section is processed; false: this frame can't be decoded so. The sections
  // up to the AC's global one follow through ProcessSections, then the rows of
  // groups, whose sections are `parts`, pass by pass. In turn, each row of
  // groups gives the rows of pixels from DfvBorder above it to DfvBorder above
  // its end; any other row begins anew, without what lies above that.
  bool DfvRowsBegin();
  bool DfvRowsReady(int rows) const {
    return rows == 1 ? decoded_dc_global_ : decoded_ac_global_ && finalized_dc_;
  }
  Status DfvRow(size_t row, const std::vector<Span<const uint8_t>>& parts);
  size_t DfvBorder() const { return dec_state_->render_pipeline->DfvBorder(); }

 private:
  // Number of completed passes where section decoding should pause.
"""),
            ("lib/jxl/render_pipeline/render_pipeline.h", "  virtual void ClearDone(size_t i) {}\n",
             "  virtual void ClearDone(size_t i) {}\n  // Rows of the picture that wait for the groups below.\n"
             "  virtual size_t DfvBorder() const { return 0; }\n"),
            ("lib/jxl/render_pipeline/low_memory_render_pipeline.h", "  Status Init() override;\n",
             "  size_t DfvBorder() const override {\n    return group_border_.second << base_color_shift_;\n  }\n\n"
             "  // How many rows of groups have their borders held: the last few, in turn,\n"
             "  // when the rows of groups are decoded one by one.\n"
             "  size_t DfvRing() const {\n    return frame_dimensions_.dfv_rows ? 2 : static_cast<size_t>(-1) / 4;\n  }\n\n"
             "  Status Init() override;\n"),
            ("lib/jxl/frame_dimensions.h", "  size_t dc_group_dim;\n};\n",
             "  size_t dc_group_dim;\n  // The groups are decoded a row of them at a time.\n  bool dfv_rows = false;\n};\n"),
            *(("lib/jxl/render_pipeline/low_memory_render_pipeline.cc", old, new) for old, new in (
                ("    Rect to(x0, (gy * 2 - 1) * bordery_write, x1 - x0, bordery_write);\n",
                 "    Rect to(x0, (gy * 2 - 1) % (DfvRing() * 2) * bordery_write, x1 - x0,\n            bordery_write);\n"),
                ("    Rect to(x0, (gy * 2) * bordery_write, x1 - x0, bordery_write);\n",
                 "    Rect to(x0, (gy * 2) % (DfvRing() * 2) * bordery_write, x1 - x0,\n            bordery_write);\n"),
                ("    Rect to((gx * 2 - 1) * borderx_write, y0, borderx_write, y1 - y0);\n",
                 "    Rect to((gx * 2 - 1) * borderx_write, gy % DfvRing() * GroupInputYSize(c),\n            borderx_write, y1 - y0);\n"),
                ("    Rect to((gx * 2) * borderx_write, y0, borderx_write, y1 - y0);\n",
                 "    Rect to((gx * 2) * borderx_write, gy % DfvRing() * GroupInputYSize(c),\n            borderx_write, y1 - y0);\n"),
                ("        Rect(x0src, (gy * 2 - 2) * bordery_write, x1src - x0src, bordery_write),\n",
                 "        Rect(x0src, (gy * 2 - 2) % (DfvRing() * 2) * bordery_write,\n             x1src - x0src, bordery_write),\n"),
                ("        Rect(x0src, (gy * 2 + 1) * bordery_write, x1src - x0src, bordery_write),\n",
                 "        Rect(x0src, (gy * 2 + 1) % (DfvRing() * 2) * bordery_write,\n             x1src - x0src, bordery_write),\n"),
                ("""  if (x0src < x0) {
    JXL_ENSURE(gx > 0);
    JXL_RETURN_IF_ERROR(CopyImageTo(
        Rect((gx * 2 - 2) * borderx_write, y0src, borderx_write, y1src - y0src),
        borders_vertical_[c],
        Rect(group_data_x_border_ - borderx_write,
             group_data_y_border_ + y0src - y0, borderx_write, y1src - y0src),
        out));
  }
  if (x1src > x1) {
    // When copying the right border we must not be on the rightmost groups.
    JXL_ENSURE(gx + 1 < frame_dimensions_.xsize_groups);
    JXL_RETURN_IF_ERROR(CopyImageTo(
        Rect((gx * 2 + 1) * borderx_write, y0src, borderx_write, y1src - y0src),
        borders_vertical_[c],
        Rect(group_data_x_border_ + x1 - x0, group_data_y_border_ + y0src - y0,
             borderx_write, y1src - y0src),
        out));
  }
""", """  // One row of groups after the other: that is how they are held.
  const auto beside = [&](size_t x, size_t to) -> Status {
    const size_t ysize = GroupInputYSize(c);
    for (size_t y = y0src; y < y1src;) {
      const size_t row = y / ysize;
      const size_t rows = std::min(y1src, (row + 1) * ysize) - y;
      JXL_RETURN_IF_ERROR(CopyImageTo(
          Rect(x, row % DfvRing() * ysize + y - row * ysize, borderx_write,
               rows),
          borders_vertical_[c],
          Rect(to, group_data_y_border_ + y - y0, borderx_write, rows), out));
      y += rows;
    }
    return true;
  };
  if (x0src < x0) {
    JXL_ENSURE(gx > 0);
    JXL_RETURN_IF_ERROR(beside((gx * 2 - 2) * borderx_write,
                               group_data_x_border_ - borderx_write));
  }
  if (x1src > x1) {
    // When copying the right border we must not be on the rightmost groups.
    JXL_ENSURE(gx + 1 < frame_dimensions_.xsize_groups);
    JXL_RETURN_IF_ERROR(beside((gx * 2 + 1) * borderx_write,
                               group_data_x_border_ + x1 - x0));
  }
"""),
                ("    size_t num_yborders = (frame_dimensions_.ysize_groups - 1) * 2;\n",
                 "    size_t num_yborders =\n        std::min(frame_dimensions_.ysize_groups - 1, DfvRing()) * 2;\n"),
                ("""                                       1 << shifts[c].second);
    Rect horizontal =""", """                                       1 << shifts[c].second);
    if (frame_dimensions_.dfv_rows) {
      downsampled_ysize =
          std::min(downsampled_ysize, DfvRing() * GroupInputYSize(c));
    }
    Rect horizontal ="""))),
            ("lib/jxl/decode.cc", "  std::vector<char> section_processed;\n", """  std::vector<char> section_processed;
  // The displayed frame's groups are asked for row by row: their sections.
  // 1: no more than what is global has been, 2: all but the groups.
  int dfv_rows = 0;
  std::vector<jxl::Span<const uint8_t>> dfv_parts;
"""),
            ("lib/jxl/decode.cc", """    if (OutOfBounds(pos, size, span.size())) {
      break;
    }
    auto* br = new""", """    if (OutOfBounds(pos, size, span.size())) {
      break;
    }
    if (dec->dfv_rows && id >= toc.size() - dec->dfv_parts.size()) {
      dec->dfv_parts[id - (toc.size() - dec->dfv_parts.size())] =
          jxl::Bytes(span.data() + pos, size);
      pos += size;
      continue;
    }
    if (dec->dfv_rows == 1 && id != 0) {
      pos += size;
      continue;
    }
    auto* br = new"""),
            ("lib/jxl/decode.cc", "      bool all_sections_done = dec->frame_dec->HasDecodedAll();\n", """      if (dec->dfv_rows && dec->frame_dec->DfvRowsReady(dec->dfv_rows)) {
        for (const auto& part : dec->dfv_parts) {
          if (part.data() == nullptr) return dec->RequestMoreInput();
        }
        return JXL_DEC_FRAME_PROGRESSION;
      }

      bool all_sections_done = dec->frame_dec->HasDecodedAll();
"""),
            ("lib/jxl/decode.cc", "JxlDecoderStatus JxlDecoderProcessInput(JxlDecoder* dec) {\n", """// DFV: the displayed frame a row of groups at a time (FrameDecoder::DfvRow), any
// one of them any number of times. At JXL_DEC_NEED_IMAGE_OUT_BUFFER, with the
// callback set: JXL_DEC_SUCCESS if it can be had so, `unit` rows of pixels each.
extern "C" JxlDecoderStatus JxlDecoderDfvBegin(JxlDecoder* dec, size_t* unit) {
  if (dec->frame_stage != FrameStage::kFull || !dec->is_last_of_still ||
      dec->preview_frame || dec->skipping_frame || !dec->image_out_buffer_set ||
      !dec->frame_dec->DfvRowsBegin()) {
    return JXL_DEC_ERROR;
  }
  const jxl::FrameDimensions dim = dec->frame_header->ToFrameDimensions();
  dec->dfv_rows = 1;
  dec->dfv_parts.assign(dim.num_groups * dec->frame_header->passes.num_passes,
                        jxl::Span<const uint8_t>());
  *unit = dim.group_dim * dec->frame_header->upsampling;
  JxlDecoderStatus status = JxlDecoderProcessInput(dec);
  return status == JXL_DEC_FRAME_PROGRESSION ? JXL_DEC_SUCCESS : JXL_DEC_ERROR;
}

// `border`: so many rows of pixels at its end wait for the next one.
extern "C" JxlDecoderStatus JxlDecoderDfvRow(JxlDecoder* dec, size_t row,
                                             size_t* border) {
  if (dec->dfv_rows == 1) {
    dec->dfv_rows = 2;
    JxlDecoderStatus status = JxlDecoderProcessInput(dec);
    if (status != JXL_DEC_FRAME_PROGRESSION) return JXL_DEC_ERROR;
  }
  *border = dec->frame_dec->DfvBorder();
  return dec->frame_dec->DfvRow(row, dec->dfv_parts) ? JXL_DEC_SUCCESS
                                                     : JXL_DEC_ERROR;
}

JxlDecoderStatus JxlDecoderProcessInput(JxlDecoder* dec) {
"""),
        ),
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
                 "-DWEBP_BUILD_EXTRAS=OFF",
                 # (CMake's own, and its memory asks first.)
                 '-DCMAKE_C_FLAGS_RELEASE=-O3 -DNDEBUG -DDFV_LIB=webp -include "@SHIM@/mem.h"'),
        targets=("webp", "sharpyuv"),
        libs={"libwebp.a": "dfv_webp", "libsharpyuv.a": "dfv_sharpyuv"},
        headers={"s/src/webp": "webp"},
        licences=("COPYING", "PATENTS"),
        # Its lossy encoder on several threads.
        shims=(Shim("dfv_webp_shim", "webp_shim.c", include=("s", "b/src", "b"),
                    flags=("-std=gnu11", "-DHAVE_CONFIG_H", "-DDFV_LIB=webp", "-ffunction-sections", "-fdata-sections")),
               # The lossless one: libwebp's files once more, changed.
               Shim("dfv_webp_lossless", "webp_lossless.c", include=("s", "b/src", "b"),
                    flags=("-std=gnu11", "-DHAVE_CONFIG_H", "-DDFV_LIB=webp", "-ffunction-sections", "-fdata-sections")),
               Shim("dfv_webp_mem", "mem.c", flags=("-DDFV_LIB=webp",))),
        # Names for what webp_lossless.c does another way; in libwebp itself
        # they stand for its own.
        edits=(
            # On Windows libwebp fills its tables of functions without a lock, with threads or not. Two
            # threads that met there: one had put the AVX2 functions in as the other took a copy of "the
            # SSE2 ones" for the last pixels of a row, and those called themselves for ever (P6-L9: one
            # convert of 14,000 to a small animated WebP hung). The lock is held for microseconds.
            ("src/dsp/cpu.h",
             "#else  // !(defined(WEBP_USE_THREAD) && !defined(_WIN32))\n"
             "#define WEBP_DSP_INIT(func)                               \\\n",
             "#elif defined(WEBP_USE_THREAD)\n"
             "__declspec(dllimport) void __stdcall Sleep(unsigned long ms);\n"
             "#define WEBP_DSP_INIT(func)                                                                   \\\n"
             "  do {                                                                                        \\\n"
             "    static VP8CPUInfo func##_last_cpuinfo_used = (VP8CPUInfo)&func##_last_cpuinfo_used;       \\\n"
             "    static char func##_lock;                                                                  \\\n"
             "    if (__atomic_load_n(&func##_last_cpuinfo_used, __ATOMIC_ACQUIRE) == VP8GetCPUInfo) break; \\\n"
             "    for (int n = 0; __atomic_test_and_set(&func##_lock, __ATOMIC_ACQUIRE); ++n) Sleep(n > 99); \\\n"
             "    if (func##_last_cpuinfo_used != VP8GetCPUInfo) func();                                    \\\n"
             "    __atomic_store_n(&func##_last_cpuinfo_used, VP8GetCPUInfo, __ATOMIC_RELEASE);             \\\n"
             "    __atomic_clear(&func##_lock, __ATOMIC_RELEASE);                                           \\\n"
             "  } while (0)\n"
             "#else  // !(defined(WEBP_USE_THREAD) && !defined(_WIN32))\n"
             "#define WEBP_DSP_INIT(func)                               \\\n"),
            ("src/enc/vp8l_enc.c", "// Maximum number of histogram images (sub-blocks).\n",
             "#ifndef DFV_COUNT\n#define DFV_COUNT(pic, argb, width, height, histo) 0\n#define DFV_COPY MakeInputImageCopy\n"
             "#define DFV_STORE StoreImageToBitMask\n#define DFV_ROOM(size) (size)\n#define DFV_PALETTE ApplyPalette\n"
             "#define DFV_PALETTE_ROOM AllocateTransformBuffer\n#endif\n\n// Maximum number of histogram images (sub-blocks).\n"),
            ("src/enc/vp8l_enc.c", "static int AnalyzeEntropy(const uint32_t* argb,\n",
             "static int AnalyzeEntropy(const WebPPicture* pic, const uint32_t* argb,\n"),
            ("src/enc/vp8l_enc.c", "    if (!AnalyzeEntropy(pic->argb, width,", "    if (!AnalyzeEntropy(pic, pic->argb, width,"),
            ("src/enc/vp8l_enc.c", "    for (y = 0; y < height; ++y) {\n      for (x = 0; x < width; ++x) {\n        const uint32_t pix = curr_row[x];\n",
             "    (void)pic;\n    for (y = DFV_COUNT(pic, argb, width, height, histo->category); y < height; ++y) {\n"
             "      for (x = 0; x < width; ++x) {\n        const uint32_t pix = curr_row[x];\n"),
            ("src/enc/vp8l_enc.c", "      if (!MakeInputImageCopy(enc)) goto Error;\n", "      if (!DFV_COPY(enc)) goto Error;\n"),
            ("src/enc/vp8l_enc.c", "      if (!StoreImageToBitMask(bw, width, histogram_bits,", "      if (!DFV_STORE(bw, width, histogram_bits,"),
            ("src/enc/vp8l_enc.c", "  if (!AllocateTransformBuffer(enc, VP8LSubSampleSize(width, xbits), height)) {",
             "  if (!DFV_PALETTE_ROOM(enc, VP8LSubSampleSize(width, xbits), height)) {"),
            ("src/enc/vp8l_enc.c", "  if (!ApplyPalette(pic->argb, pic->argb_stride,", "  if (!DFV_PALETTE(pic->argb, pic->argb_stride,"),
            ("src/enc/vp8l_enc.c", "VP8LBitWriterInit(&bw, initial_size)", "VP8LBitWriterInit(&bw, DFV_ROOM(initial_size))")),
    ),
    # AV1 encoder (AVIF export, 5.2). ENABLE_NASM: else it looks for yasm
    # first, and WinLibs has one. Without git its version comes from its
    # CHANGELOG, not from a repository around it. -O2, not CMake's -O3: that
    # makes 9.2 MB of the exe, mostly plain C that no x86-64 CPU runs, against
    # 5.5, for 4 to 5 % of its speed (P5-3a; -Os: 4.3 MB, but 30 to 40 %).
    # 10 bits (P6-E6) have code of their own; a still picture needs little of it
    # (the last edits).
    Recipe(
        "libaom", "cmake",
        options=('-DCMAKE_C_FLAGS_RELEASE=-O2 -DNDEBUG -DDFV_LIB=aom -include "@SHIM@/mem.h"',
                 "-DBUILD_SHARED_LIBS=0", "-DCONFIG_AV1_ENCODER=1", "-DCONFIG_AV1_DECODER=0",
                 "-DENABLE_NASM=1", "-DENABLE_APPS=0", "-DENABLE_DOCS=0", "-DENABLE_EXAMPLES=0", "-DENABLE_TESTS=0",
                 "-DENABLE_TESTDATA=0", "-DENABLE_TOOLS=0", "-DCONFIG_WEBM_IO=0", "-DCONFIG_LIBYUV=0",
                 "-DCONFIG_AV1_HIGHBITDEPTH=1", "-DCONFIG_DENOISE=0",
                 "-DCONFIG_RUNTIME_CPU_DETECT=1", "-DGIT_EXECUTABLE=no-git", "-DPERL_EXECUTABLE=@PERL@"),
        targets=("aom",),
        libs={"libaom.a": "dfv_aom"},
        headers={"s/aom": "aom"},
        licences=("LICENSE", "PATENTS", "third_party/fastfeat/LICENSE", "third_party/vector/LICENSE",
                  "third_party/x86inc/LICENSE"),
        # What it does on one thread alone, on all of them (aom_shim.c), and
        # its memory as the system gives it, zeroes that take no time.
        shims=(Shim("dfv_probe_aom", "probe_aom.c", include=("b", "s"), flags=("-std=c11",)),
               Shim("dfv_aom_shim", "aom_shim.c", include=("b", "s"), flags=("-std=gnu11", "-DDFV_LIB=aom")),
               # (Every size asks: that is how an encode is cancelled.)
               Shim("dfv_aom_mem", "mem.c", flags=("-DDFV_LIB=aom", "-DDFV_ASK_FROM=0"))),
        edits=(
            ("av1/encoder/lookahead.c", "  av1_copy_and_extend_frame(src, &buf->img);\n",
             "  extern int dfv_aom_take(const YV12_BUFFER_CONFIG *src, YV12_BUFFER_CONFIG *dst);\n"
             "  if (!dfv_aom_take(src, &buf->img)) return 1;\n"),
            ("av1/encoder/encode_strategy.c", "    av1_set_screen_content_options(cpi, features);\n",
             "    extern void dfv_aom_screen(AV1_COMP *cpi, FeatureFlags *features);\n    dfv_aom_screen(cpi, features);\n"),
            ("av1/encoder/encoder.c", "    av1_set_mb_ssim_rdmult_scaling(cpi);\n",
             "    extern void dfv_aom_scaling(AV1_COMP *cpi);\n    dfv_aom_scaling(cpi);\n"),
            ("av1/encoder/block.h", "  tran_low_t *tcoeff[MAX_MB_PLANE];\n", "  int16_t *tcoeff[MAX_MB_PLANE];\n"),
            ("av1/encoder/encoder.h", "  tran_low_t *tcoeff;\n", "  int16_t *tcoeff;\n"),
            ("av1/encoder/encodetxb.c", "  tran_low_t *tcoeff_ptr = coeff_buf_pool->tcoeff;\n",
             "  int16_t *tcoeff_ptr = coeff_buf_pool->tcoeff;\n"),
            ("av1/encoder/encodetxb.c", """  const tran_low_t *tcoeff_txb =
      cb_coef_buff->tcoeff[plane] + x->mbmi_ext_frame->cb_offset[plane_type];
  const tran_low_t *tcoeff = tcoeff_txb + BLOCK_OFFSET(block);
""", """  extern void dfv_aom_widen(tran_low_t *to, const int16_t *from, int n);
  DECLARE_ALIGNED(32, tran_low_t, tcoeff[MAX_TX_SQUARE]);
  dfv_aom_widen(tcoeff, cb_coef_buff->tcoeff[plane] + x->mbmi_ext_frame->cb_offset[plane_type] + BLOCK_OFFSET(block),
                width * height);
"""),
            *(("av1/encoder/encodetxb.c", """    tran_low_t *tcoeff_txb =
        cb_coef_buff->tcoeff[plane] + x->mbmi_ext_frame->cb_offset[plane_type];
    tcoeff = tcoeff_txb + block_offset;
    memcpy(tcoeff, qcoeff, sizeof(*tcoeff) * seg_eob);
""" + after, """    extern void dfv_aom_narrow(int16_t *to, const tran_low_t *from, int n);
    dfv_aom_narrow(cb_coef_buff->tcoeff[plane] + x->mbmi_ext_frame->cb_offset[plane_type] + block_offset, qcoeff,
                   seg_eob);
    tcoeff = qcoeff;
""" + after) for after in ("\n    uint8_t levels_buf[TX_PAD_2D];\n", "\n#if CONFIG_ENTROPY_STATS\n")),
            ("av1/encoder/encoder_utils.h", """  memset(mi_params->mi_alloc, 0,
         mi_params->mi_alloc_size * sizeof(*mi_params->mi_alloc));
  memset(mi_params->mi_grid_base, 0,
         mi_grid_size * sizeof(*mi_params->mi_grid_base));
""", """  extern void dfv_aom_zero(void *p, size_t size);
  dfv_aom_zero(mi_params->mi_alloc, mi_params->mi_alloc_size * sizeof(*mi_params->mi_alloc));
  dfv_aom_zero(mi_params->mi_grid_base, mi_grid_size * sizeof(*mi_params->mi_grid_base));
"""),
            ("av1/encoder/ethread.c", """      AOM_CHECK_MEM_ERROR(&ppi->error, td, aom_memalign(32, sizeof(*td)));
      av1_zero(*td);
""", """      extern void *dfv_aom_zeroed(size_t align, size_t size);
      AOM_CHECK_MEM_ERROR(&ppi->error, td, dfv_aom_zeroed(32, sizeof(*td)));
"""),
            ("av1/encoder/ethread.c", "    av1_encode_sb_row(cpi, td, tile_row, tile_col, current_mi_row);\n",
             "    av1_encode_sb_row(cpi, td, tile_row, tile_col, current_mi_row);\n"
             "    extern void dfv_aom_row(const AV1_COMMON *cm, int written);\n    dfv_aom_row(cm, 0);\n"),
            # (4 bytes for a size end at 256 MB, which 60 megapixels of noise
            # without loss go over: "Unspecified internal error".)
            ("av1/encoder/bitstream.c", "  if (aom_uleb_encode(obu_payload_size, sizeof(uint32_t), dest,\n",
             "  if (aom_uleb_encode(obu_payload_size, sizeof(uint64_t), dest,\n"),
            ("av1/encoder/bitstream.c", "                     cm->seq_params->sb_size);\n    }\n    assert(tok == tok_end);\n",
             "                     cm->seq_params->sb_size);\n    }\n    assert(tok == tok_end);\n"
             "    extern void dfv_aom_row(const AV1_COMMON *cm, int written);\n    dfv_aom_row(cm, 1);\n"),
            ("av1/encoder/pickcdef.c", """  memset(tot_mse, 0, sizeof(tot_mse));
  for (i = 0; i < sb_count; i++) {
    int gi;
    uint64_t best_mse = (uint64_t)1 << 63;
    /* Find best mse among already selected options. */
    for (gi = 0; gi < nb_strengths; gi++) {
      uint64_t curr = mse[0][i][lev0[gi]];
      curr +=""", """  memset(tot_mse, 0, sizeof(tot_mse));
  extern int dfv_aom_strengths(const int *lev0, const int *lev1, int chosen, uint64_t (*const *mse)[TOTAL_STRENGTHS],
                               int blocks, int all, uint64_t (*sums)[TOTAL_STRENGTHS]);
  if (dfv_aom_strengths(lev0, lev1, nb_strengths, mse, sb_count, total_strengths, tot_mse)) sb_count = 0;
  for (i = 0; i < sb_count; i++) {
    int gi;
    uint64_t best_mse = (uint64_t)1 << 63;
    /* Find best mse among already selected options. */
    for (gi = 0; gi < nb_strengths; gi++) {
      uint64_t curr = mse[0][i][lev0[gi]];
      curr +="""),
            ("av1/encoder/av1_quantize.c", "  if (qm_ptr != NULL && iqm_ptr != NULL) {\n    quantize_fp_helper_c(",
             "  extern int dfv_aom_quantize_fp(const tran_low_t *, intptr_t, const MACROBLOCK_PLANE *, tran_low_t *,\n"
             "                                 tran_low_t *, uint16_t *, const SCAN_ORDER *, const QUANT_PARAM *);\n"
             "  if (dfv_aom_quantize_fp(coeff_ptr, n_coeffs, p, qcoeff_ptr, dqcoeff_ptr, eob_ptr, sc, qparam)) return;\n"
             "  if (qm_ptr != NULL && iqm_ptr != NULL) {\n    quantize_fp_helper_c("),
            ("av1/encoder/av1_quantize.c", "  if (qm_ptr != NULL && iqm_ptr != NULL) {\n    aom_quantize_b_helper_c(",
             "  extern int dfv_aom_quantize_b(const tran_low_t *, intptr_t, const MACROBLOCK_PLANE *, tran_low_t *,\n"
             "                                tran_low_t *, uint16_t *, const SCAN_ORDER *, const QUANT_PARAM *);\n"
             "  if (dfv_aom_quantize_b(coeff_ptr, n_coeffs, p, qcoeff_ptr, dqcoeff_ptr, eob_ptr, sc, qparam)) return;\n"
             "  if (qm_ptr != NULL && iqm_ptr != NULL) {\n    aom_quantize_b_helper_c("),
            ("av1/encoder/intra_mode_search_utils.h", "  lowbd_compute_gradient_info_sb(x, sb_size, plane);\n",
             "  extern int dfv_aom_gradients(MACROBLOCK *x, BLOCK_SIZE sb_size, PLANE_TYPE plane);\n"
             "  if (!dfv_aom_gradients(x, sb_size, plane)) lowbd_compute_gradient_info_sb(x, sb_size, plane);\n"),
            ("aom_mem/aom_mem.c", """  const size_t total_size = num * size;
  void *const x = aom_malloc(total_size);
  if (x) memset(x, 0, total_size);
  return x;
}
""", """  return dfv_aom_zeroed(DEFAULT_ALIGNMENT, num * size);
}

void *dfv_aom_zeroed(size_t align, size_t size) {
  if (!check_size_argument_overflow(1, size, align)) return NULL;
  void *const addr = calloc(1, size + GetAllocationPaddingSize(align));
  if (!addr) return NULL;
  void *const x = aom_align_addr((unsigned char *)addr + ADDRESS_STORAGE_SIZE, align);
  SetActualMallocAddress(x, addr);
  return x;
}
"""),
            ("aom_mem/aom_mem.c", "static size_t GetAllocationPaddingSize(", "void *dfv_aom_zeroed(size_t align, size_t size);\n\n"
             "static size_t GetAllocationPaddingSize("),
            ("aom_scale/generic/yv12config.c", "      ybf->buffer_alloc = (uint8_t *)aom_memalign(32, (size_t)frame_size);\n",
             "      extern void *dfv_aom_zeroed(size_t align, size_t size);\n"
             "      ybf->buffer_alloc = (uint8_t *)dfv_aom_zeroed(32, (size_t)frame_size);\n"),
            ("aom_scale/generic/yv12config.c", "      memset(ybf->buffer_alloc, 0, ybf->buffer_alloc_sz);\n", ""),
            # One still picture is never predicted from another: what only films
            # need is the plainest there is, and what compares a block with
            # those of other pictures isn't there. (Of the 1.1 MB that 10 bits
            # would add to the exe, 0.12 are left.)
            ("cmake/rtcd.pl", "    if ($n eq \"x\") {\n",
             "    if ($n eq \"x\" || $fn =~ /^aom_(highbd_)?((8|10|12)_)?(sad|masked_|obmc_|sub_pixel_|i?fft|upsampled_|comp_|blend_a64_d16)\n"
             "        |^aom_highbd_(8|12)_|^aom_lowbd_blend|^aom_compute_\n"
             "        |^av1_(highbd_)?(dist_wtd_|warp_affine|convolve_(x|y|2d)|apply_temporal|build_compound|wedge_)/x) {\n"),
            ("av1/encoder/encoder.c", """  ppi->fn_ptr[BT].sdaf = SDAF;                            \\
  ppi->fn_ptr[BT].vf = VF;                                \\
  ppi->fn_ptr[BT].svf = SVF;                              \\
  ppi->fn_ptr[BT].svaf = SVAF;                            \\
  ppi->fn_ptr[BT].sdx4df = SDX4DF;                        \\
  ppi->fn_ptr[BT].sdx3df = SDX3DF;
""", "  ppi->fn_ptr[BT].vf = VF;\n"),
            ("av1/encoder/encoder.c", """  ppi->fn_ptr[BT].osdf = OSDF;    \\
  ppi->fn_ptr[BT].ovf = OVF;      \\
  ppi->fn_ptr[BT].osvf = OSVF;
""", "\n"),
            ("av1/encoder/encoder.c", "  ppi->fn_ptr[BT].msdf = MCSDF; \\\n  ppi->fn_ptr[BT].msvf = MCSVF;\n", "\n"),
            ("av1/encoder/encoder.c", "  ppi->fn_ptr[BT].sdsf = SDSF;   \\\n  ppi->fn_ptr[BT].sdsx4df = SDSX4DF;\n", "\n"),
            ("av1/encoder/encoder_utils.h", """  ppi->fn_ptr[BT].sdf = SDF;                                     \\
  ppi->fn_ptr[BT].sdaf = SDAF;                                   \\
  ppi->fn_ptr[BT].vf = VF;                                       \\
  ppi->fn_ptr[BT].svf = SVF;                                     \\
  ppi->fn_ptr[BT].svaf = SVAF;                                   \\
  ppi->fn_ptr[BT].sdx4df = SDX4DF;                               \\
  ppi->fn_ptr[BT].sdx3df = SDX3DF;
""", """  {                                                              \\
    ppi->fn_ptr[BT].sdf = SDF;                                   \\
    ppi->fn_ptr[BT].vf = VF;                                     \\
  }
"""),
            *(("av1/encoder/encoder_utils.h", f"#define {name}(WIDTH, HEIGHT, BD){' ' * n}\\\n  HIGHBD_BFP(",
               f"#define {name}(WIDTH, HEIGHT, BD) \\\n  if (BD == 10) HIGHBD_BFP(") for name, n in (("HIGHBD_BFP_WRAPPER", 28), ("HIGHBD_BFP_WRAPPER_NO_SAD_AVG", 17))),
            ("av1/encoder/encoder_utils.h", "  ppi->fn_ptr[BT].msdf = MCSDF;       \\\n  ppi->fn_ptr[BT].msvf = MCSVF;\n", "\n"),
            ("av1/encoder/encoder_utils.h", "  ppi->fn_ptr[BT].sdsf = SDSF;          \\\n  ppi->fn_ptr[BT].sdsx4df = SDSX4DF;\n", "\n"),
            ("av1/encoder/encoder_utils.h", "  ppi->fn_ptr[BT].osdf = OSDF;           \\\n  ppi->fn_ptr[BT].ovf = OVF;             \\\n  ppi->fn_ptr[BT].osvf = OSVF;\n", "\n"),
            *((f"aom_dsp/{file}", first, "".join(f"#undef {name}\n#define {name}(w, h)\n" for name in names.split()) + first)
              for file, first, names in (
                  ("sad.c", "HIGHBD_SADMXN_ALL(128, 128)\n",
                   "HIGHBD_SADMXN_AVG HIGHBD_SADMXN_SKIP HIGHBD_SAD_MXNX4D_NO_SKIP HIGHBD_SAD_MXNX4D HIGHBD_SAD_MXNX3D"),
                  ("variance.c", "\nVARIANCES(128, 128)\n", "SUBPIX_VAR SUBPIX_AVG_VAR"),
                  ("variance.c", "\nMASK_SUBPIX_VAR(4, 4)\n", "MASK_SUBPIX_VAR"),
                  ("variance.c", "\nOBMC_VAR(4, 4)\n", "OBMC_VAR OBMC_SUBPIX_VAR"),
                  ("variance.c", "HIGHBD_VARIANCES(128, 128)\n", "HIGHBD_SUBPIX_VAR HIGHBD_SUBPIX_AVG_VAR"),
                  ("variance.c", "HIGHBD_MASK_SUBPIX_VAR(4, 4)\n", "HIGHBD_MASK_SUBPIX_VAR"),
                  ("variance.c", "HIGHBD_OBMC_VAR(4, 4)\n", "HIGHBD_OBMC_VAR HIGHBD_OBMC_SUBPIX_VAR"),
                  ("x86/highbd_variance_avx2.c", "HIGHBD_SUBPIX_VAR(128, 128)\n", "HIGHBD_SUBPIX_VAR"))),
            # (10 bits only: those of 8 and 12 are nobody's.)
            *(("aom_dsp/variance.c", f"  uint32_t aom_highbd_{bits}_variance##W##x##H##_c(", f"  static inline uint32_t unused_{bits}_##W##x##H(")
              for bits in (8, 12)),
            *(("aom_dsp/x86/highbd_variance_sse2.c", f"  uint32_t aom_highbd_{bits}_variance##w##x##h##_sse2(", f"  static inline uint32_t unused_{bits}_##w##x##h(")
              for bits in (8, 12)),
            ("aom_dsp/x86/highbd_variance_sse4.c", "uint32_t aom_highbd_8_sub_pixel_variance4x4_sse4_1(", "#if 0\nuint32_t aom_highbd_8_sub_pixel_variance4x4_sse4_1("),
            ("aom_dsp/x86/highbd_variance_sse4.c", "  return aom_highbd_12_variance4x4(CONVERT_TO_BYTEPTR(temp3), 4, dst,\n                                   dst_stride, sse);\n}\n", "}\n#endif\n"),
            *(("aom_dsp/x86/highbd_variance_sse2.c", f"FNS(sse2)\n\n#undef FNS\n#undef FN\n\n{after}", f"#undef FNS\n#undef FN\n\n{after}")
              for after in ("// The 2 unused", "static uint64_t mse_4xh")),
        ),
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
        shims=(Shim("dfv_opj_shim", "opj_shim.c", include=("s/src/lib/openjp2", "b/src/lib/openjp2"),
                    flags=("-std=c11", "-DOPJ_STATIC", "-DMUTEX_win32")),
               Shim("dfv_probe_openjp2", "probe_openjp2.c", include=("s/src/lib/openjp2", "b/src/lib/openjp2"),
                    flags=("-std=c11", "-DOPJ_STATIC")),),
        # A damaged file could write past the end of a tile's list of parts (OSV-2025-219): upstream's 91d08b11a7 of
        # 10 Feb 2026, which is in no release (1 Jan 2027: 2.5.4 is the newest, and the project isn't looked after any more).
        edits=(("src/lib/openjp2/j2k.c",
                """        l_cstr_index->tile_index[p_j2k->m_current_tile_number].tp_index[l_current_tile_part].end_header
            =
                l_current_pos;
        l_cstr_index->tile_index[p_j2k->m_current_tile_number].tp_index[l_current_tile_part].end_pos
            =
                l_current_pos + p_j2k->m_specific_param.m_decoder.m_sot_length + 2;
""",
                """        if (l_cstr_index->tile_index[p_j2k->m_current_tile_number].tp_index &&
                l_current_tile_part <
                l_cstr_index->tile_index[p_j2k->m_current_tile_number].nb_tps) {
            l_cstr_index->tile_index[p_j2k->m_current_tile_number].tp_index[l_current_tile_part].end_header
                = l_current_pos;
            l_cstr_index->tile_index[p_j2k->m_current_tile_number].tp_index[l_current_tile_part].end_pos
                = l_current_pos + p_j2k->m_specific_param.m_decoder.m_sot_length + 2;
        }
"""),),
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
    # The C++ probe of 3.3: exceptions across threads, and vectors by value;
    # and memory that runs out when a test says so.
    Recipe("", "", shims=(Shim("dfv_probe_cxx", "probe_cxx.cc", flags=("-std=c++17",)),
                          Shim("dfv_probe_new", "probe_new.cc", flags=("-std=c++17",)))),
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


def fetch(sources, src=SRC):
    """Downloads the archives `check_archives` will ask for that are not there."""
    for s in sources:
        path = src / s["dir"] / s["file"]
        if s["use"] in ("link", "tool") and not path.is_file():
            path.parent.mkdir(parents=True, exist_ok=True)
            part = path.with_name(path.name + ".part")
            if subprocess.run(["curl", "-fsSL", "--proto", "=https", "--retry", "3", "-o", str(part), s["url"]]).returncode:
                raise Stop(f'{s["name"]} {s["version"]} could not be downloaded from {s["url"]}.')
            move(part, path)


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
                       "ninja": ["--version"], "ldd": ["--version"], "xcrun": ["--show-sdk-version"]}.items():
        if name in tools:
            out[name] = subprocess.run([str(tools[name]), *args], capture_output=True, text=True, check=True).stdout.splitlines()[0]
    return out


class Builder:
    def __init__(self, tools_dir, perl, jobs, keep, target=None):
        self.target = target or this_target()
        self.t = TARGETS[self.target]
        if (self.target in (WINDOWS, WINDOWS_ARM)) != (sys.platform == "win32"):
            raise Stop(f"The libraries for {self.target} are not built on {sys.platform}.")
        self.windows = "windows" in self.target
        self.x64_windows = self.target == WINDOWS
        self.out = OUT if self.x64_windows else OUT / self.target
        self.jobs, self.keep = jobs, keep
        dirs = self.windows_tools(tools_dir, perl) if self.windows else self.unix_tools(tools_dir)
        # None of the variables that change what a compiler or CMake does.
        drop = re.compile(r"^(C|CXX|CPP|LD|AS|ASM_\w+)$|^\w*FLAGS$|^CMAKE_|^PKG_CONFIG|^(CPATH|C_INCLUDE_PATH|CPLUS_INCLUDE_PATH|"
                          r"LIBRARY_PATH|CC|MESON\w*|NINJA\w*|PERL\w*|PYTHON\w*|GIT_\w+)$", re.I)
        self.env = {k: v for k, v in os.environ.items() if not drop.match(k)}
        self.env["PATH"] = os.pathsep.join(str(p) for p in dirs)
        self.env["GIT_CEILING_DIRECTORIES"] = str(HERE)
        # The same source gives the same library, byte for byte: NASM writes
        # the time into its objects unless told not to (GCC and ar do not).
        self.env["SOURCE_DATE_EPOCH"] = "0"
        self.env["NASMENV"] = "--reproducible"
        self.env.update(self.t.env)
        self.versions = tool_versions(self.tools)

    def windows_tools(self, tools_dir, perl):
        """Finds the tools; the folders for PATH: only the build tools' and Windows' own."""
        if not tools_dir or not perl:
            raise Stop("On Windows the libraries are built by native\\build_app.ps1 -Deps, which says where the tools are.")
        d = Path(tools_dir)
        gcc_bin = d / "mingw64" / "bin"
        nasm_dir = next(iter(sorted(d.glob("nasm-*"))), gcc_bin)
        self.tools = {"gcc": gcc_bin / "gcc.exe", "g++": gcc_bin / "g++.exe", "as": gcc_bin / "as.exe", "ar": gcc_bin / "ar.exe",
                      "ranlib": gcc_bin / "ranlib.exe", "objdump": gcc_bin / "objdump.exe", "ninja": gcc_bin / "ninja.exe",
                      "cmake": d / "cmake" / "bin" / "cmake.exe", "nasm": nasm_dir / "nasm.exe", "perl": Path(perl)}
        if not self.x64_windows:
            llvm = Path(os.environ.get("DFV_LLVM_MINGW") or d / "llvm-mingw") / "bin"
            for x86 in ("as", "objdump", "nasm"):
                del self.tools[x86]
            self.tools |= {"gcc": llvm / f"{self.t.cc}.exe", "g++": llvm / f"{self.t.cxx}.exe", "ar": llvm / "llvm-ar.exe",
                           "ranlib": llvm / "llvm-ranlib.exe", "windres": llvm / "aarch64-w64-mingw32-windres.exe"}
        for name, path in self.tools.items():
            if not path.is_file():
                raise Stop(f"The build tool {name} is missing: {path} (PHASE5_DESIGN 0.2).")
        system = os.environ.get("SystemRoot", r"C:\Windows")
        # (Without WinLibs' gcc on the way to a library for Arm: Ninja and CMake are named by their whole paths.)
        compilers = [self.tools["nasm"].parent, gcc_bin] if self.x64_windows else [self.tools["gcc"].parent]
        return [self.tools["cmake"].parent, *compilers, Path(system) / "System32", Path(system)]

    def unix_tools(self, tools_dir):
        """The same on Linux and macOS: the compiler and the rest from `tools_dir`, else from PATH."""
        path = os.pathsep.join(p for p in (str(tools_dir or ""), os.environ.get("PATH", os.defpath)) if p)
        names = {"gcc": self.t.cc, "g++": self.t.cxx, "ar": "ar", "ninja": "ninja", "cmake": "cmake", "perl": "perl",
                 **({"nasm": "nasm"} if self.t.nasm else {}),
                 # For the key alone: the C library's headers.
                 **({"xcrun": "xcrun"} if "apple" in self.target else {"as": "as", "ldd": "ldd"})}
        self.tools = {}
        for name, program in names.items():
            found = shutil.which(program, path=path)
            if not found:
                raise Stop(f"The build tool {program} is missing: it is neither in DFV_TOOLS nor on PATH (PHASE6_DESIGN 7.1).")
            self.tools[name] = Path(found)
        return path.split(os.pathsep)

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
        recipe = dataclasses.asdict(r)
        if not r.edits:  # (so that the others' keys stay as they were)
            del recipe["edits"]
        what = {"steps": STEPS, "recipe": recipe, "flags": self.t.flags, "tools": self.versions,
                "sources": {n: archives[n][0]["sha256"] for n in used},
                # Git may have checked them out with either line end.
                "shims": {s.file: hashlib.sha256((SHIM / s.file).read_bytes().replace(b"\r\n", b"\n")).hexdigest() for s in r.shims}}
        if any("@SHIM@" in o for o in r.options):
            what["shims"]["mem.h"] = hashlib.sha256((SHIM / "mem.h").read_bytes().replace(b"\r\n", b"\n")).hexdigest()
        if not self.x64_windows:
            what["target"] = [self.target, self.options(r), self.t.env]
            if r.name in self.t.edits:
                what["target edits"] = self.t.edits[r.name]
            if any(self.shim_flags(s) != s.flags for s in r.shims):
                what["shim flags"] = [self.shim_flags(s) for s in r.shims]
        return hashlib.sha256(json.dumps(what, sort_keys=True).encode()).hexdigest()

    def flags(self, work):
        # The build folder's path (the user's name in it) must not end up in
        # the exe through __FILE__.
        return [*self.t.flags, f"-ffile-prefix-map={work.as_posix()}=."]

    def shim_flags(self, shim):
        """A shim's flags, with the system's own mutex where OpenJPEG's headers ask for its kind."""
        return shim.flags if self.windows else tuple(f.replace("-DMUTEX_win32", "-DMUTEX_pthread") for f in shim.flags)

    def options(self, r):
        """The build system's options: the recipe's and the target's own."""
        return [*r.options, *(self.t.options.get("cmake", ()) if r.system == "cmake" else ()), *self.t.options.get(r.name, ())]

    def build(self, r, archives, dest, key):
        name = r.name or "probe"
        work = self.out / "build" / name
        shutil.rmtree(work, ignore_errors=True)
        s, b, new = work / "s", work / "b", work / "out"
        (new / "lib").mkdir(parents=True)
        log = work / "build.log"
        log.write_text(f"{dest.name}\n", encoding="utf-8")
        if r.name:
            unpack(archives[r.name][1], s)
        for file, old, new_text in (*r.edits, *self.t.edits.get(r.name, ())):
            text = (s / file).read_bytes().decode("utf-8")
            if text.count(old) != 1:
                raise Stop(f"{r.name}: what an edit changes stands {text.count(old)} times in {file}, not once.")
            (s / file).write_bytes(text.replace(old, new_text).encode("utf-8"))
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
                           *([f"-DCMAKE_ASM_NASM_COMPILER={self.tools['nasm'].as_posix()}"] if self.t.nasm else []),
                           f"-DCMAKE_C_FLAGS={text}", f"-DCMAKE_CXX_FLAGS={text}",
                           *(o.replace("@PERL@", self.tools["perl"].as_posix()).replace("@SHIM@", SHIM.as_posix())
                             .replace("@WINDRES@", self.tools.get("windres", Path()).as_posix())
                             for o in self.options(r))], work)
            self.run(log, [self.tools["ninja"], "-C", b, "-j", self.jobs, *r.targets], work)
        elif r.system == "meson":
            meson = work / "meson"
            unpack(archives["meson"][1], meson, only=lambda p: p == "meson.py" or p.startswith("mesonbuild/"))
            native = work / "tools.ini"
            tools = {"c": "gcc", "ar": "ar", **({"nasm": "nasm"} if self.t.nasm else {}), "ninja": "ninja"}
            args = ", ".join("'" + f + "'" for f in flags)
            cross = self.target == WINDOWS_ARM
            native.write_text("[binaries]\n" + "".join(f"{n} = '{self.tools[t].as_posix()}'\n" for n, t in tools.items()) +
                              f"[built-in options]\nc_args = [{args}]\n" +
                              ("[host_machine]\nsystem = 'windows'\ncpu_family = 'aarch64'\ncpu = 'aarch64'\nendian = 'little'\n"
                               if cross else ""), encoding="utf-8")
            self.env["NINJA"] = str(self.tools["ninja"])
            # The library's own build tool runs from its folder (not -I).
            self.run(log, [sys.executable, meson / "meson.py", "setup", b, s, "--cross-file" if cross else "--native-file", native,
                           *self.options(r)], work)
            self.run(log, [self.tools["ninja"], "-C", b, "-j", self.jobs], work)
        for built, lib in r.libs.items():
            shutil.copyfile(b / built, new / "lib" / f"lib{lib}.a")
        for shim in r.shims:
            obj = work / (Path(shim.file).stem + (".obj" if self.windows else ".o"))
            cc = self.tools["g++" if shim.file.endswith(".cc") else "gcc"]
            inc = [f"-I{ {'s': s, 'b': b}[i.partition('/')[0]] / i.partition('/')[2] }" for i in shim.include]
            self.run(log, [cc, "-O2", "-DNDEBUG", "-Wall", *flags, f"-ffile-prefix-map={SHIM.as_posix()}=shim", *self.shim_flags(shim), *inc,
                           "-c", SHIM / shim.file, "-o", obj], work)
            # Apple's ar has no D; ZERO_AR_DATE does the same there.
            self.run(log, [self.tools["ar"], "rcs" if "apple" in self.target else "rcsD", new / "lib" / f"lib{shim.lib}.a", obj], work)
        if self.x64_windows:
            self.check_moves(log, sorted((new / "lib").glob("*.a")))
        elif r.name == "libjxl":
            if (b"__gxx_personality" if self.windows else b"gcc_except_tab") not in (new / "lib" / "libdfv_jxl.a").read_bytes():
                raise Stop("libjxl was built without C++ exceptions after all: memory that runs out would be lost (see _UNIX).")
            if any(b"skcms_Transform" + cpu in p.read_bytes() for p in (new / "lib").glob("*.a") for cpu in (b"Hsw", b"Skx")):
                raise Stop("skcms was built with AVX2 or AVX-512 copies after all, which nothing holds (see _NO_WIDE_SKCMS).")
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
            try:
                work.parent.rmdir()  # only when empty
            except OSError:
                pass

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
    p.add_argument("--tools", default=os.environ.get("DFV_TOOLS"), help="the folder with the build tools (default: DFV_TOOLS)")
    p.add_argument("--perl", help="on Windows: Git's perl.exe")
    p.add_argument("--target", choices=TARGETS, help=f"what to build for, when not this machine: on Windows {WINDOWS_ARM}")
    p.add_argument("--jobs", type=int, default=min(12, os.cpu_count() or 1))
    p.add_argument("--only", nargs="*", metavar="NAME", help="these libraries only (dav1d, libjxl, ..., probe)")
    p.add_argument("--keep", action="store_true", help="keep the build folders (out\\build)")
    p.add_argument("--check", action="store_true", help="build nothing; exit 1 if something is not up to date")
    p.add_argument("--fetch", action="store_true", help="download the archives that are missing")
    p.add_argument("--key", action="store_true", help="build nothing; print one hash of all that is built from")
    a = p.parse_args(argv)
    names = [r.name or "probe" for r in RECIPES]
    for n in a.only or ():
        if n not in names:
            raise Stop(f"No library is named {n}: {', '.join(names)}.")
    sources = load_sources()
    if a.key:
        b, named = Builder(a.tools, a.perl, a.jobs, a.keep, a.target), {s["name"]: (s, None) for s in sources if s["use"] != "read"}
        print(hashlib.sha256("".join(b.key(r, named) for r in RECIPES).encode()).hexdigest())
        return 0
    if a.fetch:
        fetch(sources)
    archives = check_archives(sources)
    b = Builder(a.tools, a.perl, a.jobs, a.keep, a.target)
    stale = 0
    for r in RECIPES:
        name = r.name or "probe"
        if a.only and name not in a.only:
            continue
        dest = b.out / (f'{name}-{archives[name][0]["version"]}' if r.name else name)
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
    return 1 if stale else 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except Stop as e:
        print(f"build_deps: {e}", file=sys.stderr)
        sys.exit(2)
