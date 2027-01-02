"""The builder of the C and C++ libraries (native/third_party/build_deps.py, run by
`native\\build_app.ps1 -Deps`; PHASE5_DESIGN 3.3) and the import check (native/ci/import_check.py):

  1. a source archive that is missing or is not the approved one (its SHA-256) stops the build before
     anything is unpacked, naming the URL it comes from; sources only read ("read") are not asked for;
  2. a library is built again when its source, options, shims or tools change, or a built file was
     touched, and left alone otherwise;
  3. compiled code with an aligned 32-byte move (GCC bug 54412) is refused, and the same code built
     with the builder's own flags passes;
  4. sources.toml, the builder and dfv_engine/build.rs name the same libraries, and each system's notices hold
     (native/third_party/notices/*.txt) the licence of each, word for word, with those that only a source file carries; what can throw in libjxl is
     bound through its guarded shim, and libjxl has no AVX2 code that highway's switch does not hold;
     The libraries for Windows on Arm (P6-N3f) are the same but for the compiler, its flags and one edit, which fits;
  5. what stands built in native/third_party/out is up to date, and the native binaries import only
     Windows' own DLLs and msvcrt.dll, one for Arm ucrtbase.dll instead;
  6. with DFV_RELEASE=1 (the last gate, R8 in PHASE6_DESIGN 8): no crate in Cargo.lock is one that was taken
     before it was 14 days old and still isn't. Without it that is only said.

    .venv\\Scripts\\python.exe bench\\tests\\test_deps.py

No window, no download; 3 compiles one small C file. Exits 1 on the first failure. Also runs under pytest
(test_* functions). A check whose tools or built files are missing says so and is skipped.
"""
import dataclasses, datetime, os, re, shutil, subprocess, sys, tarfile, tempfile
from pathlib import Path
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
BENCH = os.path.dirname(HERE)
THIRD_PARTY = Path(BENCH).parent / "native" / "third_party"
sys.path.insert(0, str(THIRD_PARTY.parent / "ci"))
import import_check                                 # noqa: E402
sys.path.insert(0, str(THIRD_PARTY))
import build_deps as bd                             # noqa: E402

TOOLS = Path(os.environ.get("DFV_TOOLS") or Path.home() / "dev-tools")   # as native\build_app.ps1
PERL = Path(os.environ.get("ProgramFiles", r"C:\Program Files")) / "Git" / "usr" / "bin" / "perl.exe"


def builder():
    if not TOOLS.is_dir() or not PERL.is_file():
        print("  SKIPPED: the build tools are not on this PC")
        return None
    return bd.Builder(TOOLS, PERL, 4, False)


def test_refuses_a_wrong_or_missing_archive():
    # The whole program, in a folder of its own: its archives, its list and its output are found beside it.
    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        shutil.copy(THIRD_PARTY / "build_deps.py", tmp)
        for name in ("good", "bad"):
            (tmp / "src" / name).mkdir(parents=True)
            (tmp / "src" / name / "a.tar.gz").write_bytes(name.encode())
        right = bd.sha256(tmp / "src" / "good" / "a.tar.gz")

        def run(*sources):
            text = "".join(f'[[source]]\nname = "{n}"\nversion = "1"\nuse = "{use}"\ndir = "{d}"\nfile = "a.tar.gz"\n'
                           f'url = "https://example.org/{n}.tar.gz"\nsha256 = "{right}"\n' for n, use, d in sources)
            (tmp / "sources.toml").write_text(text, encoding="utf-8")
            r = subprocess.run([sys.executable, "-I", str(tmp / "build_deps.py"), "--tools", str(TOOLS), "--perl", str(PERL)],
                               capture_output=True, text=True)
            assert not (tmp / "out").exists(), "something was built or unpacked"
            return r.returncode, r.stderr

        code, said = run(("one", "link", "good"), ("two", "link", "bad"))
        assert code == 2 and "two 1" in said and "https://example.org/two.tar.gz" in said and right in said, said
        assert bd.sha256(tmp / "src" / "bad" / "a.tar.gz") in said, said
        code, said = run(("one", "link", "good"), ("three", "tool", "nowhere"))
        assert code == 2 and "missing" in said and "https://example.org/three.tar.gz" in said, said
        # A reference that is not there is no matter: the run gets past the archives (to the first library, which this list lacks).
        code, said = run(("one", "link", "good"), ("four", "read", "nowhere"))
        assert "example.org" not in said, said


def test_builds_again_only_when_something_changed():
    b = builder()
    if not b:
        return
    sources = {s["name"]: (s, None) for s in bd.load_sources()}
    jxl = next(r for r in bd.RECIPES if r.name == "libjxl")
    key = b.key(jxl, sources)
    assert key == b.key(jxl, sources)
    other = dict(sources, highway=(dict(sources["highway"][0], sha256="0" * 64), None))
    changed = {
        "a submodule's source": b.key(jxl, other),
        "an option": b.key(dataclasses.replace(jxl, options=jxl.options + ("-DX=1",)), sources),
        "a shim fewer": b.key(dataclasses.replace(jxl, shims=jxl.shims[:1]), sources),
    }
    b.versions = dict(b.versions, gcc="another gcc")
    changed["the compiler"] = b.key(jxl, sources)
    assert key not in changed.values() and len(set(changed.values())) == len(changed), changed
    with tempfile.TemporaryDirectory() as tmp:
        dest = Path(tmp)
        assert not bd.up_to_date(dest, key)
        (dest / "lib").mkdir()
        lib = dest / "lib" / "liba.a"
        lib.write_bytes(b"code")
        (dest / "built.txt").write_text(f"key {key}\nlib liba.a {bd.sha256(lib)}\n", encoding="utf-8")
        assert bd.up_to_date(dest, key) and not bd.up_to_date(dest, "0" * 64)
        lib.write_bytes(b"edited")
        assert not bd.up_to_date(dest, key)
        lib.unlink()
        assert not bd.up_to_date(dest, key)


# A 32-byte vector passed by value goes on the stack.
VECTORS = """
#include <immintrin.h>
extern __m256i callee(__m256i *a, __m256i b, float x);
__m256i caller(const __m256i *p) {
  __m256i a[2] = { _mm256_loadu_si256(p), _mm256_loadu_si256(p + 1) };
  return _mm256_add_epi8(callee(a, _mm256_add_epi8(a[0], a[1]), 1.0f), a[1]);
}
"""


def test_refuses_aligned_wide_moves():
    b = builder()
    if not b:
        return
    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        (tmp / "v.c").write_text(VECTORS, encoding="utf-8")
        said = {}
        for name, flags in (("plain", ["-march=x86-64"]), ("ours", bd.C_FLAGS)):
            lib = tmp / f"lib{name}.a"
            b.run(tmp / "log", [b.tools["gcc"], "-O2", "-mavx2", *flags, "-c", tmp / "v.c", "-o", tmp / "v.c.obj"], tmp)
            b.run(tmp / "log", [b.tools["ar"], "rcsD", lib, tmp / "v.c.obj"], tmp)
            try:
                b.check_moves(tmp / "log", [lib])
                said[name] = ""
            except bd.Stop as e:
                said[name] = str(e)
        assert "54412" in said["plain"] and "v.c.obj" in said["plain"], said
        assert said["ours"] == "", said
        assert ", 0 instructions on" not in (tmp / "log").read_text(encoding="utf-8"), "the sample holds no wide code"


def test_the_lists_agree():
    sources = {s["name"]: s for s in bd.load_sources()}
    used = {n for r in bd.RECIPES if r.name for n in (r.name, *r.submodules)}
    assert used == {n for n, s in sources.items() if s["use"] == "link"}
    assert {n for r in bd.RECIPES for n in r.tools} == {n for n, s in sources.items() if s["use"] == "tool"}
    for s in sources.values():
        assert re.fullmatch(r"[0-9a-f]{64}", s["sha256"]) and s["url"].startswith("https://"), s
    text = (THIRD_PARTY.parent / "dfv_engine" / "build.rs").read_text(encoding="utf-8")
    table = text[text.index("const LIBRARIES"):text.index("];", text.index("const LIBRARIES"))]
    linked = set(re.findall(r'"(dfv_\w+)"', table))
    built = {lib for r in bd.RECIPES for lib in r.libs.values()} | {s.lib for r in bd.RECIPES for s in r.shims if "_probe_" not in s.lib}
    assert linked == built, linked ^ built
    assert {n for n in re.findall(r'"(\w+)"', table) if not n.startswith("dfv_")} == {r.name for r in bd.RECIPES if r.name}
    # Never built for this PC alone.
    assert not [o for r in bd.RECIPES for o in (*r.options, *bd.C_FLAGS) if "native" in o.split("=")[-1]]


def shipped_notices():
    files = {n: (THIRD_PARTY / "notices" / f"{n}.txt").read_text(encoding="utf-8") for n in ("windows", "linux-x64", "linux-arm64", "macos")}
    pointer = (Path(BENCH).parent / "THIRD_PARTY_NOTICES.txt").read_text(encoding="utf-8")
    assert all(f"native/third_party/notices/{n}.txt" in pointer for n in files), pointer
    return files


def holders_told(text, part):
    """{who: (first year, last year)}, as the notices name the holders in a part's source files."""
    entry = " ".join(re.search(rf"^{re.escape(part)} \S+\n(?:  .*\n)+", text, re.M)[0].split())
    told = re.findall(r"([\d-]+) ([^;]+?)(?=; |\.$)", entry[entry.index("source files: "):])
    return {who: (int(years[:4]), int(years[-4:])) for years, who in told}


def test_the_notices_hold_every_licence():
    # Not Apache's (highway's other licence is the one used) and not the xz package's overview (its 0BSD text is there).
    unused = {("libjxl", "third_party/highway/LICENSE"), ("xz", "COPYING")}
    files = shipped_notices()
    notices = {n: " ".join(text.split()) for n, text in files.items()}
    version = {s["name"]: s["version"] for s in bd.load_sources()}
    checked = 0
    for r in bd.RECIPES:
        for kept, name in bd.kept_licences(r).items():
            file = bd.OUT / f"{r.name}-{version[r.name]}" / "licences" / kept
            if (r.name, name) not in unused and file.is_file():
                text = " ".join(file.read_text(encoding="utf-8").split())
                assert len(text) > 200, f"{r.name}: {kept}"
                for n, whole in notices.items():
                    if kept != "HOLDERS":
                        assert text in whole, f"{n}, {r.name}: {kept}"
                        continue
                    # (One line for each holder, with the years of all; who stands in a licence's own text isn't said again,
                    # and may stand there with another word for the country.)
                    told = holders_told(files[n], r.name)
                    for years, who in re.findall(r"^Copyright (?:\(c\)|©) (\d[\d, -]*?),? ([^\d\s].*)$", re.sub(r" *<.*>", "", file.read_text(encoding="utf-8")), re.M):
                        years = [int(y) for y in re.findall(r"\d{4}", years)]
                        first, last = told.get(who.rstrip("."), (0, 9999) if who.split(", ")[0] in whole else (1, 0))
                        assert first <= min(years) and max(years) <= last, (n, r.name, who, years)
                checked += 1
    # (In the table of the parts, by name and version.)
    for name in {r.name for r in bd.RECIPES if r.name}:
        for n, text in files.items():
            assert re.search(rf"^  {re.escape(name)} +{re.escape(version[name])} ", text, re.M), (n, name)
    if not checked:
        print("  SKIPPED the texts: run native\\build_app.ps1 -Deps first")


def test_the_notices_name_the_holders_of_libjpeg_turbos_simd_code():
    # cargo brings libjpeg-turbo, so no recipe keeps its licences. What is linked for x86-64 and for 64-bit Arm:
    simd = next(iter((Path(os.environ.get("CARGO_HOME") or Path.home() / ".cargo") / "registry" / "src").glob(
        "*/turbojpeg-sys-1.2.0/libjpeg-turbo/simd")), None)
    if not simd:
        print("  SKIPPED: cargo has not unpacked turbojpeg-sys 1.2.0")
        return
    holders = {}
    for path in (p for g in ("x86_64/*", "nasm/*", "arm/*.*", "arm/aarch64/*") for p in simd.glob(g) if p.is_file()):
        # (One line is broken before the name.)
        text = re.sub(r",\n[ ;*]+(?=[A-Z])", ", ", path.read_text(encoding="utf-8"))
        for years, who in re.findall(r"Copyright (?:\(C\) )?(\d[\d, -]*?),? ([^\d\s].*)", text):
            who = re.sub(r"\.?( +All Rights Reserved)?\.?$", "", who)
            holders.setdefault(who, set()).update(int(y) for y in re.findall(r"\d{4}", years))
    # The Independent JPEG Group's own text names him.
    assert len(holders) == 12 and holders.pop("Thomas G. Lane"), holders
    for n, text in shipped_notices().items():
        told = holders_told(text, "libjpeg-turbo")
        for who, years in holders.items():
            # (Some stand in the licences' own texts instead, there without all their years.)
            first, last = told.get(who, (0, 9999) if who in text else (1, 0))
            assert first <= min(years) and max(years) <= last, (n, who, years, told)


def test_what_can_throw_in_libjxl_is_guarded():
    # libjxl throws std::bad_alloc through its C functions, which ends a Rust program: jxl_shim.cc stops it. These
    # cannot throw: they return a constant, set plain fields, reckon with numbers, or destroy.
    plain = {"JxlDecoderVersion", "JxlDecoderDestroy", "JxlDecoderCloseInput", "JxlEncoderVersion", "JxlEncoderDestroy", "JxlEncoderGetError",
             "JxlEncoderCloseInput", "JxlEncoderInitBasicInfo", "JxlEncoderDistanceFromQuality", "JxlColorEncodingSetToSRGB", "JxlDecoderGetFrameHeader"}
    clib = THIRD_PARTY.parent / "dfv_engine" / "src" / "clib"
    bound = re.findall(r'(?:#\[link_name = "(\w+)"\]\s+)?(?:pub )?fn (Jxl\w+)\(', (clib / "jxl.rs").read_text(encoding="utf-8"))
    assert len(bound) > 20
    assert {name for link, name in bound if not link} == plain
    assert not [b for b in bound if b[0] and b[0] != "dfv_" + b[1]]
    shim = (THIRD_PARTY / "shim" / "jxl_shim.cc").read_text(encoding="utf-8")
    for link, name in bound:
        if link:
            line = re.search(rf"^DFV_GUARD\([^,]+, {name},|dfv_{name}\([^)]*\) {{\n  DFV_TRY\(", shim, re.M)
            assert line, f"{name} is not guarded in jxl_shim.cc"
    # And nowhere else is libjxl bound.
    for file in THIRD_PARTY.parent.glob("dfv_*/**/*.rs"):
        if "target" not in file.parts and file != clib / "jxl.rs":
            assert not re.search(r"fn Jxl\w+\(", file.read_text(encoding="utf-8")), file


def test_libjxls_wide_code_is_all_highways():
    # Highway puts each target's code in a namespace of its own, N_AVX2 here. Wide code outside it was chosen by some
    # other test of the CPU, which DFV_SIM_CPU does not hold (libjxl's fast lossless writer had one).
    b = builder()
    version = {s["name"]: s["version"] for s in bd.load_sources()}
    libs = sorted((bd.OUT / f"libjxl-{version['libjxl']}" / "lib").glob("*.a"))
    if not b or not libs:
        print("  SKIPPED: run native\\build_app.ps1 -Deps first")
        return
    held, other = 0, {}
    for lib in libs:
        text = subprocess.run([str(b.tools["objdump"]), "-d", "--no-show-raw-insn", str(lib)], capture_output=True, text=True,
                              errors="replace", check=True).stdout
        inside = ""
        for line in text.splitlines():
            if line.endswith(">:"):
                inside = line
            elif "%ymm" in line or "%zmm" in line:
                if "N_AVX2" in inside:
                    held += 1
                else:
                    other[inside] = other.get(inside, 0) + 1
    assert held > 10000 and not other, (held, other)


def test_what_stands_built_is_up_to_date():
    if not (bd.OUT / "probe").is_dir() or not builder():
        print("  SKIPPED: run native\\build_app.ps1 -Deps first")
        return
    r = subprocess.run([sys.executable, "-I", str(THIRD_PARTY / "build_deps.py"), "--tools", str(TOOLS), "--perl", str(PERL),
                        "--check"], capture_output=True, text=True)
    assert r.returncode == 0 and "to be built" not in r.stdout, r.stdout + r.stderr
    for recipe in bd.RECIPES:
        for folder in bd.OUT.glob(f"{recipe.name}-*") if recipe.name else ():
            kept = {p.name for p in (folder / "licences").iterdir()}
            assert kept == set(bd.kept_licences(recipe)), folder


def test_windows_on_arm():
    """The same libraries by llvm-mingw's clang, in a folder of their own: nothing of x86-64's is built again for them."""
    x64 = builder()
    if not x64:
        return
    with tempfile.TemporaryDirectory() as tmp:
        for name in ("aarch64-w64-mingw32-clang", "aarch64-w64-mingw32-clang++", "aarch64-w64-mingw32-windres", "llvm-ar", "llvm-ranlib"):
            (Path(tmp) / "bin").mkdir(exist_ok=True)
            shutil.copyfile(shutil.which("where", path=os.path.join(os.environ["SystemRoot"], "System32")), Path(tmp) / "bin" / f"{name}.exe")
        with mock.patch.dict(os.environ, DFV_LLVM_MINGW=tmp), mock.patch.object(bd, "tool_versions", lambda tools: {n: str(p) for n, p in tools.items()}):
            arm = bd.Builder(TOOLS, PERL, 4, False, bd.WINDOWS_ARM)
    assert arm.out == bd.OUT / bd.WINDOWS_ARM and x64.out == bd.OUT
    assert "nasm" not in arm.tools and all(str(tmp) in str(arm.tools[n]) for n in ("gcc", "g++", "ar", "ranlib", "windres"))
    assert not any("mingw64" in p for p in arm.env["PATH"].split(os.pathsep)), arm.env["PATH"]
    assert not any("sse" in f or "x86" in f for f in arm.t.flags) and "-march=armv8-a" in arm.t.flags
    # Its edits: each stands once in the source that is built, or the build stops there.
    sources = {s["name"]: s for s in bd.load_sources()}
    for name, edits in arm.t.edits.items():
        assert name in {r.name for r in bd.RECIPES} and name in sources
        archive = bd.SRC / sources[name]["dir"] / sources[name]["file"]
        if not archive.is_file():
            print(f"  SKIPPED: {name}'s archive isn't here")
            continue
        with tarfile.open(archive) as tar:
            for file, old, new in edits:
                inside = next(m for m in tar if m.name.endswith("/" + file) or m.name == file)
                assert tar.extractfile(inside).read().decode().replace("\r\n", "\n").count(old) == 1 and new != old, file


def test_imports():
    # The reader itself: Python's own DLL needs the other C runtime.
    python = os.path.join(sys.base_prefix, f"python{sys.version_info[0]}{sys.version_info[1]}.dll")
    assert any(n.startswith("api-ms-win-crt-") for n in import_check.imports(python)), import_check.imports(python)
    assert import_check.check(python)
    # One C runtime for each kind of PC, and never the other's.
    for name, x64, arm in (("msvcrt.dll", True, False), ("ucrtbase.dll", False, True), ("api-ms-win-crt-heap-l1-1-0.dll", False, True), ("kernel32.dll", True, True),
                           ("api-ms-win-core-synch-l1-2-0.dll", True, True), ("libunwind.dll", False, False), ("libc++.dll", False, False), ("vcruntime140.dll", False, False)):
        assert (import_check.allowed(name), import_check.allowed(name, import_check.ARM64)) == (x64, arm), name
    for name in import_check.DEFAULT:
        path = os.path.join(import_check.RELEASE, name)
        if os.path.exists(path):
            assert not import_check.check(path), import_check.check(path)
        else:
            print(f"  SKIPPED: {name} is not built")


# Crates taken while younger than the 14 days of PHASE6_DESIGN 0.6, and the first day a release may hold them.
YOUNG = {("fearless_simd", "1.4.0"): "2027-01-04", ("kurbo", "0.13.2"): "2026-12-31",
         ("roxmltree", "0.21.3"): "2026-12-25", ("siphasher", "1.0.5"): "2026-12-24"}


def too_young(lock, today):
    there = set(re.findall(r'^name = "(.+)"\r?\nversion = "(.+)"', lock, re.M))
    return [f"{name} {version}: not before {day}" for (name, version), day in YOUNG.items()
            if (name, version) in there and today < day]


def test_no_release_with_a_young_crate():
    lock = (THIRD_PARTY.parent / "Cargo.lock").read_text(encoding="utf-8")
    assert too_young('name = "kurbo"\nversion = "0.13.2"\n', "2026-12-30") == ["kurbo 0.13.2: not before 2026-12-31"]
    assert not too_young('name = "kurbo"\nversion = "0.13.2"\n', "2026-12-31")
    young = too_young(lock, datetime.date.today().isoformat())
    assert not (young and os.environ.get("DFV_RELEASE")), "no release yet: " + "; ".join(young)
    for one in young:
        print("  NO RELEASE YET:", one)


if __name__ == "__main__":
    for name, test in list(globals().items()):
        if name.startswith("test_"):
            test()
            print("ok  ", name, flush=True)
