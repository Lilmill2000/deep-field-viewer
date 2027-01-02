"""The licence texts of everything the native program contains, one plain text file for each system's package:

    python native/third_party/notices.py             # write native/third_party/notices/*.txt again
    python native/third_party/notices.py --check     # fail, in words, if a text is missing, a licence may not be
                                                     # used or a kept file is out of date (nothing is written)
    python native/third_party/notices.py --check --release   # and if anything under [[open]] is not settled

Python 3.11's standard library alone, nothing downloaded. Run it again after a change of native/Cargo.lock,
native/third_party/sources.toml, the Rust toolchain or notices.toml, and after a merge that touches one of them
(a conflict in a kept file: take either side and run it).

What is looked at (docs/PHASE6_DESIGN.md 9.6, P6-R6a):

  crates      what `cargo tree` links for each target, without those that run only while building (build scripts,
              proc macros) or only in tests. Their texts come from their folders in cargo's registry, or, where a
              folder holds none, from the entry in notices.toml that says where the text comes from and why.
  libraries   the C and C++ sources of sources.toml with use = "link", read from the same approved archives that
              build_deps.py builds, and libjpeg-turbo, which a crate brings.
  ported      code written after another program's source, or copied: notices.toml lists it; a comment in our own
              files that speaks of such code, or names a source file that isn't ours, and is not on the list is an error.
  runtime     Rust's standard library, as the toolchain's own notices give it, and the C and C++ compiler's.

The sources of crates and libraries are read too: for other holders, the name of a licence that isn't theirs, whose
code they say they were made from ("adapted from ..."), C code and fonts. What is found is an error until notices.toml
explains it ([[looked_at]]). For a crate it is read once for each version, as that takes long on a PC with a virus
scanner, and kept in notices/seen.json.

Where a crate may be used under one of several licences, the first of PREFER that it holds the text of is chosen:
those that ask for their notice only come first, MIT before all, as most have it; Apache-2.0 comes last of the
usual ones, as it asks for more (NOTICE files, changes marked). Its text is then printed with its copyright line.
"""
import argparse, collections, concurrent.futures, fnmatch, getpass, html, json, os, platform, re, subprocess, sys, tarfile, tomllib
from dataclasses import dataclass, field
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import build_deps as bd                             # noqa: E402

# The packages (docs/PHASE6_DESIGN.md 7.4) and the targets each is built from. macOS' program is one file for both.
PACKAGES = {
    "windows": ("Windows", {"x86_64-pc-windows-gnu": ""}),
    "windows-arm64": ("Windows on Arm", {"aarch64-pc-windows-gnullvm": ""}),
    "linux-x64": ("Linux on x86-64", {"x86_64-unknown-linux-gnu": ""}),
    "linux-arm64": ("Linux on 64-bit Arm", {"aarch64-unknown-linux-gnu": ""}),
    "macos": ("macOS", {"aarch64-apple-darwin": "Apple silicon", "x86_64-apple-darwin": "Intel"}),
}
# The engine for other programs (docs/ENGINE_DESIGN.md 9): what dfv-server and the library `deepfield` are linked from.
# It has no window, so fewer crates. (dfv-server is for Linux only.)
ENGINES = {f"engine-{name}": (title, targets, ("dfv_server", "dfv_lib") if name.startswith("linux") else ("dfv_lib",))
           for name, (title, targets) in PACKAGES.items()}
PREFER = ["MIT", "MIT-0", "Zlib", "BSD-2-Clause", "BSD-3-Clause", "ISC", "BSL-1.0", "0BSD", "Unlicense", "CC0-1.0", "Unicode-3.0",
          "Apache-2.0"]
# These ask for no more than their text and notice in the package, or for nothing. Any other must have a [[kind]] in
# notices.toml that says what it asks and how that is met.
PLAIN = {"MIT", "MIT-0", "Apache-2.0", "BSD-2-Clause", "BSD-3-Clause", "ISC", "Zlib", "Unlicense", "CC0-1.0", "BSL-1.0", "0BSD"}
# Rule 0.6 and 8.1 of the design: nothing with a commercial dual licence, nothing under a copyleft licence alone. Such
# a part passes only when notices.toml has it, by name, under [[looked_at]] or [[ported]] with asks and met.
COPYLEFT = re.compile(r"^(A?GPL|LGPL|MPL|EUPL|CDDL|EPL|OSL|CC-BY-SA|CECILL|QPL|SSPL|BUSL)\b(?!.*WITH)")
COMMERCIAL = re.compile(r"commercial|proprietary", re.I)

# Scripts of our own that comments name and that the public copy of this repository lacks (bench/tools/publish_snapshot.py).
OWN_ELSEWHERE = {"dfv_export.py", "engine_compare.py", "format_check.py", "open_bench.py", "test_coarse_match.py", "test_low_memory_all.py",
                 *(f"test_viewer_{n}.py" for n in ("coarse", "colour", "first_on_screen", "full_screen", "idle", "next", "paging", "placement", "raw",
                                                     "reduced", "start", "status", "view"))}

# What a licence's text says, in lower case with single spaces: how a file is known for what it is, whatever its name.
MARKS = {
    "MIT": ("permission is hereby granted, free of charge, to any person obtaining a copy of this software and associated documentation files",
            "the above copyright notice and this permission notice"),
    "Apache-2.0": ("terms and conditions for use, reproduction, and distribution", "apache license"),
    "Zlib": ("altered source versions must be plainly marked as such",),
    "ISC": ("permission to use, copy, modify, and", "distribute this software for any purpose with or without fee is hereby granted, provided that the above copyright notice"),
    "0BSD": ("distribute this software for any purpose with or without fee is hereby granted. the software is provided",),
    "Unlicense": ("this is free and unencumbered software released into the public domain",),
    "CC0-1.0": ("cc0 1.0 universal",),
    "BSL-1.0": ("boost software license - version 1.0",),
    "Unicode-3.0": ("unicode license v3",),
    "LLVM-exception": ("llvm exceptions to the apache 2.0 license",),
    "MPL-2.0": ("mozilla public license version 2.0", "1. definitions"),
    "CDDL-1.0": ("common development and distribution license (cddl) version 1.0", "covered software"),
    "LGPL-2.1": ("gnu lesser general public license version 2.1", "terms and conditions for copying"),
    "LGPL-3.0": ("gnu lesser general public license version 3",),
    "GPL-2.0": ("gnu general public license version 2", "terms and conditions for copying"),
    "GPL-3.0": ("gnu general public license version 3", "terms and conditions"),
    "OFL-1.1": ("sil open font license version 1.1",),
}
BSD = "redistribution and use in source and binary forms, with or without modification, are permitted"
ENDORSE = re.compile(r"may (not )?be used to endorse|names? of .{0,120}?(must|may) not be used")

TEXT_FILE = re.compile(r"^(licen[cs]es?|copying|copyright|notices?|unlicen[cs]e|patents)([-_. ].*)?$|.*[-_.](licen[cs]e|copying)(\.(txt|md))?$", re.I)
TEXT_FOLDER = re.compile(r"^(licen[cs]es?)$", re.I)
NOT_TEXT = re.compile(r"\.(rs|py|c|h|cc|cpp|js|sh|toml|json|xml|yml|yaml|rtf|png|svg|html|in)$", re.I)
NOT_SHIPPED = {"tests", "test", "test-data", "testdata", "benches", "benchmarks", "examples", "example", "fuzz", "target", ".git", ".github", "docs", "doc"}

# How the sources are read: with another number here, notices/seen.json is made anew.
RULES = 2
SOURCE = re.compile(r"\.(rs|c|h|cc|cpp|hpp|m|s|asm|inc|xml|wgsl|glsl)$", re.I)
C_SOURCE = re.compile(r"\.(c|cc|cpp|m|s|asm)$", re.I)
CARRIED = re.compile(r"\.(ttf|otf|woff2?|icc|icm|dll|lib|a|so|exe|bin|dat)$", re.I)
HOLDER = re.compile(r"(?:copyright\s*(?:\(c\)|\u00a9|:|\d{4})|\(c\)\s*\d{4}|\u00a9\s*\d{4}|SPDX-FileCopyrightText:)", re.I)
# Names of licences that ask for more: (name, words to look for first, which takes no time, and the pattern around them).
WORDS = [(name, hints, re.compile(pattern)) for name, hints, pattern in (
    ("GPL", ("GPL", "General Public"), r"\b(A|L)?GPL(?![A-Za-z])(v?\d[\d.]*)?(-[\d.]+)?(-or-later|-only|\+)?|GNU (Lesser |Library |Affero )?General Public"),
    ("MPL", ("MPL", "Mozilla Public"), r"\bMPL\b|Mozilla Public Licen[cs]e"),
    ("CDDL", ("CDDL", "Common Development"), r"\bCDDL\b|Common Development and Distribution"),
    ("Creative Commons", ("CC-BY", "CC BY", "Creative Commons"), r"\bCC[- ]BY\b|Creative Commons Attribution"),
    ("OFL", ("OFL", "Open Font"), r"\bOFL\b|Open Font Licen[cs]e"),
    ("EPL", ("EPL-", "Eclipse Public"), r"\bEPL-|Eclipse Public"),
    ("commercial", ("ommercial", "roprietary", "COMMERCIAL", "PROPRIETARY"), r"(?i)commercial licen[cs]e|proprietary licen[cs]e|all commercial use"),
)]
# And of the usual ones, which count where the crate or library isn't offered under them (BSD: any of its kinds).
OTHERS = [(name, hints, re.compile(pattern)) for name, hints, pattern in (
    ("MIT", ("MIT", "ermission is hereby granted, free"), r"\bMIT[- ]([Ss]tyle )?[Ll]icen[cs]e|\bunder (the )?MIT\b|Permission is hereby granted, free of charge"),
    ("Apache-2.0", ("Apache",), r"Apache Licen[cs]e|\bApache[- ]2"),
    ("BSD", ("BSD-", "BSD ", "edistribution and use"), r"\bBSD[- ]([Ss]tyle )?[Ll]icen[cs]e|\bBSD-\d|Redistribution and use in source and binary forms"),
    ("Zlib", ("lib licen", "lib Licen", "lib-licen", "lib-Licen", "ltered source versions"), r"\b[Zz]lib[- ][Ll]icen[cs]e|Altered source versions must be"),
    ("ISC", ("ISC", "ermission to use, copy"), r"\bISC[- ][Ll]icen[cs]e|Permission to use, copy, modify, and(/or)? distribute this software for any purpose"),
    ("BSL-1.0", ("Boost Software",), r"Boost Software Licen[cs]e"),
    ("PSF-2.0", ("PSF", "Python Software"), r"\bPSF\b|Python Software Foundation"),
)]
# "Adapted from ...": the words that say so (between two of them the line may end), and what has to follow them in the same
# sentence: a place on the web, a source file that the component doesn't hold, a known name, somebody's code. (Not: places
# that hold specifications, and Rust's own library, whose texts every program has.)
GAP = r"[\s*/;#!]+"
MADE = ("adapted", "modified", "ported", "copied", "taken", "borrowed", "gotten", "lifted", "translated", "derived", "stolen", "converted", "transcribed",
        "extracted", "reproduced", "pulled", "forked", "comes", "originates", "written", "rewritten", "based")
OF = ("port", "fork", "rewrite", "translation", "adaptation", "derivative", "reimplementation", "re-implementation", "modified copy", "changed copy", "patched copy")
FROM = re.compile(rf"(?:(?:{'|'.join(w[1:] for w in MADE)}){GAP}(?:\w+{GAP}){{0,3}}?(?:from|after|on|upon)|(?:{'|'.join(w[1:] for w in OF)}){GAP}of|"
                  rf"nspired{GAP}by|ourtesy{GAP}of|redits?{GAP}to)\b")
# (Looking for each word first, without its first letter, which may be a capital, takes a tenth of the time.)
STEMS = (*(w[1:] + end for w in (*MADE, *OF) for end in (" ", "\n")), "nspired", "ourtesy", "redit")
FOREIGN = r"(?<![\w.])[\w+-]{3,}\.(?:c|cc|cpp|cxx|h|hh|hpp|asm|S|pyx?|js|java|go|rs|pas|m4)\b(?!\()"
SOMEBODYS = re.compile(r"https?://(?!(?:[\w.]+\.)?(?:rust-lang\.\w+|wikipedia\.org|ietf\.org|w3\.org|w3c\.github\.io|unicode\.org|"
                       r"(?:learn|docs)\.microsoft\.com|developer\.apple\.com)|github\.com/rust-lang/rust/)|(?<!//)\bwww\.\w|\b[Ll]ib(?!c\b|m\b|core\b|std\b|rar|ert)[a-z]\w{2,}|"
                       r"\b(?:stb|zlib|miniz|zstd|lz4|snappy|simde|sse2neon|bytemuck|tokio|itertools|musl|glibc|gcc|GCC|LLVM|[Ll]inux|Boost|X11|OpenSSL|OpenEXR|"
                       r"[Pp]illow|numpy|[Ss]tack ?[Oo]verflow|MIT|Apache|BSD|GPL|public domain)\b|"
                       r"\b(?!Rust['\u2019])[A-Z][\w.]+(?: [A-Z][\w.]*)*(?:'s?|\u2019s?) (?:\w+ ){0,3}?(?:code|source|implementation|library|package|crate|tables?|routines?|macros?|version|"
                       r"functions?|decoder|encoder|reader|writer)\b|\bcode (?:written )?by\b|\b(?:the )?`\w[\w-]*` crate")

# Comments of our own that speak of another program's code, and the programs whose names count. A source file in a comment
# that isn't ours counts too: for the program that it is known to be of, else for the one named beside it.
PORTED = re.compile(r"(?i)\b(ported|(?<!re)port of|copied from|transcribed|translat(ed|ion) (from|of)|written from|taken over from|step for step|line for line|"
                    r"based (up)?on|(adapted|modified|derived|borrowed|lifted) from|(re)?written (\w+ ){0,4}after|(after|following) [\w-]+(?='s\b)|after \S+ (own )?(source|code)|(from|in) \S+ (own )?source|"
                    r"(?<=\w)['\u2019]s (own )?(\w+ ){0,3}(arithmetic|algorithm|fractions|formula|method))\b")
PROGRAMS = {
    "libvips": r"libvips|\bvips\b", "Little CMS": r"little ?cms|lcms|\bcms\w+\.c\b", "libnsgif": r"nsgif", "libwebp": r"libwebp|\b(demux|anim_decode)\.c\b",
    "Pillow": r"\bpillow\b|\bPIL\b|ImagePlugin|\b(Pcx|Gif|TgaRle|Raw|Bcn)Decode\.c\b|\bConvert\.c\b",
    "imagecodecs": r"imagecodecs|\bwic\.cpp|\b(bmp|tga)\.c\b", "tifffile": r"tifffile", "qoi.h": r"qoi\.h|phoboslab", "bcdec": r"bcdec",
    "CFITSIO": r"cfitsio|ricecomp|imcomp", "libtiff": r"libtiff|tif_\w+\.c", "rgbe.c": r"rgbe\.c", "libjpeg": r"libjpeg|\bj[cdf]\w{4,6}\.c", "libheif": r"libheif",
    "LibRaw": r"libraw", "RawSpeed": r"rawspeed", "dcraw": r"dcraw", "darktable": r"darktable", "RawTherapee": r"rawtherapee", "FFmpeg": r"ffmpeg|libav(codec|format|util)",
    "Qt": r"\bqt\b|\bqt'?s\b", "ImageMagick": r"imagemagick", "GraphicsMagick": r"graphicsmagick", "GIMP": r"\bgimp\b", "Krita": r"\bkrita\b", "jxrlib": r"jxrlib",
    "CharLS": r"charls", "OpenJPEG": r"openjpeg|\b(ht_dec|color)\.c\b", "OpenJPH": r"openjph", "Chromium": r"chromium|\bskia\b", "Mozilla": r"mozilla|firefox",
    "Ghostscript": r"ghostscript", "poppler": r"poppler", "OpenCV": r"opencv", "NumPy": r"\bnumpy\b|\bcompiled_base\.c\b", "SciPy": r"scipy", "astropy": r"astropy",
    "CPython": r"cpython|\bntpath\.py|\b\w+object\.c\b|\bfractions\.py", "x265": r"x265", "libde265": r"libde265", "libaom": r"libaom", "dav1d": r"dav1d",
    "libavif": r"libavif", "libjxl": r"libjxl|\benc_frame\.cc", "libpng": r"libpng|\bpng\.c\b", "OpenEXR": r"openexr|\binternal_validate\.c", "zlib": r"\bzlib|libdeflate|miniz",
    "stb": r"\bstb\b|stb_image", "giflib": r"giflib", "librsvg": r"librsvg", "exiftool": r"exiftool", "Exiv2": r"exiv2|libexif", "winit": r"\bwinit\b", "Wine": r"\bwine\b|reactos",
    "Linux": r"\blinux kernel\b|\bxnu\b",
}

# The crates in the standard library's folder that are not linked into a program made with it.
STD_NOT_LINKED = {"getopts", "literal_escaper", "panic_abort", "proc_macro", "profiler_builtins", "rustc_literal_escaper", "sysroot", "test",
                  "std_workspace_alloc", "std_workspace_core", "std_workspace_std", "rustc_std_workspace_alloc", "rustc_std_workspace_core",
                  "rustc_std_workspace_std"}
STD_OWN = {"alloc", "core", "panic_unwind", "std", "std_detect", "unwind", "compiler_builtins"}


# Our own packages. (Not all of the workspace: cargo counts the changed crates in dfv_engine/vendor to it.)
OWN = {"dfv_core", "dfv_engine", "dfv_jobs", "dfv_app", "dfv_server", "dfv_lib", "dfv_thumbs"}


class Stop(Exception):
    """What this can't go on without; the words are the whole answer."""


def squeeze(text):
    return " ".join(text.split())


def tidy(text):
    lines = [line.rstrip() for line in text.replace("\r\n", "\n").replace("\r", "\n").lstrip("\ufeff").replace("\f", "").split("\n")]
    while lines and not lines[0]:
        lines.pop(0)
    while lines and not lines[-1]:
        lines.pop()
    return "\n".join(lines)


def kinds(text):
    """The licences whose own words are in this text."""
    x = squeeze(re.sub(r"^[\s/*;#>|]+", "", text, flags=re.M)).lower().replace("\u201c", '"').replace("\u201d", '"')
    x = re.sub(r"[*_`#]", "", x)
    found = {name for name, marks in MARKS.items() if all(m in x for m in marks)}
    if BSD in x:
        found.add("BSD-3-Clause" if ENDORSE.search(x) else "BSD-2-Clause")
    return found


def read_text(path):
    data = path.read_bytes()
    try:
        return data.decode("utf-8")
    except UnicodeDecodeError:
        return data.decode("latin-1")


# --- SPDX expressions -------------------------------------------------------------------------------------------------

def alternatives(expression):
    """"MIT OR Apache-2.0" -> [("MIT",), ("Apache-2.0",)]; "A AND (B OR C)" -> [("A", "B"), ("A", "C")]."""
    words = re.findall(r"[()]|[^\s()/]+|/", expression)
    at = 0

    def one():
        nonlocal at
        if at >= len(words) or words[at] in (")", "/", "OR", "AND", "WITH"):
            raise Stop(f'"{expression}" is not a licence expression')
        word = words[at]
        at += 1
        if word == "(":
            inner = either()
            if at >= len(words) or words[at] != ")":
                raise Stop(f'"{expression}" is not a licence expression')
            at += 1
            return inner
        if at + 1 < len(words) and words[at] == "WITH":
            word += " WITH " + words[at + 1]
            at += 2
        return [(word,)]

    def both():
        nonlocal at
        out = one()
        while at < len(words) and words[at] == "AND":
            at += 1
            right = one()
            out = [tuple(dict.fromkeys(a + b)) for a in out for b in right]
        return out

    def either():
        nonlocal at
        out = both()
        while at < len(words) and words[at] in ("OR", "/"):
            at += 1
            out += both()
        return out

    result = either()
    if at != len(words):
        raise Stop(f'"{expression}" is not a licence expression')
    return result


def needs(licence):
    """The texts one licence of an expression asks for, as `kinds` names them."""
    base, _, exception = licence.partition(" WITH ")
    base = re.sub(r"(-or-later|-only|\+)$", "", base)
    return {base, exception} if exception else {base}


# --- what is found ----------------------------------------------------------------------------------------------------

@dataclass
class Part:
    group: str
    name: str
    version: str
    licence: str                                    # the one it is used under
    declared: str = ""                              # what it offers, where that is more
    page: str = ""
    notes: list = field(default_factory=list)
    texts: list = field(default_factory=list)       # (what it is, text)

    def key(self):
        return self.group, self.name.lower(), self.version


class Notices:
    def __init__(self, native, archives, toolchain):
        self.native = native
        self.third = native / "third_party"
        self.kept = self.third / "notices"
        self.archives = archives
        self.toolchain = toolchain
        self.problems, self.opens, self.warnings = [], [], []
        with open(self.third / "notices.toml", "rb") as f:
            self.table = tomllib.load(f)
        for name in ("text", "looked_at", "library", "ported", "runtime", "kind", "open", "not_ported"):
            self.table.setdefault(name, [])
        self.seen_path = self.kept / "seen.json"
        try:
            self.seen = json.loads(self.seen_path.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            self.seen = {}
        if self.seen.get("rules") != RULES:
            self.seen = {}
        self.seen_now = {"rules": RULES}

    def problem(self, words):
        if words not in self.problems:
            self.problems.append(words)

    # Cargo.

    def cargo(self, program, *args):
        line = [program, *([f"+{self.toolchain}"] if self.toolchain else []), *args]
        try:
            r = subprocess.run(line, cwd=self.native, capture_output=True, stdin=subprocess.DEVNULL, timeout=300)
        except FileNotFoundError:
            raise Stop(f"{program} is not on this PC's PATH: the crates can't be listed without it") from None
        if r.returncode:
            raise Stop(f"`{' '.join(line)}` failed (exit code {r.returncode}):\n{r.stderr.decode('utf-8', 'replace').strip()}")
        return r.stdout.decode("utf-8")

    def read_crates(self):
        targets = [t for _, ts in PACKAGES.values() for t in ts]
        meta = json.loads(self.cargo("cargo", "metadata", "--offline", "--locked", "--format-version", "1",
                                     *(x for t in targets for x in ("--filter-platform", t))))
        # Of a crate that is here twice our own changed copy: a tool of the tests (resvg) brings the other one.
        self.crates = {(p["name"], p["version"]): p for p in sorted(meta["packages"], key=lambda p: not p["source"])}
        # (The Explorer's DLL is in the Windows packages. Elsewhere it links nothing.)
        self.linked = {t: self.links(t, "dfv_app", "dfv_thumbs") for t in targets}
        self.engine_linked = {t: self.links(t, *of) for _, ts, of in ENGINES.values() for t in ts}

    def links(self, target, *packages):
        """What is linked into these packages of ours for a target: [(crate, version)]."""
        tree = self.cargo("cargo", "tree", "--offline", "--locked", "--target", target, "-e", "normal,no-proc-macro",
                          *(x for p in packages for x in ("-p", p)), "--prefix", "none", "--no-dedupe", "-f", "{p}")
        found = {(n, v) for n, v in re.findall(r"^(\S+) v(\S+)", tree, re.M)}
        if not found:
            raise Stop(f"cargo tree names no crate for {target}")
        return sorted(c for c in found if c[0] not in OWN)

    # A crate's texts.

    def texts_of(self, folder, extra=None):
        """Every licence, copying, copyright, notice and patents file of a crate -> its text."""
        found = {}
        for where, folders, files in os.walk(folder):
            folders[:] = sorted(f for f in folders if f.lower() not in NOT_SHIPPED)
            inside = TEXT_FOLDER.match(Path(where).name) and Path(where) != folder
            for f in sorted(files):
                path = Path(where) / f
                if (inside or TEXT_FILE.match(f)) and not NOT_TEXT.search(f) or extra and path == folder / extra:
                    found[path.relative_to(folder).as_posix()] = tidy(read_text(path))
        return found

    def record(self, name, version):
        """The entry of notices.toml that gives a crate its text."""
        for t in self.table["text"]:
            if any(fnmatch.fnmatch(name, c) for c in t["crates"]) and version not in t.get("not_versions", ()):
                return t

    def kept_text(self, name):
        path = self.native / name[5:] if name.startswith("repo:") else self.kept / "texts" / name
        try:
            return tidy(read_text(path))
        except OSError:
            self.problem(f"the text native/{path.relative_to(self.native).as_posix()}, which notices.toml names, is missing")
            return ""

    def crate(self, name, version):
        p = self.crates[name, version]
        folder = Path(p["manifest_path"]).parent
        who = f"{name} {version}"
        part = Part("crate", name, version, "", page=p.get("repository") or p.get("homepage") or f"https://crates.io/crates/{name}")
        declared = p.get("license") or ""
        libraries = [x for x in self.table["library"] if x.get("crate") == name]
        files = self.texts_of(folder, p.get("license_file"))
        for lib in libraries:                       # (printed with the library)
            files = {f: x for f, x in files.items() if not f.startswith(lib["folder"] + "/")}
        about = {f: kinds(x) for f, x in files.items()}
        record = self.record(name, version)
        if not declared and not (record and record.get("licence")):
            return self.problem(f"{who}: its Cargo.toml names no licence")
        try:
            choices = alternatives(record["licence"] if record and record.get("licence") else declared)
            offered = {n for a in alternatives(declared) for l in a for n in needs(l)} if declared else set()
        except Stop as e:
            return self.problem(f"{who}: {e}")
        here = set().union(*about.values()) if about else set()

        def rank(a):
            return max(PREFER.index(l) if l in PREFER else len(PREFER) + bool(COPYLEFT.match(l)) for l in a)

        choices.sort(key=lambda a: (rank(a), a))
        best = next((a for a in choices if all(needs(l) <= here for l in a)), None)
        if best is None:
            best = choices[0]
            missing = " and ".join(sorted(n for l in best for n in needs(l) if n not in here))
            if not record:
                held = f"; it holds {', '.join(sorted(files))}" if files else ""
                return self.problem(f"{who}: no text of its licence ({missing}) in its folder{held}. Add a [[text]] for it to notices.toml, "
                                    f"with the text, where it comes from and why")
        if COMMERCIAL.search(declared):
            self.problem(f"{who}: it is offered under {declared}: rule 0.6 and SignPath's terms allow no commercial licence, a dual one included")
        elif declared and best not in alternatives(declared):
            self.problem(f"{who}: notices.toml uses it under {' AND '.join(best)}, and it is offered under {declared}")
        part.licence = " AND ".join(best)
        chosen = {n for l in best for n in needs(l)}
        part.declared = declared if squeeze(declared) != part.licence else ""
        for f, x in files.items():
            if about[f] and about[f] <= offered and not about[f] & chosen:
                continue                            # the text of a licence that was not chosen
            part.texts.append((f, x))
        if record and not chosen <= here:
            text = self.kept_text(record["file"])
            if "{authors}" in text:
                text = text.replace("{authors}", record.get("holders") or ", ".join(re.sub(r"\s*<[^>]*>", "", a) for a in p["authors"]))
            if not chosen - here <= kinds(text):
                self.problem(f"{who}: notices/texts/{record['file']} is not the text of {', '.join(sorted(chosen - here))}")
            part.texts.append((f"{record['from']}", text))
            part.notes.append(f"Its package holds no text of its licence. {record['why']}")
        for l in best:
            self.allowed(who, name, l)
        if "MIT" in best and not any(HOLDER.search(x) for f, x in part.texts if "MIT" in kinds(x)):
            authors = ", ".join(re.sub(r"\s*<[^>]*>", "", a) for a in p["authors"])
            part.notes.append("Its MIT text names no holder" + (f". Authors, as its Cargo.toml has them: {authors}." if authors else
                                                                ", and its Cargo.toml no author."))
        if not p["source"]:
            part.notes.append(f"Changed for this program: the changes are listed in native/{Path(os.path.relpath(folder, self.native)).as_posix()}/Cargo.toml.")
        self.look(part, name, version, folder, not p["source"], libraries, offered | chosen)
        return part

    # What its sources say.

    def look(self, part, name, version, folder, always, libraries, offered):
        who = f"{name} {version}"
        found = None if always else self.seen.get(who)
        if found is None:
            found = self.scan(folder, [x["folder"] for x in libraries], offered)
        if not always:
            self.seen_now[who] = found
        held = squeeze(" ".join(x for _, x in part.texts)).lower()
        more = merged(found.get("holders", []), held)
        self.explain(part, who, "crate", name, found)
        if more:
            part.notes.append("Its source files also name: " + "; ".join(more) + ".")

    def explain(self, part, who, kind, name, found):
        """What the sources of a crate or library (`kind`) say, as [[looked_at]] explains it; the rest is an error."""
        said = {f"{w} in {f}": f"its sources hold {w} ({f}), which its licence files don't speak of" for w, files in found.get("words", {}).items() for f in files}
        said |= {"file " + f: f"its sources hold file {f}, which its licence files don't speak of" for f in found.get("carried", ())}
        said |= {"from " + f: "a comment says that its code is another's (" + f.replace(": ", ': "', 1) + '")' for f in found.get("from", ())}
        if found.get("c"):
            said["C code"] = f"its sources hold C code ({found['c']}), which its licence files don't speak of"
        for x in self.table["looked_at"]:
            if not fnmatch.fnmatchcase(name, x.get(kind, "")):
                continue
            hit = {w for w in said if any(fnmatch.fnmatchcase(w, pattern) for pattern in x["words"])}
            if not hit:
                continue
            for w in hit:
                del said[w]
            if x.get("licence"):
                self.allowed(who, name, x["licence"])
                if x["licence"] not in part.licence.split(" AND "):
                    part.licence += f" AND {x['licence']}"
                part.notes.append(f"{x['part']}: {x['licence']}." + (f" {x['say']}" if x.get("say") else "") +
                                  (f" What that asks: {x['asks']} How it is met: {x['met']}" if x.get("asks") else ""))
                own = Part("", "", "", x["licence"])
                for t in x["texts"]:
                    text = self.kept_text(t)
                    if "{authors}" in text:
                        text = text.replace("{authors}", x["holders"])
                    own.texts.append((x["part"], text))
                self.texts_fit(f"{who}, {x['part']}", own)
                part.texts += own.texts
            elif x.get("say"):
                part.notes.append(x["say"])
            elif not x.get("why"):
                self.problem(f"{who}: its [[looked_at]] for {', '.join(x['words'])} has neither licence nor say nor why")
        for w in sorted(said):
            self.problem(f"{who}: {said[w]}. Look at it and add a [[looked_at]] to notices.toml")

    def scan(self, folder, skip, offered):
        """Holders named in comments, C code and carried files, and what `told` finds, of what is compiled."""
        paths, out, own = [], {"holders": set(), "words": {}, "from": [], "carried": [], "c": ""}, set()
        for where, folders, files in os.walk(folder):
            rel = Path(where).relative_to(folder).as_posix()
            own.update(f.lower() for f in files)
            folders[:] = sorted(f for f in folders if f.lower() not in NOT_SHIPPED and (f if rel == "." else f"{rel}/{f}") not in skip)
            for f in sorted(files):
                name = f if rel == "." else f"{rel}/{f}"
                if CARRIED.search(f) and not TEXT_FILE.match(f):
                    out["carried"].append(name)
                elif rel == "." and f.lower() == "readme.md" or SOURCE.search(f) and name != "build.rs" and not re.search(r"(^|/|_)tests?\.rs$", name):
                    paths.append((name, Path(where) / f))
                    if C_SOURCE.search(f) and not out["c"]:
                        out["c"] = name

        with concurrent.futures.ThreadPoolExecutor(4) as pool:
            for (name, _), text in zip(paths, pool.map(lambda x: x[1].read_bytes().decode("utf-8", "replace"), paths)):
                told(name, text, own, offered, out)
                if name.lower() == "readme.md" or not any(h in text for h in ("opyright", "OPYRIGHT", "(c)", "(C)", "\u00a9")):
                    continue
                for line in text.splitlines():
                    if HOLDER.search(line) and (name.endswith(".xml") or re.match(r"\s*(//|/\*|\*|;|#|@)", line)):
                        who = holder(line)
                        if who:
                            out["holders"].add(who)
        out["holders"] = sorted(out["holders"], key=lambda h: (h.lower(), h))
        return {k: v for k, v in out.items() if v}

    # Rules.

    def allowed(self, who, name, licence, explained=False):
        if COMMERCIAL.search(licence):
            return self.problem(f"{who}: {licence}: rule 0.6 and SignPath's terms allow no commercial licence, a dual one included")
        if COPYLEFT.match(licence):
            if not explained and not any(fnmatch.fnmatch(name, x.get("crate", x.get("library", ""))) and x.get("licence") == licence for x in self.table["looked_at"]):
                return self.problem(f"{who}: {licence} is a copyleft licence and no other is offered: rule 0.6 of the design doesn't allow it "
                                    f"(a [[looked_at]] in notices.toml must say what it asks and how that is met)")
        if licence not in PLAIN and not any(k["licence"] == licence for k in self.table["kind"]):
            self.problem(f"{who}: {licence} is not among the licences looked at: add a [[kind]] to notices.toml that says what it asks and how that is met")

    # The C and C++ libraries.

    def read_libraries(self):
        try:
            sources = bd.load_sources(self.third / "sources.toml")
            archives = bd.check_archives([s for s in sources if s["use"] == "link"], self.archives)
        except bd.Stop as e:
            raise Stop(str(e)) from None
        table = {x["name"]: x for x in self.table["library"]}
        for name in archives:
            if name not in table:
                self.problem(f"{name} {archives[name][0]['version']}: sources.toml links it and notices.toml has no [[library]] for it")
        for name, x in table.items():
            if "crate" not in x and name not in archives:
                self.problem(f"{name}: notices.toml has a [[library]] for it and sources.toml doesn't link it")
        self.recipes(table)
        self.library_parts = {}
        work = {name: x for name, x in table.items() if name in archives or "crate" in x}
        with concurrent.futures.ThreadPoolExecutor(4) as pool:
            jobs = {name: pool.submit(self.library, x, archives.get(name)) for name, x in work.items()}
            for name, job in jobs.items():
                self.library_parts[name] = job.result()

    def recipes(self, table):
        """Every licence file that build_deps.py keeps of a library is printed, or notices.toml says why not."""
        for r in bd.RECIPES:
            for f in (*r.licences, *r.own_licence):
                name, rest = r.name, f
                for sub, folder in r.submodules.items():
                    if f.startswith(folder + "/"):
                        name, rest = sub, f[len(folder) + 1:]
                x = table.get(name, {})
                if x and rest not in x["texts"] and rest not in x.get("comments", ()) and rest not in x.get("unused", {}):
                    self.problem(f"{name}: build_deps.py keeps {f}, which notices.toml neither prints nor calls unused")

    def library(self, x, archive):
        part = Part("library", x["name"], "", x["licence"], x.get("declared", ""), x["page"], [x["use"]])
        offered = {n for l in (x["licence"], x.get("declared", x["licence"])) for a in alternatives(l) for l in a for n in needs(l)}
        compiled = re.compile(x["compiled"])
        files, lines, found, own, later = {}, {}, {"words": {}, "from": []}, set(), []

        def take(name, read):
            if name in x["texts"] or name in x.get("comments", ()) or name == x.get("version_from"):
                files[name] = read()
            if compiled.search(name) and SOURCE.search(name):
                text = files.get(name) or read()
                later.append((name, text))          # (which files it holds is known at the end)
                # (A line may be broken before the name.)
                for line in re.sub(r",\r?\n[ ;*/]+(?=[A-Z])(?!Copyright)", ", ", text[:20000]).splitlines():
                    if HOLDER.search(line) and re.match(r"\s*(//|/\*|\*|;|#|@|copyright)", line, re.I):
                        who = holder(line)
                        if who:
                            lines.setdefault(who, name)

        if archive:
            source, path = archive
            part.version = source["version"][:12] if re.fullmatch(r"[0-9a-f]{40}", source["version"]) else source["version"]
            with tarfile.open(path) as t:
                for m in t:
                    if m.isfile():
                        own.add(m.name.rpartition("/")[2].lower())
                        take(m.name.partition("/")[2], lambda m=m: t.extractfile(m).read().decode("utf-8", "replace"))
        else:
            crate = next((c for c in self.crates if c[0] == x["crate"]), None)
            if not crate:
                return None
            folder = Path(self.crates[crate]["manifest_path"]).parent / x["folder"]
            for p in sorted(folder.rglob("*")):
                name = p.relative_to(folder).as_posix()
                own.add(p.name.lower())
                if p.is_file() and (compiled.search(name) or name in x["texts"] or name in x.get("comments", ()) or name == x["version_from"]):
                    take(name, lambda p=p: read_text(p))
            part.version = re.search(x["version_is"], files[x["version_from"]])[1]
        for name, text in later:
            told(name, text, own, offered, found)
        who = f"{part.name} {part.version}"
        for f in (*x["texts"], *x.get("comments", ())):
            if f not in files:
                self.problem(f"{who}: its source holds no {f}, whose text notices.toml says is printed")
                continue
            text = files[f] if f in x["texts"] else opening_comment(files[f])
            if f in x.get("cut", {}):               # a file that holds more than the licence
                start, end = x["cut"][f]
                at = text.rfind("\n" + start)
                until = text.find("\n" + end, at + 1)
                if at < 0 or until < 0:
                    self.problem(f"{who}: {f} no longer has the part from {start} to {end} that notices.toml names")
                    continue
                text = text[at:until]
            part.texts.append((f, tidy(text)))
        self.texts_fit(who, part)
        for l in (l for a in alternatives(part.licence) for l in a):
            self.allowed(who, part.name, l)
        self.explain(part, who, "library", part.name, found)
        held = squeeze(" ".join(t for _, t in part.texts)).lower()
        more = merged(lines, held)
        if more:
            part.notes.append("Holders named in its source files: " + "; ".join(more) + ".")
        return part

    def texts_fit(self, who, part):
        """The licences a part is listed under have their texts, where `kinds` knows them."""
        have = set().union(*(kinds(x) for _, x in part.texts)) if part.texts else set()
        for l in (l for a in alternatives(part.licence) for l in a):
            for n in needs(l):
                if n in {*MARKS, "BSD-2-Clause", "BSD-3-Clause"} and n not in have:
                    self.problem(f"{who}: no text of {n} among those printed for it")
        if not part.texts:
            self.problem(f"{who}: no licence text")

    # Code written after another's, and the compilers' own libraries.

    def read_ported(self):
        self.ported_parts = []
        for x in self.table["ported"]:
            part = Part("ported", x["name"], x["version"], x["licence"], page=x["page"], notes=[x["use"]])
            files = [f for g in x["files"] for f in self.native.glob(g)]
            for g in x["files"]:
                if not any(self.native.glob(g)):
                    self.problem(f"{x['name']}: notices.toml says it was ported into native/{g}, which is not there")
            if not files:
                continue
            part.notes.append("In " + ", ".join(sorted("native/" + g for g in x["files"])) + ".")
            if x.get("asks"):
                part.notes.append(f"What its licence asks: {x['asks']} How it is met: {x['met']}")
            for t in x["texts"]:
                part.texts.append((Path(t).stem, self.kept_text(t)))
            self.texts_fit(part.name, part)
            for l in (l for a in alternatives(part.licence) for l in a):
                self.allowed(part.name, part.name, l, explained=bool(x.get("asks")))
            self.ported_parts.append(part)
        self.own_sources()

    def own_sources(self):
        """Comments of our own that speak of another program's code: each file has to be on the list of [[ported]]."""
        listed, excused = {}, {}
        for x in self.table["ported"]:
            for g in x["files"]:
                for f in self.native.glob(g):
                    listed.setdefault(f, set()).update((x["name"], *x.get("covers", ())))
        for x in self.table["not_ported"]:
            for f in x.get("files", (x.get("file"),)):
                if not (self.native / f).is_file():
                    self.problem(f"notices.toml's [[not_ported]] names native/{f}, which is not there")
                excused.setdefault(self.native / f, set()).update(x.get("names", ()))
        # The names of our own source files (of the Python program's and the tests', too: this script's own copy has them).
        ours = {f.name.lower() for root in (self.native, HERE.parents[1]) for g in ("*.*", "src/**/*.*", "dfv_engine/**/*.*", "dfv_[ajlst]*/**/*.*", "third_party/*.py", "ci/*.*",
                "third_party/shim/*.*", "bench/**/*.*", "packaging/*.*", "tests*/*.py") for f in root.glob(g)}
        ours |= OWN_ELSEWHERE
        foreign = re.compile(FOREIGN.replace("|rs|", "|").replace("|h|hh|hpp|", "|"))
        for root in ("src", *(f"{crate}/src" for crate in sorted(OWN - {"dfv_core"})), "third_party/shim"):
            for path in sorted((self.native / root).rglob("*")):
                if path.suffix not in (".rs", ".c", ".cc", ".h") or re.search(r"tests?(\.rs$|[\\/])", path.name):
                    continue
                name = path.relative_to(self.native).as_posix()
                known = listed.get(path, set()) | excused.get(path, set())
                text = path.read_text(encoding="utf-8")
                said = "\n".join(re.sub(r"^\s*(//[/!]?|\*|/\*)\s?", "", l) if re.match(r"\s*(//|/\*|\*(\s|/|$))", l) else l.partition(" // ")[2] + "\n" for l in text.splitlines())

                def near(m):                        # what stands around it, in the same comment
                    before = squeeze(said[:m.start()].rpartition("\n\n")[2])[-80:]
                    return f"{before} {m[0]} {squeeze(said[m.end():].partition(chr(10) * 2)[0])[:120]}"

                def missing(program, words):
                    self.problem(f"native/{name}: a comment speaks of code from {program} (\"...{words}...\"), and notices.toml has no "
                                 f"[[ported]] of it for this file (or [[not_ported]], if it is not so)")

                for m in PORTED.finditer(said):
                    for program, pattern in PROGRAMS.items():
                        if program not in known and re.search(pattern, near(m), re.I):
                            missing(program, near(m))
                for m in foreign.finditer(said):
                    if m[0].lower() in ours or m[0] in known:
                        continue
                    of = [p for p, pattern in PROGRAMS.items() if re.search(pattern, m[0], re.I)] or \
                         [p for p, pattern in PROGRAMS.items() if re.search(pattern, near(m), re.I)] or [m[0]]
                    if not known & set(of):
                        missing(of[0], near(m))
                for line in text.splitlines():
                    if re.match(r"\s*(//|/\*|\*(\s|/|$))", line) and (re.search(r"copyright\s*(\(c\)|\u00a9|\d{4})|SPDX-", line, re.I) or any(w[2].search(line) for w in WORDS[:2])):
                        if path not in listed and path not in excused:
                            self.problem(f"native/{name}: \"{squeeze(line)[:100]}\" names a holder or a licence, and notices.toml has no [[ported]] for this file")

    def read_runtime(self):
        root = Path(self.cargo("rustc", "--print", "sysroot").strip())
        version = re.match(r"rustc (\S+)", self.cargo("rustc", "--version"))[1]
        docs = root / "share" / "doc" / "rust"
        try:
            library = (docs / "COPYRIGHT-library.html").read_text(encoding="utf-8")
            texts = {n: tidy(read_text(docs / "licenses" / f"{n}.txt")) for n in ("MIT", "Apache-2.0", "LLVM-exception", "Unicode-3.0")}
        except OSError as e:
            raise Stop(f"Rust {version} came without its own notices ({Path(str(e.filename)).name}): its standard library's texts are read from "
                       f"them. They are in the component rustc, under share/doc/rust") from None
        std = Part("runtime", "Rust's standard library", version, "MIT AND Unicode-3.0 AND Apache-2.0 WITH LLVM-exception",
                   "(MIT OR Apache-2.0) AND Unicode-3.0 AND Apache-2.0 WITH LLVM-exception", "https://github.com/rust-lang/rust",
                   ["In every program made with Rust. Its parts, as the toolchain's own notices list them:"])
        start = library.index('<h2 id="in-tree-files"')
        for box in library[start:library.index('<h2 id="out-of-tree-dependencies"')].split("<div style")[1:]:
            where = re.search(r"<code>(.*?)</code>", box)
            licence = html.unescape(re.search(r"License:</b> (.*?)</p>", box)[1])
            who = [html.unescape(c) for c in re.findall(r"Copyright:</b> (.*?)</p>", box)]
            if where and re.search(r"fuchsia|hermit|solid|windows\.rs$", where[1]):
                continue                            # (another system's)
            name = "all other files" if where and where[1] == "." else where[1] if where else "compiler_builtins (from LLVM's compiler-rt)"
            if name != "mod.rs":
                std.notes.append(f"- {name}: {licence}: {'; '.join(who)}")
            for a in alternatives(licence):
                for l in a:
                    self.allowed(f"Rust {version}, {name}", "std", l)
                    if l not in ("MIT", "Apache-2.0", "Unicode-3.0", "Apache-2.0 WITH LLVM-exception"):
                        self.problem(f"Rust {version}: {name} is under {l}, which notices.py doesn't print the text of")
        mit = re.sub(r"Copyright \(c\) <year> <copyright holders>", "Copyright (c) The Rust Project Developers (see https://thanks.rust-lang.org)", texts["MIT"])
        std.texts = [("MIT", mit), ("Unicode-3.0", texts["Unicode-3.0"]), ("Apache-2.0", texts["Apache-2.0"]), ("LLVM-exception", texts["LLVM-exception"])]
        self.texts_fit(f"Rust {version}", std)

        # The crates it is made of. They are the same for every processor, so a target that isn't installed is read from
        # another of its system.
        names, versions = {}, {}
        folders = {t: f for _, ts in PACKAGES.values() for t in ts if (f := root / "lib" / "rustlib" / t / "lib").is_dir()}
        for f in folders.values():
            for lib in f.glob("lib*.rlib"):
                name = re.match(r"lib(.+?)(-[0-9a-f]+)?\.rlib$", lib.name)[1]
                if name in STD_NOT_LINKED or name in STD_OWN:
                    continue
                names.setdefault(name, set()).add(f.parent.name)
                if name not in versions:
                    m = re.search(rf"\b{name.replace('_', '[-_]')}-(\d+\.\d+\.\d+)[\\/]src".encode(), lib.read_bytes())
                    if m:
                        versions[name] = m[1].decode()
        whole = None
        self.runtime_parts = {t: [std] for _, ts in PACKAGES.values() for t in ts}
        read_from = {}
        for t in self.runtime_parts:
            system = t.split("-", 1)[1].removesuffix("llvm")        # (Windows' two GNU targets have the same crates.)
            read_from[t] = t if t in folders else next((o for o in folders if o.endswith(system)), None)
            if not read_from[t]:
                self.problem(f"Rust {version}'s standard library for {t} is not on this PC: what it is made of can't be read (rustup target add {t})")
        for name in sorted(names):
            crate = name.replace("_", "-")
            entry = "(" + crate.replace("-", "[-_]") + r")-(\d[^<\s]*)"
            page = library
            if not re.search("\U0001f4e6 " + entry, page):
                whole = whole or (docs / "COPYRIGHT.html").read_text(encoding="utf-8")
                page = whole
            entries = {m[2]: (m[1], m.end()) for m in re.finditer("\U0001f4e6 " + entry, page)}
            has = versions.get(name)
            if not entries:
                self.problem(f"{crate} {has or ''}, inside Rust {version}'s standard library: the toolchain's own notices hold no text for it")
                continue
            shown = has if has in entries else sorted(entries, key=lambda v: [int(n) for n in re.findall(r"\d+", v)])[-1]
            crate, at = entries[shown]
            box = page[at:]
            box = box[:next((m.start() for m in re.finditer("<h3>|</body>", box)), len(box))]
            declared = html.unescape(re.search(r"License:</b> (.*?)</p>", box)[1])
            files = {html.unescape(f): tidy(html.unescape(x)) for f, x in re.findall(r"<summary><code>(.*?)</code></summary>\s*<pre>(.*?)</pre>", box, re.S)}
            choices = sorted(alternatives(declared), key=lambda a: max(PREFER.index(l) if l in PREFER else 99 for l in a))
            about = {f: kinds(x) for f, x in files.items()}
            here = set().union(*about.values()) if about else set()
            best = next((a for a in choices if all(needs(l) <= here for l in a)), None)
            if not best:
                self.problem(f"{crate} {shown}, inside Rust {version}'s standard library: no text of its licence ({declared}) in the toolchain's notices")
                continue
            part = Part("runtime", f"{crate}, in Rust's library", has or f"of {version}", " AND ".join(best), declared if len(choices) > 1 else "",
                        f"https://crates.io/crates/{crate}")
            for l in best:
                self.allowed(f"{crate} {shown}", crate, l)
            offered = {n for a in choices for l in a for n in needs(l)}
            chosen = {n for l in best for n in needs(l)}
            part.texts = [(f, x) for f, x in files.items() if not (about[f] and about[f] <= offered and not about[f] & chosen)]
            if shown != has:
                part.notes.append(f"Its texts are those the toolchain's notices give for {crate} {shown}.")
            for t in self.runtime_parts:
                if read_from[t] in names[name]:
                    self.runtime_parts[t].append(part)

        # The C and C++ compiler's.
        for x in self.table["runtime"]:
            part = Part("runtime", x["name"], x["version"], x["licence"], page=x["page"], notes=[x["use"], *([x["met"]] if "met" in x else [])])
            for t in x["texts"]:
                part.texts.append((Path(t).stem, self.kept_text(t)))
            self.texts_fit(part.name, part)
            for l in (l for a in alternatives(part.licence) for l in a):
                self.allowed(part.name, part.name, l, explained="met" in x)
            for t in x["targets"]:
                self.runtime_parts[t].append(part)
        self.tools(self.table.get("windows_tools", {}))
        fetched = self.native / "ci" / "windows-tools" / "llvm-mingw.sh"
        for name, version in self.table.get("windows_arm_tools", {}).items():
            m = re.search(rf"\b{re.escape(name)}-(\d+)-ucrt-", fetched.read_text(encoding="utf-8")) if fetched.is_file() else None
            if m and m[1] != version:
                self.problem(f"native/ci/windows-tools/llvm-mingw.sh fetches {name} {m[1]}, and notices.toml has the texts of {version} "
                             f"([windows_arm_tools] and [[runtime]]): compare its texts and put the new version there")

    def tools(self, said):
        """The compiler on this PC is the one whose texts are kept (where it is on this PC)."""
        info = Path(os.environ.get("DFV_TOOLS") or Path.home() / "dev-tools") / "mingw64" / "version_info.txt"
        if platform.system() != "Windows" or not info.is_file():
            return
        text = info.read_text(encoding="utf-8", errors="replace")
        for name, version in said.items():
            m = re.search(rf"^- {re.escape(name)} (\S+)", text, re.M)
            if m and m[1] != version:
                self.problem(f"{name} is {m[1]} on this PC and {version} in notices.toml ([windows_tools] and [[runtime]]): compare its texts and put the new version there")

    # The files.

    def package(self, name):
        targets = (ENGINES if name in ENGINES else PACKAGES)[name][1]
        linked = self.engine_linked if name in ENGINES else self.linked
        parts = {}
        for t, label in targets.items():
            crates = [self.crate_parts[c] for c in linked[t] if self.crate_parts[c]]
            libs = [p for n, p in self.library_parts.items() if p and self.has_library(n, linked[t])]
            for p in (*crates, *libs, *self.ported_parts, *self.runtime_parts[t]):
                parts.setdefault(id(p), (p, []))[1].append(label)
        out = []
        for p, labels in parts.values():
            out.append((p, f"{labels[0]} only" if len(labels) < len(targets) else ""))
        order = {"library": 0, "ported": 1, "crate": 2, "runtime": 3}
        return sorted(out, key=lambda x: (order[x[0].group], *x[0].key()))

    def has_library(self, name, linked):
        x = next(x for x in self.table["library"] if x["name"] == name)
        return "crate" not in x or any(c[0] == x["crate"] for c in linked)

    def made(self, name):
        """The file of one package."""
        title, targets = (ENGINES if name in ENGINES else PACKAGES)[name][:2]
        it = "Deep Field Viewer's engine" if name in ENGINES else "Deep Field Viewer"
        parts = self.package(name)
        own = tidy(read_text(self.native.parent / "LICENSE")) if (self.native.parent / "LICENSE").is_file() else tidy(read_text(HERE.parent.parent / "LICENSE"))
        numbers, stands = {}, {}

        def number(text, who):
            key = squeeze(text)
            if key not in numbers:
                numbers[key] = (len(numbers) + 1, text)
            n = numbers[key][0]
            if who not in stands.setdefault(n, []):
                stands[n].append(who)
            return n

        number(own, it)
        rows, about, count = [], [], {}
        for p, only in parts:
            who = f"{p.name} {p.version}"
            ns = [(number(x, f"{who} ({what})"), what) for what, x in p.texts]
            rows.append((p.group, p.name, p.version, p.licence, ", ".join(str(n) for n in dict.fromkeys(n for n, _ in ns)), only))
            for l in {l for a in alternatives(p.licence) for l in a}:
                count.setdefault(l, []).append(who)
            lines = [who + (f" ({only})" if only else ""), f"  {p.page}", f"  Licence: {p.licence}" + (f", chosen from: {p.declared}" if p.declared else "")]
            lines += ["  Texts: " + ", ".join(f"[{n}] {what}" for n, what in ns)]
            for n in p.notes:
                lines += [("  " if not i else "    ") + l for i, l in enumerate(wrap(n))]
            about.append((p.group, lines))

        rule = "=" * 78
        out = [f"{it.upper()} FOR {title.upper()}: THE LICENCES OF WHAT IT CONTAINS", rule, ""]
        if name in ENGINES:
            out += wrap("For " + ("the program dfv-server and " if "dfv_server" in ENGINES[name][2] else "") + "the library deepfield. " +
                        ("The fonts of its container have their licence beside them." if "dfv_server" in ENGINES[name][2] else ""), 78) + [""]
        out += wrap(f"{it} itself is under the MIT licence, text [1]. It contains the {len(parts)} parts below, each under a licence of its own, "
                    f"which stays as it is. First a table of them, then how many are under which licence, then what there is to say about each, and at the end "
                    f"every text once, with the parts it belongs to.", 78)
        out += [""] + wrap("Made by native/third_party/notices.py; don't edit it by hand. The texts are those of the parts themselves and of what they took over "
                           "from others; where one is only the standard wording, or has not been compared with its source, the part's entry says so. "
                           "Crates that only run while the program "
                           "is being built (build scripts, procedural macros) are not in it and not in the program.", 78)
        out += ["", "", "THE PARTS", rule]
        heads = {"library": "C and C++ libraries", "ported": "Code and data taken over into the program's own files", "crate": "Rust crates",
                 "runtime": "What the compilers add"}
        wide = max(len(r[1]) for r in rows), max(len(r[2]) for r in rows)
        last = None
        for group, n, v, l, t, only in rows:
            if group != last:
                out += ["", heads[group], ""]
                last = group
            out.append(f"  {n:<{wide[0]}}  {v:<{wide[1]}}  {l}{f' ({only})' if only else ''}  [{t}]")
        out += ["", "", "HOW MANY ARE UNDER WHICH LICENCE", rule, ""]
        for l, who in sorted(count.items(), key=lambda x: (x[0] not in PLAIN, -len(x[1]), x[0])):
            out.append(f"  {len(who):>3}  {l}")
        out += ["", *wrap("A part under two licences at once counts for each. MIT, Apache-2.0, BSD, ISC, Zlib, Unlicense, CC0, BSL and 0BSD ask for no more "
                          "than their notice in the package, or for nothing. What the others ask, and how it is met:", 78), ""]
        for l in sorted(l for l in count if l not in PLAIN):
            k = next((k for k in self.table["kind"] if k["licence"] == l), None)
            who = ", ".join(sorted(count[l], key=str.lower)[:4]) + (f" and {len(count[l]) - 4} more" if len(count[l]) > 4 else "")
            out += [f"  {l} ({who})"]
            if k:
                out += ["    " + x for x in wrap(f"Asks: {k['asks']}", 74)] + ["    " + x for x in wrap(f"Met: {k['met']}", 74)]
        last = None
        out += ["", "", "ABOUT EACH", rule]
        for group, lines in about:
            if group != last:
                out += ["", heads[group].upper()]
                last = group
            out += [""] + lines
        out += ["", "", "THE TEXTS", rule]
        for n, text in sorted(numbers.values()):
            out += ["", "-" * 78, *(("" if not i else "    ") + l for i, l in enumerate(wrap(f"[{n}] " + "; ".join(stands[n]), 74))), "-" * 78, "", text]
        return "\n".join(out) + "\n", count

    def private(self, name, text):
        """Nothing of this PC in a file that is given to everyone."""
        for words in {str(Path.home()), Path.home().as_posix(), getpass.getuser(), platform.node()}:
            if len(words) > 3 and re.search(rf"(?<![A-Za-z0-9]){re.escape(words)}(?![A-Za-z0-9])", text, re.I):
                self.problem(f"{name}: holds \"{words}\", which is this PC's")
        m = re.search(r"(?<![A-Za-z])[A-Za-z]:\\\w[^\n]{0,40}|/(home|Users)/\w+[^\n]{0,40}", text)
        if m:
            self.problem(f"{name}: holds a path, \"{m[0]}\"")

    def look_at_opens(self):
        for x in self.table["open"]:
            if "crate" in x:
                live = any(c[0] == x["crate"] for linked in (self.linked, self.engine_linked) for ts in linked.values() for c in ts)
            elif "file" in x:
                path = self.native / x["file"]
                live = path.is_file() and x["holds"] in path.read_text(encoding="utf-8")
            else:
                live = True
            if live:
                self.opens.append(x["what"])
            elif "crate" not in x:
                self.warnings.append(f"settled, its [[open]] can go from notices.toml: {x['what'][:90]}...")

    def gather(self):
        self.read_crates()
        self.crate_parts = {c: self.crate(*c) for c in sorted({c for linked in (self.linked, self.engine_linked) for ts in linked.values() for c in ts})}
        self.read_libraries()
        self.read_ported()
        self.read_runtime()
        self.look_at_opens()
        files, counts = {}, {}
        for name in (*PACKAGES, *ENGINES):
            text, counts[name] = self.made(name)
            self.private(f"{name}.txt", text)
            files[f"{name}.txt"] = text
        files["seen.json"] = json.dumps(self.seen_now, indent=1, sort_keys=True, ensure_ascii=False) + "\n"
        self.private("seen.json", files["seen.json"])
        for path in sorted((self.kept / "texts").glob("*")):
            if path.name not in {t["file"] for t in self.table["text"]} | {t for x in self.table["looked_at"] for t in x.get("texts", ())} \
                    | {t for k in ("ported", "runtime") for x in self.table[k] for t in x["texts"]}:
                self.problem(f"notices/texts/{path.name}: notices.toml doesn't name it")
        return files, counts


def names(text, hints, pattern):
    """Whether `pattern` matches near one of `hints`."""
    for hint in hints:
        at = text.find(hint)
        while at >= 0:
            if pattern.search(text, max(0, at - 40), at + 120):
                return True
            at = text.find(hint, at + 1)
    return False


def made_from(text):
    """The places where FROM matches."""
    for stem in STEMS:
        at = text.find(stem)
        while at >= 0:
            m = at > 1 and not text[at - 2].isalpha() and FROM.match(text, at)
            if m:
                yield m
            at = text.find(stem, at + 1)


def passage(text, start, end):
    """The words around text[start:end] in its comment, without comment marks: (from the beginning of the line, what follows)."""
    line = text.rfind("\n", 0, start) + 1
    marked = "//" in text[line:start] or re.match(r"\s*[;#@]", text[line:start])
    until = text.find("\n", end)
    until = len(text) if until < 0 else until
    after = [text[end:until]]
    for l in text[until + 1:until + 400].split("\n")[:4]:
        bare = re.sub(r"^\s*(//[/!]*|/\*+|\*(?!/)|;+|#|@)", "", l)
        if "*/" in after[-1] or not bare.strip() or marked and bare == l:
            break
        after.append(bare)
    before = re.sub(r"\n\s*(//[/!]*|\*|;+|#|@)?", " ", text[line:end])
    return squeeze(re.sub(r"^[\s/*!;#@]+", "", before)), squeeze(" ".join(after).partition("*/")[0])


def told(name, text, own, offered, found):
    """What a source file says of licences that the component isn't offered under, and of other people's code in it ->
    found["words"] {licence: files} and found["from"] ["file: what it says"]. `own`: the names of the component's files."""
    readme = name.lower() == "readme.md"            # (it speaks of other programs, too; an offer of a commercial licence stands there)
    for word, hints, pattern in WORDS[-1:] if readme else (*WORDS, *(o for o in OTHERS if not any(x.startswith(o[0]) for x in offered))):
        if names(text, hints, pattern):
            found["words"].setdefault(word, []).append(name)
    for m in made_from(text):
        before, after = passage(text, m.start(), m.end())
        if re.search(r"#?\[(test|cfg\(test\))\]", after):    # (a test is not in the program)
            continue
        after = re.split(r"(?<=[a-z)\]])\. (?=[A-Z])", after)[0][:120]
        what = re.sub(r"\blibrary/(std|core|alloc)/\S+", "", after)    # (Rust's own library)
        if re.search(r"\b(from|by|after|on|upon|of|to)$", before) and (
                SOMEBODYS.search(what) or any(f.lower() not in own for f in re.findall(FOREIGN, what))):
            found["from"].append(f"{name}: {before[-60:]} {after}")


def holder(line):
    """The holder's line, without comment marks."""
    line = re.sub(r"^[\s/*;#@!<>\-|]+|[\s*/;>\-]+$", "", line)
    line = re.sub(r"\]\]|<!\[CDATA\[|</?copyright>|\s*<[^<>\s]+@[^<>\s]+>?|\. See the COPYRIGHT.*", "", line)
    line = re.sub(r"\s*<[^<>\s]+@[^<>\s]+>", "", html.unescape(line))   # (XML has its marks written out)
    line = squeeze(line.replace("SPDX-FileCopyrightText:", "Copyright")).strip(" .|")
    if re.search(r"copyright (notice|holder|line|law|text|date|tag)", line, re.I) and not re.search(r"\d{4}", line) or len(line) > 200:
        return ""
    # A string or a line of code that only holds the word.
    return line if re.search(r"(\(c\)|\u00a9|\d{4}|Copyright:)\W*[\w<]", line, re.I) and not re.search(r"[={}\"`]|\bfn\b|::", line) else ""


def merged(lines, held):
    """"Copyright (c) 2018, A" and "Copyright (c) 2020, A" -> "2018-2020 A", sorted, without those that `held`, the texts
    in lower case, names already."""
    who = {}
    for line in lines:
        m = re.match(r"(?i)(copyright)?\s*(?:\(c\)|\u00a9)?\s*((?:\d{4}|[\s,\-]|\u2013)+),?\s*(?:by )?(.*?)\.?(\s*All rights reserved\.?)?$", line)
        years = re.findall(r"\d{4}", m[2]) if m else []
        name = re.sub(r" and/or( its (affiliates|subsidiary\(-ies\)))?$", "", m[3].rstrip(" ,.")) if years else line
        if name and name.lower() not in held:
            who.setdefault(name, set()).update(map(int, years))
    return [f"{min(y)}-{max(y)} {n}" if len(y) > 1 else f"{min(y)} {n}" if y else n for n, y in sorted(who.items(), key=lambda x: (x[0].lower(), x[0]))]


def opening_comment(text):
    lines = []
    for line in text.splitlines():
        if not re.match(r"\s*(//|/\*|\*|;)", line):
            break
        lines.append(re.sub(r"^\s*[/*;]+ ?|\s*\*+/?$", "", line))
    return "\n".join(lines)


def wrap(text, width=76):
    lines, line = [], ""
    for word in text.split():
        if line and len(line) + 1 + len(word) > width:
            lines.append(line)
            line = word
        else:
            line = f"{line} {word}".strip()
    return lines + [line]


def differs(old, new):
    """What a kept file says otherwise than it would now: a row of its table, if one differs, else the first line."""
    def rows(text):
        table = text.partition("\nTHE PARTS\n")[2].partition("\nHOW MANY ARE UNDER WHICH LICENCE\n")[0]
        return [squeeze(re.sub(r"\[[\d, ]+\]$", "", line)) for line in table.splitlines()]

    a, b = rows(old), rows(new)
    if a == b:
        a, b = old.splitlines(), new.splitlines()
    a, b = collections.Counter(a), collections.Counter(b)
    gone, came = list(a - b), list(b - a)
    return "; ".join(([f'no longer "{gone[0].strip()[:90]}"'] if gone else []) + ([f'now "{came[0].strip()[:90]}"'] if came else [])) or "the order of its lines"


def main(argv=None):
    p = argparse.ArgumentParser(description="The licence texts of everything the native program contains.")
    p.add_argument("--check", action="store_true", help="write nothing; fail, in words, if something is missing, not allowed or out of date")
    p.add_argument("--release", action="store_true", help="also fail while something under [[open]] in notices.toml is not settled")
    p.add_argument("--native", type=Path, default=HERE.parent, help="another copy of the native folder (tests)")
    p.add_argument("--archives", type=Path, help="where the source archives are, if not in its third_party/src")
    p.add_argument("--out", type=Path, help="write the files here and leave the kept ones alone")
    p.add_argument("--toolchain", default="stable-x86_64-pc-windows-gnu" if platform.system() == "Windows" else "",
                   help="the Rust toolchain the program is built with, as rustup names it")
    args = p.parse_args(argv)
    sys.stdout.reconfigure(encoding="utf-8", errors="backslashreplace")
    sys.stderr.reconfigure(encoding="utf-8", errors="backslashreplace")
    native = args.native.resolve()
    try:
        n = Notices(native, (args.archives or native / "third_party" / "src").resolve(), args.toolchain)
        files, counts = n.gather()
    except Stop as e:
        print(f"The licence notices can't be made: {e}", file=sys.stderr)
        return 1
    where = args.out or n.kept
    if args.check:
        for name, text in files.items():
            try:
                old = (where / name).read_bytes().decode("utf-8").replace("\r\n", "\n")
            except OSError:
                n.problem(f"native/third_party/notices/{name} is missing: run native/third_party/notices.py")
                continue
            if old != text:
                n.problem(f"native/third_party/notices/{name} is out of date ({differs(old, text)}): run native/third_party/notices.py")
    if args.release:
        n.problems += [f"not settled: {x}" for x in n.opens]
    if n.problems:
        print(f"{len(n.problems)} thing{'s' * (len(n.problems) > 1)} to put right:", file=sys.stderr)
        for x in sorted(n.problems):
            print(f"  - {x}", file=sys.stderr)
        return 1
    if not args.check:
        where.mkdir(parents=True, exist_ok=True)
        for name, text in files.items():
            (where / name).write_bytes(text.encode("utf-8"))
    for name, count in counts.items():
        parts = len(n.package(name))
        print(f"{name}: {parts} parts, {len(files[name + '.txt'].encode()) // 1024} KB: " +
              ", ".join(f"{len(w)} {l}" for l, w in sorted(count.items(), key=lambda x: (-len(x[1]), x[0]))))
    for x in n.warnings:
        print(f"note: {x}")
    for x in n.opens:
        print(f"OPEN, to settle before a release: {x}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
