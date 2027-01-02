"""Look at a package before anyone else does (P6-R2 to R4): build.ps1 and both build.sh run it.

    python packaging/check_package.py app [x64|arm64]     the app folder, build/dist/Deep Field Viewer (Arm's:
                                                          build/dist/arm64/Deep Field Viewer)
    python packaging/check_package.py release --iscc ISCC.exe [--x64-only]
                                                          both, and the installer and the zips in build/release
    python3 packaging/check_package.py linux ARCH BUILD RELEASE [--runtime FILE]
                                                          BUILD/AppDir, the .tar.gz and, with --runtime, the AppImage
    python3 packaging/check_package.py mimes [FOLDER]     Linux' list of file types with ours beside it
    python3 packaging/check_package.py macos DMG          the .app and what lies beside it, in the .dmg

Windows:
- Each folder and its zip hold FILES and nothing else, byte for byte the same; the installer holds both folders' files
  and THUMBS, which lies beside each folder.
- Each is for its kind of PC (the machine in the programs' headers, which DLLs they ask for, whose licences lie beside them).
- What one PC gets is within LIMIT; the uninstaller that Inno Setup adds is told apart (PHASE6_DESIGN 1.3).
- Nowhere in them is a path or a name of the PC that built them. The installer is packed: a
  twin of it, made from the same script with nothing packed, is looked through instead.
- Both programs have the version of native/dfv_app/Cargo.toml.
- The zip, unpacked in a folder of its own, converts a picture through the console helper. (Arm's can't run on the PC
  that builds it: packaging/windows/test_setup.py does that on one with Arm.)

Linux and macOS: the same files, their modes and links, sizes, traces, the version, the pictures of the icon, only
libraries that every system has and none newer than the oldest system (native/ci/needs.py), and a picture converted by
the program unpacked elsewhere, with no display and nothing else in its environment.

No installer is run and no window opens. Exit code 1 and the reasons if something is wrong.
"""
import argparse
import ctypes
import os
import plistlib
import re
import shutil
import struct
import subprocess
import sys
import tarfile
import tempfile
import zipfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path[:0] = [str(HERE), str(HERE.parent / "native" / "ci")]
import filetypes  # noqa: E402
import import_check  # noqa: E402
import unix  # noqa: E402

REPO = HERE.parent
NAME = filetypes.NAME
# The folder for each kind of PC, its programs' machine, its list in native/third_party/notices.
KINDS = {"x64": (REPO / "build" / "dist" / NAME, import_check.X64, "windows"),
         "arm64": (REPO / "build" / "dist" / "arm64" / NAME, import_check.ARM64, "windows-arm64")}
RELEASE = REPO / "build" / "release"
PROGRAMS = (f"{NAME}.exe", f"{NAME}.com")
THUMBS = "dfv_thumbs.dll"        # the Explorer's thumbnails: beside the app folder, and in the installer alone
FILES = {*PROGRAMS, "LICENSE.txt", "licences.txt"}
LIMIT = 39 * 1024 * 1024      # (1.3 counts as `du` does: 1.1.0's folder is 148 of these)
THUMBS_LIMIT = 39 * 1024 * 1024       # (it holds the engine once more, without the window)
faults = []


def must(ok, why):
    if not ok:
        faults.append(why)


# Where llvm-mingw's authors built the runtime that every program made with it holds (its own messages name its files there): public, and
# nothing of the PC that built DFV. Only Arm's programs are made with it, and only what begins just so may be in them.
LLVM_MINGWS = tuple(b"/home/runner/work/llvm-mingw/llvm-mingw/llvm-project/" + part for part in (b"libunwind/", b"libcxxabi/"))


def traces(data, arm64=False):
    """Paths and names of this PC in `data`, as text of one or two bytes a letter. `arm64`: it holds a program for Windows on Arm."""
    home, user = str(Path.home()), os.environ.get("USERNAME") or os.environ.get("USER") or Path.home().name
    # ("root" and "runner" are names on GitHub's machines, and words of everybody's.)
    wanted = [re.escape(w) for w in {home, user, str(REPO), os.environ.get("COMPUTERNAME") or home} if w not in ("root", "runner")]
    # (Anybody's folder: C:\Users\name, D:\a\repository on GitHub's machines.)
    # /home/name and /Users/name, /__w/repository in GitHub's containers, a Mac's temporary folders.
    anybody = [r"[a-z]:[\\/]+users[\\/]+\w", r"(?<![a-z])[a-z]:[\\/]+a[\\/]+[\w-]+[\\/]",
               r"/(home|users)/[a-z][\w.-]*/", r"/__w/", r"/github/(home|workspace)", r"/var/folders/\w"]
    found = []
    for text in (data, data[::2], data[1::2]):       # (UTF-16's letters are at every other byte)
        for pattern in [w.replace(r"\\", r"[\\/]+") for w in wanted] + anybody:
            found += [text[max(0, m.start() - 10):m.end() + 50] for m in re.finditer(pattern.encode(), text, re.I)
                      if not (arm64 and text.startswith(LLVM_MINGWS, m.start()))]
    return found


def version_of(program):
    """(ProductName, ProductVersion, FileVersion) from the program's version resource."""
    dll = ctypes.WinDLL("version")
    size = dll.GetFileVersionInfoSizeW(str(program), None)
    data = ctypes.create_string_buffer(max(size, 1))
    if not size or not dll.GetFileVersionInfoW(str(program), 0, size, data):
        return (None,) * 3
    told, at, n = [], ctypes.POINTER(ctypes.c_ushort)(), ctypes.c_uint()
    if not dll.VerQueryValueW(data, "\\VarFileInfo\\Translation", ctypes.byref(at), ctypes.byref(n)):
        return (None,) * 3
    language = f"{at[0]:04X}{at[1]:04X}"
    for key in ("ProductName", "ProductVersion", "FileVersion"):
        at = ctypes.c_wchar_p()
        there = dll.VerQueryValueW(data, f"\\StringFileInfo\\{language}\\{key}", ctypes.byref(at), ctypes.byref(n))
        told.append(at.value.strip() if there else None)
    return tuple(told)


def check_app(version, kind):
    dist, machine, notices = KINDS[kind]
    there = {p.relative_to(dist).as_posix() for p in dist.rglob("*")}
    must(there == FILES, f"the app folder for {kind} holds {sorted(there)}, not {sorted(FILES)}")
    for name in sorted(FILES & there):
        found = traces((dist / name).read_bytes(), kind == "arm64")
        must(not found, f"{name} for {kind} holds {len(found)} traces of this PC, such as {found[:3]}")
        if name in PROGRAMS:
            must(version_of(dist / name) == (NAME, version, version), f"{name} for {kind} says it is {version_of(dist / name)}, not {version}")
            must(import_check.machine(dist / name) == machine, f"{name} for {kind} is for another processor ({import_check.machine(dist / name):#x})")
            wrong = import_check.check(dist / name)
            must(not wrong, f"{name} for {kind} won't start on every PC: {'; '.join(wrong)}")
            print(f"{kind}, {name}: {(dist / name).stat().st_size:,} bytes; asks for {' '.join(sorted(import_check.imports(dist / name)))}")
    must("licences.txt" not in there or (dist / "licences.txt").read_bytes().replace(b"\r\n", b"\n") == unix.notices(notices),
         f"licences.txt for {kind} is not notices/{notices}.txt")
    size = sum((dist / n).stat().st_size for n in there)
    must(size <= LIMIT, f"the program's files for {kind} take {size:,} bytes, more than {LIMIT:,}")
    thumbs = dist.parent / THUMBS
    if not thumbs.is_file():
        return must(False, f"there is no {thumbs}") or size
    found, wrong = traces(thumbs.read_bytes(), kind == "arm64"), import_check.check(thumbs)
    must(not found, f"{THUMBS} for {kind} holds {len(found)} traces of this PC, such as {found[:3]}")
    must(version_of(thumbs) == (NAME, version, version), f"{THUMBS} for {kind} says it is {version_of(thumbs)}, not {version}")
    must(import_check.machine(thumbs) == machine and not wrong, f"{THUMBS} for {kind} won't load on every PC: {import_check.machine(thumbs):#x}, {'; '.join(wrong)}")
    must(thumbs.stat().st_size <= THUMBS_LIMIT, f"{THUMBS} for {kind} takes {thumbs.stat().st_size:,} bytes, more than {THUMBS_LIMIT:,}")
    print(f"{kind}, {THUMBS}: {thumbs.stat().st_size:,} bytes; asks for {' '.join(sorted(import_check.imports(thumbs)))}")
    print(f"app folder for {kind}: {len(there)} files, {size:,} bytes ({size / 1048576:.1f} MB); no trace of this PC in them")
    return size


def check_installer(version, iscc, sizes):
    setup = RELEASE / f"DeepFieldViewer-{version}-Setup.exe"
    must(version_of(setup)[1] == version, f"the installer says it is {version_of(setup)}")
    with tempfile.TemporaryDirectory(prefix="dfv-twin-") as tmp:
        made = subprocess.run([iscc, "/DPlain", *(["/DX64Only"] if "arm64" not in sizes else []), f"/DAppVersion={version}", f"/O{tmp}", "/Ftwin", str(HERE / "installer.iss")],
                              capture_output=True, text=True, errors="replace")
        if made.returncode:
            return must(False, f"the installer's twin was not made: {made.stdout[-400:]}{made.stderr[-400:]}")
        packed = {Path(p.strip()) for p in re.findall(r"^\s*(?:Compressing|Storing)(?: \(\w+\))?: (.*?)(?:\s+\([\d., ]+\))?$", made.stdout, re.M)}
        must({p.resolve() for p in packed} == {(KINDS[k][0] / n).resolve() for k in sizes for n in (*FILES, f"../{THUMBS}")}, f"the installer holds {sorted(map(str, packed))}")
        twin = (Path(tmp) / "twin.exe").read_bytes()
    for kind in sizes:
        for name in (*FILES, f"../{THUMBS}"):
            must((KINDS[kind][0] / name).read_bytes() in twin, f"{name} for {kind} is not in the installer as it is in the app folder")
    for what, data in (("the installer", setup.read_bytes()), ("the installer's twin", twin)):
        found = traces(data, "arm64" in sizes)
        must(not found, f"{what} holds {len(found)} traces of this PC, such as {found[:3]}")
    # (What Setup leaves behind as unins000.exe: Inno Setup's own program, with our icon.)
    own = next(p.stat().st_size for p in (Path(iscc).with_name("Setup.e32"), Path(iscc)) if p.is_file())
    print(f"installer: {setup.stat().st_size:,} bytes ({setup.stat().st_size / 1048576:.1f} MB) for {' and '.join(sizes)}; its {len(packed)} files are the app folders' and {THUMBS}")
    for kind, size in sizes.items():
        thumbs = (KINDS[kind][0].parent / THUMBS).stat().st_size
        print(f"installed on {kind}: {size + thumbs + own:,} bytes ({(size + thumbs + own) / 1048576:.1f} MB), {thumbs:,} of them {THUMBS} and {own:,} the uninstaller; "
              f"the program's own {size / 1048576:.1f} MB of {LIMIT / 1048576:.0f}")


def zip_name(version, kind):
    return f"DeepFieldViewer-{version}-Portable{'-arm64' if kind == 'arm64' else ''}.zip"


def check_zip(version, kind):
    dist, file = KINDS[kind][0], RELEASE / zip_name(version, kind)
    with tempfile.TemporaryDirectory(prefix="dfv zip ") as tmp, zipfile.ZipFile(file) as z:
        names = {n for n in z.namelist() if not n.endswith("/")}
        must(names == {f"{NAME}/{n}" for n in FILES}, f"the zip holds {sorted(names)}")
        must(all(z.read(n) == (dist / n.split("/")[1]).read_bytes() for n in names), "the zip's files are not the app folder's")
        if kind == "x64":
            z.extractall(tmp)
            convert(Path(tmp) / NAME / PROGRAMS[1], version, Path(tmp))
    print(f"zip for {kind}: {file.stat().st_size:,} bytes; " + ("unpacked it converts" if kind == "x64" else "it runs on Arm alone, so it is tried there"))


def convert(program, version, folder, more=None):
    """The program (Windows: the console helper beside it) says its version and converts a picture, there and back."""
    # (Windows' own folders alone: nothing of a compiler's is needed. Elsewhere no display and no home, either.)
    if sys.platform == "win32":
        env = {**os.environ, "PATH": os.path.join(os.environ["SystemRoot"], "System32")}
    else:
        env = {"PATH": "/usr/bin:/bin", "TMPDIR": str(folder), **(more or {})}

    def ask(*args):
        r = subprocess.run([str(program), *map(str, args)], capture_output=True, timeout=120, cwd=folder, env=env)
        if r.returncode:
            raise SystemExit(f"{program.name} {args[0]} ended with {r.returncode}: {r.stderr.decode(errors='replace')}")
        return r.stdout
    told = ask("--version").decode()
    must(version in told.split(), f"--version says {told!r}")
    w, h = 640, 427
    pixels = bytes((x * 5 + y * 3 * c) % 256 for y in range(h) for x in range(w) for c in range(3))
    first, last = folder / "a.ppm", folder / "b.ppm"
    first.write_bytes(b"P6\n%d %d\n255\n" % (w, h) + pixels)
    before = first
    for ext in ("png", "tif", "jxl"):
        ask("convert", before, folder / f"a.{ext}", *(["--lossless"] if ext == "jxl" else []))
        before = folder / f"a.{ext}"
    ask("convert", before, last)
    must(last.read_bytes().endswith(pixels), "a picture converted to PNG, TIFF, JPEG XL and back is another one")


# -- Linux and macOS ----------------------------------------------------------------------------------

SHARE = {"applications/dfv.desktop", "mime/packages/dfv.xml", *(f"icons/hicolor/{s}x{s}/apps/dfv.png" for s in unix.ICONS)}
TAR = {"dfv", "INSTALL.txt", "LICENSE.txt", "licences.txt", *(f"share/{p}" for p in SHARE)}
APPDIR = {"usr/bin/dfv", *(f"usr/share/doc/deep-field-viewer/{n}" for n in ("LICENSE.txt", "licences.txt")), *(f"usr/share/{p}" for p in SHARE)}
APPDIR_LINKS = {"AppRun": "usr/bin/dfv", "dfv.desktop": "usr/share/applications/dfv.desktop", ".DirIcon": "dfv.png",
                "dfv.png": "usr/share/icons/hicolor/256x256/apps/dfv.png"}
INSIDE = f"{NAME}.app/Contents"
DMG = {f"{INSIDE}/Info.plist", f"{INSIDE}/MacOS/{NAME}", f"{INSIDE}/Resources/icon.icns", f"{INSIDE}/Resources/LICENSE.txt",
       f"{INSIDE}/Resources/licences.txt", f"{INSIDE}/_CodeSignature/CodeResources", "LICENSE.txt", "licences.txt"}
# (Linux' program brings what Windows has in itself: the window's library, letters, C++'s runtime. 37.6 MB on 2026-12-25,
# 42.0 with PDF and all licences on 12-27: PHASE6_DESIGN 1.3. The Mac's is there twice, once for each kind.)
LINUX_LIMIT = 43 * 1024 * 1024
UNIVERSAL_LIMIT = 2 * LINUX_LIMIT
HEADINGS = {"x64": "LINUX ON X86-64", "arm64": "LINUX ON 64-BIT ARM", "macos": "MACOS"}


def folder_tree(folder, but=()):
    """{path: (mode, bytes) or a link's target}; folders are looked at here. `but`: what is left out at its top."""
    tree = {}
    for p in sorted(folder.rglob("*")):
        name = p.relative_to(folder).as_posix()
        if name.split("/")[0] in but:
            continue
        if p.is_symlink():
            tree[name] = os.readlink(p)
        elif p.is_file():
            tree[name] = (p.stat().st_mode & 0o7777, p.read_bytes())
        else:
            must(p.stat().st_mode & 0o7777 == 0o755, f"{folder.name}/{name} has the mode {p.stat().st_mode & 0o7777:o}")
    return tree


def tar_tree(file, version):
    top, tree = f"deep-field-viewer-{version}", {}
    with tarfile.open(file, "r:gz") as tar:
        for m in tar:
            must((m.uid, m.gid, m.uname, m.gname) == (0, 0, "root", "root"), f"{m.name} belongs to {m.uname or m.uid}:{m.gname or m.gid}")
            first, _, name = m.name.partition("/")
            must(first == top, f"{m.name} doesn't lie in {top}")
            if m.isdir():
                must(m.mode == 0o755, f"{m.name} has the mode {m.mode:o}")
            else:
                tree[name] = m.linkname if m.issym() else (m.mode, tar.extractfile(m).read() if m.isreg() else b"")
                must(m.issym() or m.isreg(), f"{m.name} is neither a file nor a link")
    return tree


def check_tree(what, tree, files, links, program, package, limit=LINUX_LIMIT):
    """The names, modes, links and contents; the size."""
    there = {n for n, w in tree.items() if not isinstance(w, str)}
    must(there == files, f"{what} lacks {sorted(files - there)} and has {sorted(there - files)} too many")
    must({n: w for n, w in tree.items() if isinstance(w, str)} == links, f"{what}: its links are {({n: w for n, w in tree.items() if isinstance(w, str)})}")
    for name in sorted(there):
        mode, data = tree[name]
        must(mode == (0o755 if name == program else 0o644), f"{what}: {name} has the mode {mode:o}")
        found = traces(data)
        must(not found, f"{what}: {name} holds {len(found)} traces of the PC that built it, such as {found[:3]}")
        base = name.rsplit("/", 1)[-1]
        if base == "licences.txt":
            must(data == unix.notices(package) and HEADINGS[package.removeprefix("linux-")].encode() in data[:200], f"{what}: {name} is not notices/{package}.txt")
        elif base == "LICENSE.txt":
            must(data == unix.text("LICENSE"), f"{what}: {name} is not LICENSE")
        elif base in ("dfv.desktop", "dfv.xml"):
            must(data == unix.text(f"packaging/linux/{base}"), f"{what}: {name} is not packaging/linux/{base}")
        elif base == "dfv.png":
            side = int(name.split("/")[-3].split("x")[0])
            must(data[:8] == b"\x89PNG\r\n\x1a\n" and struct.unpack(">II", data[16:24]) == (side, side), f"{what}: {name} is no PNG of that size")
    size = sum(len(w[1]) for w in tree.values() if not isinstance(w, str))
    must(size <= limit, f"{what} takes {size:,} bytes, more than {limit:,}")
    return size


def check_alone(release, wanted):
    """Nothing lies in the folder of downloads but this build's: an older package would be hashed and shipped with it."""
    there = {f.name for f in release.iterdir()}
    must(there == set(wanted), f"{release} lacks {sorted(set(wanted) - there)} and has {sorted(there - set(wanted))} too many")


def check_linux(arch, build, release, runtime, version):
    names = unix.names(version)
    file, folder = release / names[f"tar-{arch}"], build / "AppDir"
    check_alone(release, {file.name, names[f"appimage-{arch}"]} if runtime else {file.name})
    tar, appdir = tar_tree(file, version), folder_tree(folder)
    size = check_tree(file.name, tar, TAR, {}, "dfv", f"linux-{arch}")
    check_tree("AppDir", appdir, APPDIR, APPDIR_LINKS, "usr/bin/dfv", f"linux-{arch}")
    program = tar.get("dfv", (0, b""))[1]
    must(appdir.get("usr/bin/dfv", (0, None))[1] == program, "the AppDir's program is another than the .tar.gz's")
    must(program[:5] == b"\x7fELF\2" and struct.unpack_from("<H", program, 18)[0] == {"x64": 62, "arm64": 183}[arch], f"the program is none for Linux on {arch}")
    needs = subprocess.run([sys.executable, str(REPO / "native" / "ci" / "needs.py"), str(folder / "usr/bin/dfv"), "--glibc", "2.28", "--gcc", "8.0.0"],
                           capture_output=True, text=True)
    print(needs.stdout.strip())
    must(needs.returncode == 0, f"it won't run on every system: {needs.stdout}{needs.stderr}")
    with tempfile.TemporaryDirectory(prefix="dfv tar ") as tmp:
        subprocess.run(["tar", "-xzf", str(file.resolve()), "-C", tmp], check=True)
        convert(Path(tmp) / f"deep-field-viewer-{version}" / "dfv", version, Path(tmp))
    print(f"{file.name}: {file.stat().st_size:,} bytes; {len(tar)} files of {size:,} bytes ({size / 1048576:.1f} MB); unpacked it converts without a display")
    # (AppRun's link is followed from another folder than the one it was made in.)
    with tempfile.TemporaryDirectory(prefix="dfv appdir ") as tmp:
        shutil.copytree(folder, Path(tmp) / "AppDir", symlinks=True)
        convert(Path(tmp) / "AppDir" / "AppRun", version, Path(tmp))
    print(f"AppDir: {len(appdir)} files and links; copied elsewhere its AppRun converts")
    if runtime:
        check_appimage(release / names[f"appimage-{arch}"], runtime, appdir, version)


def check_appimage(file, runtime, appdir, version):
    data, start = file.read_bytes(), runtime.read_bytes()
    must(file.stat().st_mode & 0o7777 == 0o755, f"{file.name} has the mode {file.stat().st_mode & 0o7777:o}")
    must(data.startswith(start) and start[8:11] == b"AI\2", f"{file.name} doesn't begin with the runtime")
    must(data[len(start):len(start) + 4] == b"hsqs", f"{file.name}: no file system after the runtime")
    # (unsquashfs lets the caller's umask take from the modes in the image.)
    with tempfile.TemporaryDirectory(prefix="dfv image ") as tmp:
        subprocess.run(["unsquashfs", "-no-progress", "-o", str(len(start)), "-d", f"{tmp}/out", str(file)], check=True, stdout=subprocess.DEVNULL, umask=0o022)
        must(folder_tree(Path(tmp) / "out") == appdir, f"{file.name} holds something else than the AppDir")
        convert(file.resolve(), version, Path(tmp), {"APPIMAGE_EXTRACT_AND_RUN": "1"})
    print(f"{file.name}: {len(data):,} bytes, {len(start):,} of them the runtime; it holds the AppDir and converts")


def check_mimes(folder):
    """Each ending that opens is of a type of dfv.desktop's, as this system's list of types and ours together have it."""
    desktop = unix.text("packaging/linux/dfv.desktop").decode()
    ours = set(re.search(r"^MimeType=(.*);$", desktop, re.M)[1].split(";"))
    endings = [e for t in plistlib.loads(unix.text("packaging/macos/Info.plist"))["CFBundleDocumentTypes"] for e in t["CFBundleTypeExtensions"]]
    seen = {}
    for with_ours in (False, True):
        with tempfile.TemporaryDirectory(prefix="dfv-mime-") as tmp:
            shutil.copytree(folder / "packages", f"{tmp}/packages")
            if with_ours:
                (Path(tmp) / "packages" / "dfv.xml").write_bytes(unix.text("packaging/linux/dfv.xml"))
            made = subprocess.run(["update-mime-database", tmp], capture_output=True, text=True)
            must(made.returncode == 0 and "dfv.xml" not in made.stderr, f"update-mime-database: {made.stderr}")
            lines = lambda name: [x.strip() for x in open(f"{tmp}/{name}", encoding="utf-8") if x[0] != "#"]  # noqa: E731
            alias = dict(x.split() for x in lines("aliases"))
            known = {alias.get(m, m) for m in ours}
            globs = {}
            for x in lines("globs2"):
                _, mime, pattern = x.split(":")[:3]
                globs.setdefault(pattern.lower(), set()).add(mime)
            seen[with_ours] = {e for e in endings if not globs.get(f"*.{e}", set()) & known}
    must(not seen[True], f"no type of dfv.desktop's has the endings {sorted(seen[True])}")
    print(f"{len(endings)} endings: this system's list lacks {len(seen[False])} ({' '.join(sorted(seen[False]))}); with dfv.xml {len(seen[True])}")
    told = {e[1:] for e in {**filetypes.NO_TYPE, **filetypes.NO_ENDING}}
    print(f"named in dfv.xml and known here all the same: {' '.join(sorted(told - seen[False])) or 'none'}")


def check_macos(dmg, version):
    check_alone(dmg.parent, {unix.names(version)["dmg"]})
    def ask(*args):
        return subprocess.run(args, capture_output=True, text=True, check=True).stdout
    with tempfile.TemporaryDirectory(prefix="dfv-dmg-") as tmp:
        place = Path(tmp) / "mounted"
        subprocess.run(["hdiutil", "attach", "-quiet", "-nobrowse", "-readonly", "-mountpoint", str(place), str(dmg)], check=True)
        try:
            # (A disk of the Mac's has folders of its own at its top; a stapled ticket is a file of Apple's.)
            tree = folder_tree(place, (".fseventsd", ".Trashes", ".DS_Store"))
            ticket = {n for n in tree if n == f"{INSIDE}/CodeResources"}
            size = check_tree(dmg.name, tree, DMG | ticket, {"Applications": "/Applications"}, f"{INSIDE}/MacOS/{NAME}", "macos", UNIVERSAL_LIMIT)
            must(tree[f"{INSIDE}/Info.plist"][1] == unix.text("packaging/macos/Info.plist"), "Info.plist is not packaging/macos/Info.plist")
            must(tree[f"{INSIDE}/Resources/icon.icns"][1][:4] == b"icns", "icon.icns is no icon")
            app = place / f"{NAME}.app"
            program = str(app / "Contents" / "MacOS" / NAME)
            must(set(ask("lipo", "-archs", program).split()) == {"arm64", "x86_64"}, f"the program is for {ask('lipo', '-archs', program)}")
            check_needs_of_a_mac(ask, program)
            ask("plutil", "-lint", str(app / "Contents" / "Info.plist"))
            ask("codesign", "--verify", "--deep", "--strict", str(app))
            said = subprocess.run(["codesign", "-dvv", str(app)], capture_output=True, text=True).stderr
            print("signature:", ", ".join(re.findall(r"^(?:Signature|Authority|TeamIdentifier)=.*$", said, re.M)))
            convert(Path(program), version, Path(tmp))
        finally:
            subprocess.run(["hdiutil", "detach", "-quiet", "-force", str(place)], check=True)
    print(f"{dmg.name}: {dmg.stat().st_size:,} bytes; {len(tree)} files and links of {size:,} bytes ({size / 1048576:.1f} MB); from it the program converts")


def check_needs_of_a_mac(ask, program):
    sys.path.insert(0, str(REPO / "native" / "ci"))
    import needs
    for kind in ("arm64", "x86_64"):
        libraries = re.findall(r"^\t(\S+) \(", ask("otool", "-arch", kind, "-L", program), re.M)
        oldest = needs.newest(re.findall(r"^\s*minos (\S+)$", ask("otool", "-arch", kind, "-l", program), re.M))
        print(f"{kind}: {' '.join(libraries)}; macOS {oldest}")
        must(libraries and all(needs.MAC.match(n) for n in libraries), f"{kind}: not every Mac has {[n for n in libraries if not needs.MAC.match(n)]}")
        must(oldest and needs.numbers(oldest) <= [11, 0], f"{kind}: it asks for macOS {oldest}")


def main():
    ap = argparse.ArgumentParser(description="Look at a package.")
    ap.add_argument("what", choices=("app", "release", "linux", "mimes", "macos"))
    ap.add_argument("where", nargs="*", help="app: x64 (or nothing) or arm64; linux: ARCH BUILD RELEASE; mimes: the folder of shared-mime-info; macos: the .dmg")
    ap.add_argument("--iscc", help="Inno Setup's compiler")
    ap.add_argument("--x64-only", action="store_true", help="a try without Windows on Arm, not to be shipped")
    ap.add_argument("--runtime", type=Path, help="the start of the AppImage")
    a = ap.parse_args()
    version = filetypes.version()
    if a.what in ("linux", "mimes", "macos"):
        if a.what == "linux":
            arch, build, release = a.where if len(a.where) == 3 else ap.error("linux ARCH BUILD RELEASE")
            check_linux(arch, Path(build), Path(release), a.runtime, version)
        elif a.what == "mimes":
            check_mimes(Path(*a.where or ["/usr/share/mime"]))
        else:
            check_macos(Path(*a.where), version)
        if faults:
            sys.exit("NOT TO BE SHIPPED:\n- " + "\n- ".join(faults))
        return
    if a.what == "app":
        kinds = a.where or ["x64"]
        if len(kinds) != 1 or kinds[0] not in KINDS:
            ap.error("app [x64|arm64]")
    else:
        kinds = ["x64"] if a.x64_only else list(KINDS)
    sizes = {kind: check_app(version, kind) for kind in kinds}
    if a.what == "release":
        check_alone(RELEASE, {f"DeepFieldViewer-{version}-Setup.exe", *(zip_name(version, k) for k in kinds)})
        check_installer(version, a.iscc or shutil.which("ISCC") or ap.error("--iscc is needed"), sizes)
        for kind in kinds:
            check_zip(version, kind)
    if faults:
        sys.exit("NOT TO BE SHIPPED:\n- " + "\n- ".join(faults))


if __name__ == "__main__":
    main()
