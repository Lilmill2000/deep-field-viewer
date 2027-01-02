"""What lies where in the Linux and macOS packages (P6-R3 and R4); linux/build.sh and macos/build.sh call it.

    python3 packaging/unix.py names                                   the version, and the packages' names
    python3 packaging/unix.py linux PROGRAM ARCH BUILD RELEASE        BUILD/AppDir, and the .tar.gz in RELEASE
    python3 packaging/unix.py macos PROGRAM BUILD                     BUILD/dmg: the .app and what lies beside it
    python3 packaging/unix.py rust x64|arm64|macos|windows|windows-arm64
                                                                         the version of Rust whose licences are shipped

ARCH is x64 or arm64. Files, modes and links stand in one table for each, {path: (mode, bytes) or a link's target}, so
no umask, owner or line end of the system that packs gets into a package. The icons come from icon.ico: Linux' are the PNGs in it
as they are, the Mac's .icns is written by the program itself. SOURCE_DATE_EPOCH, if set, is the time of every file.
Python 3.11's standard library alone, on any system (tests_native/test_packages.py runs it on Windows).
"""
import argparse
import gzip
import io
import os
import re
import struct
import subprocess
import sys
import tarfile
import tempfile
import time
from pathlib import Path, PurePosixPath

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import filetypes  # noqa: E402

REPO = HERE.parent
NAME = filetypes.NAME
# The sizes of the hicolor theme that icon.ico has (it has 20 and 40, too).
ICONS = (16, 24, 32, 48, 64, 96, 128, 256)
INSTALL = """Deep Field Viewer {version} for Linux

Start ./dfv here, with a picture or without; ./dfv --help says what it does in a terminal.
The licences of all it is made of are in licences.txt.

To have it in the menu and under "Open with", for you alone, in a terminal in this folder:

    mkdir -p ~/.local/bin ~/.local/share
    ln -sf "$PWD/dfv" ~/.local/bin/dfv
    cp -r share/. ~/.local/share/
    update-mime-database ~/.local/share/mime
    update-desktop-database ~/.local/share/applications

(~/.local/bin has to be in your PATH: on most systems it is after the next login. Leave this
folder where it is.) To take that back:

    rm ~/.local/bin/dfv ~/.local/share/applications/dfv.desktop ~/.local/share/mime/packages/dfv.xml
    rm ~/.local/share/icons/hicolor/*/apps/dfv.png
    update-mime-database ~/.local/share/mime
    update-desktop-database ~/.local/share/applications
"""


def names(version):
    """{what: the package's file name}."""
    return {**{f"tar-{a}": f"DeepFieldViewer-{version}-Linux-{a}.tar.gz" for a in ("x64", "arm64")},
            **{f"appimage-{a}": f"DeepFieldViewer-{version}-Linux-{a}.AppImage" for a in ("x64", "arm64")},
            "dmg": f"DeepFieldViewer-{version}-macOS.dmg"}


def text(path):
    """(Git may have given it Windows' line ends.)"""
    return (REPO / path).read_bytes().replace(b"\r\n", b"\n")


def notices(package):
    return text(f"native/third_party/notices/{package}.txt")


def rust(package):
    return re.search(rb"^  Rust's standard library +(\S+)", notices(package), re.M)[1].decode()


def icons():
    """{side: PNG}, as they lie in icon.ico."""
    ico = (REPO / "icon.ico").read_bytes()
    found = {}
    for i in range(struct.unpack_from("<H", ico, 4)[0]):
        side, _, _, _, _, _, size, at = struct.unpack_from("<BBBBHHII", ico, 6 + 16 * i)
        png = ico[at:at + size]
        if not png.startswith(b"\x89PNG"):
            raise SystemExit("icon.ico: a picture in it is no PNG (make_icon.py writes them so)")
        found[side or 256] = png
    return {side: found[side] for side in ICONS}


def share():
    """What the desktop reads, below `share`."""
    return {"applications/dfv.desktop": (0o644, text("packaging/linux/dfv.desktop")),
            "mime/packages/dfv.xml": (0o644, text("packaging/linux/dfv.xml")),
            **{f"icons/hicolor/{s}x{s}/apps/dfv.png": (0o644, png) for s, png in icons().items()}}


def tar_tree(program, arch, version):
    top = f"deep-field-viewer-{version}"
    return {f"{top}/{path}": what for path, what in {
        "dfv": (0o755, program), "INSTALL.txt": (0o644, INSTALL.format(version=version).encode()),
        "LICENSE.txt": (0o644, text("LICENSE")), "licences.txt": (0o644, notices(f"linux-{arch}")),
        **{f"share/{p}": w for p, w in share().items()}}.items()}


def appdir_tree(program, arch):
    # AppRun is the program itself: there is nothing for a script to set up, and it would cost each start a shell.
    return {"AppRun": "usr/bin/dfv", "dfv.desktop": "usr/share/applications/dfv.desktop",
            "dfv.png": "usr/share/icons/hicolor/256x256/apps/dfv.png", ".DirIcon": "dfv.png",
            "usr/bin/dfv": (0o755, program), "usr/share/doc/deep-field-viewer/LICENSE.txt": (0o644, text("LICENSE")),
            "usr/share/doc/deep-field-viewer/licences.txt": (0o644, notices(f"linux-{arch}")),
            **{f"usr/share/{p}": w for p, w in share().items()}}


def dmg_tree(program, icns):
    inside = f"{NAME}.app/Contents"
    return {f"{inside}/Info.plist": (0o644, text("packaging/macos/Info.plist")), f"{inside}/MacOS/{NAME}": (0o755, program),
            f"{inside}/Resources/icon.icns": (0o644, icns), f"{inside}/Resources/LICENSE.txt": (0o644, text("LICENSE")),
            f"{inside}/Resources/licences.txt": (0o644, notices("macos")),
            "Applications": "/Applications", "LICENSE.txt": (0o644, text("LICENSE")), "licences.txt": (0o644, notices("macos"))}


def when():
    return int(os.environ.get("SOURCE_DATE_EPOCH") or time.time())


def folders(tree):
    return sorted({str(p) for path in tree for p in list(PurePosixPath(path).parents)[:-1]})


def write_tar(tree, file):
    def member(path, kind, mode):
        m = tarfile.TarInfo(path)
        m.type, m.mode, m.mtime, m.uname, m.gname = kind, mode, when(), "root", "root"
        return m
    file.parent.mkdir(parents=True, exist_ok=True)
    with open(file, "wb") as raw, gzip.GzipFile("", "wb", 9, raw, mtime=when()) as packed, tarfile.open(fileobj=packed, mode="w", format=tarfile.GNU_FORMAT) as tar:
        for path in folders(tree):
            tar.addfile(member(path, tarfile.DIRTYPE, 0o755))
        for path, what in sorted(tree.items()):
            if isinstance(what, str):
                m = member(path, tarfile.SYMTYPE, 0o777)
                m.linkname = what
                tar.addfile(m)
            else:
                m = member(path, tarfile.REGTYPE, what[0])
                m.size = len(what[1])
                tar.addfile(m, io.BytesIO(what[1]))


def write_folder(tree, folder):
    if folder.exists():
        raise SystemExit(f"{folder} is there already")
    for path in ["", *folders(tree)]:
        (folder / path).mkdir(parents=True)
        (folder / path).chmod(0o755)
    for path, what in tree.items():
        if isinstance(what, str):
            os.symlink(what, folder / path)
        else:
            (folder / path).write_bytes(what[1])
            (folder / path).chmod(what[0])
            os.utime(folder / path, (when(), when()))


def icns(program):
    with tempfile.TemporaryDirectory(prefix="dfv-icns-") as tmp:
        made = Path(tmp) / "icon.icns"
        subprocess.run([str(program), "convert", str(REPO / "icon.ico"), str(made)], check=True, stdout=subprocess.DEVNULL)
        return made.read_bytes()


def main():
    ap = argparse.ArgumentParser(description="What lies where in the Linux and macOS packages.")
    what = ap.add_subparsers(dest="what", required=True)
    what.add_parser("names")
    what.add_parser("rust").add_argument("arch", choices=("x64", "arm64", "macos", "windows", "windows-arm64"))
    p = what.add_parser("linux")
    p.add_argument("program", type=Path)
    p.add_argument("arch", choices=("x64", "arm64"))
    p.add_argument("build", type=Path)
    p.add_argument("release", type=Path)
    p = what.add_parser("macos")
    p.add_argument("program", type=Path)
    p.add_argument("build", type=Path)
    a = ap.parse_args()
    version = filetypes.version()
    if a.what == "names":
        print(f"version={version}", *(f"{k.replace('-', '_')}={v}" for k, v in names(version).items()), sep="\n")
    elif a.what == "rust":
        print(rust(f"linux-{a.arch}" if a.arch in ("x64", "arm64") else a.arch))
    elif a.what == "linux":
        program = a.program.read_bytes()
        write_folder(appdir_tree(program, a.arch), a.build / "AppDir")
        write_tar(tar_tree(program, a.arch, version), a.release / names(version)[f"tar-{a.arch}"])
    else:
        write_folder(dmg_tree(a.program.read_bytes(), icns(a.program)), a.build / "dmg")


if __name__ == "__main__":
    main()
