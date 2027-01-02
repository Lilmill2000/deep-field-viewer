"""What lies where in the packages of the engine (docs/ENGINE_DESIGN.md 9); build.sh calls it, for Windows and macOS too.

    python3 packaging/server/pack.py names                            the version, and the packages' names
    python3 packaging/server/pack.py server PROGRAM ARCH OUT          dfv-server's .tar.gz
    python3 packaging/server/pack.py context PROGRAM ARCH FONTS OUT   OUT: the folder that the container is built from
    python3 packaging/server/pack.py library LIBRARY SYSTEM OUT       the library's .tar.gz, for Windows a .zip
                                                                      (beside deepfield.dll lies libdeepfield.dll.a)
ARCH is x64 or arm64, SYSTEM one of linux-x64, linux-arm64, macos, windows, windows-arm64. FONTS is the unpacked
dejavu-fonts-ttf-2.37. As packaging/unix.py: one table for each package, and nothing of the system that packs.
SOURCE_DATE_EPOCH, if set, is the time of every file. Python 3.11's standard library alone.
"""
import argparse
import sys
import time
import tomllib
import zipfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
import unix  # noqa: E402

REPO = HERE.parent.parent
SYSTEMS = ("linux-x64", "linux-arm64", "macos", "windows", "windows-arm64")
# For drawings (SVG) and PDFs whose text brings no font of its own.
FONTS = [f"DejaVu{kind}{style}.ttf" for kind, styles in {
    "Sans": ("", "-Bold", "-Oblique", "-BoldOblique"), "SansMono": ("", "-Bold", "-Oblique", "-BoldOblique"),
    "Serif": ("", "-Bold", "-Italic", "-BoldItalic")}.items() for style in styles]
INSTALL = """dfv-server {version} for Linux

An engine that other programs use to read, shrink and convert pictures. It runs on your own machine and sends
nothing anywhere. docs/SERVER.md says how it is asked, and all its options.

To try it, in this folder:

    ./dfv-server
    sh examples/thumbnail.sh PICTURE small.jpg          (in another terminal)

For one user's programs, over a socket that nobody else can open:

    install -D -m 755 dfv-server ~/.local/bin/dfv-server
    install -D -m 644 systemd/user/dfv-server.service ~/.config/systemd/user/dfv-server.service
    systemctl --user daemon-reload
    systemctl --user enable --now dfv-server

For the whole machine, on 127.0.0.1:8790, as root:

    install -m 755 dfv-server /usr/local/bin/dfv-server
    install -m 644 systemd/system/dfv-server.service /etc/systemd/system/dfv-server.service
    systemctl daemon-reload
    systemctl enable --now dfv-server

Its settings go into /etc/dfv-server.env, one to a line (DFV_SERVER_LISTEN=127.0.0.1:8790). Make the file so that
nobody else can read a token in it, before you write one:

    install -m 600 /dev/null /etc/dfv-server.env

To take it back: `systemctl disable --now dfv-server` (with --user for the first), then remove those files.

HEIC photos are read if the system has libheif with its HEVC decoder (libde265).
The licences of all it is made of are in licences.txt.
"""


def version():
    """The server's, which the library shares; apart from Deep Field Viewer's own."""
    found = {tomllib.loads((REPO / "native" / crate / "Cargo.toml").read_text(encoding="utf-8"))["package"]["version"]
             for crate in ("dfv_server", "dfv_lib")}
    if len(found) != 1:
        raise SystemExit(f"dfv_server and dfv_lib have different versions: {', '.join(sorted(found))}")
    return found.pop()


def names(v):
    return {**{f"server_{a}": f"dfv-server-{v}-linux-{a}.tar.gz" for a in ("x64", "arm64")},
            **{f"library_{s.replace('-', '_')}": f"deepfield-{v}-{s}.{'zip' if s.startswith('windows') else 'tar.gz'}" for s in SYSTEMS}}


def file(path, mode=0o644):
    return mode, unix.text(path)


def server_tree(program, arch, v):
    return {f"dfv-server-{v}/{path}": what for path, what in {
        "dfv-server": (0o755, program), "INSTALL.txt": (0o644, INSTALL.format(version=v).encode()),
        "LICENSE.txt": file("LICENSE"), "licences.txt": file(f"native/third_party/notices/engine-linux-{arch}.txt"),
        "docs/SERVER.md": file("docs/SERVER.md"),
        "systemd/system/dfv-server.service": file("packaging/server/dfv-server.service"),
        "systemd/user/dfv-server.service": file("packaging/server/dfv-server.user.service"),
        "examples/thumbnail.sh": file("packaging/server/examples/thumbnail.sh", 0o755),
        "examples/thumbnail.py": file("packaging/server/examples/thumbnail.py")}.items()}


def context_tree(program, arch, fonts):
    return {f"root/usr/{path}": what for path, what in {
        "bin/dfv-server": (0o755, program),
        "share/doc/dfv-server/LICENSE.txt": file("LICENSE"),
        "share/doc/dfv-server/licences.txt": file(f"native/third_party/notices/engine-linux-{arch}.txt"),
        "share/doc/fonts-dejavu/LICENSE": (0o644, (fonts / "LICENSE").read_bytes()),
        **{f"share/fonts/truetype/dejavu/{name}": (0o644, (fonts / "ttf" / name).read_bytes()) for name in FONTS}}.items()}


def library_tree(library, system, v):
    major = v.split(".")[0]
    data = library.read_bytes()
    if system.startswith("windows"):
        where = "bin/deepfield.dll"
        files = {where: (0o755, data), "lib/libdeepfield.dll.a": (0o644, (library.parent / "libdeepfield.dll.a").read_bytes())}
    elif system == "macos":
        where = f"lib/libdeepfield.{major}.dylib"
        files = {where: (0o755, data), "lib/libdeepfield.dylib": f"libdeepfield.{major}.dylib"}
    else:
        where = f"lib/libdeepfield.so.{major}"
        files = {where: (0o755, data), "lib/libdeepfield.so": f"libdeepfield.so.{major}"}

    def filled(name):
        text = unix.text(f"packaging/server/{name}.in")
        for k, x in {"VERSION": v, "MAJOR": major, "LOCATION": where}.items():
            text = text.replace(f"@{k}@".encode(), x.encode())
        return 0o644, text
    return {f"deepfield-{v}/{path}": what for path, what in {
        **files, "include/deepfield.h": file("native/dfv_lib/deepfield.h"),
        "lib/pkgconfig/deepfield.pc": filled("deepfield.pc"),
        "lib/cmake/Deepfield/DeepfieldConfig.cmake": filled("DeepfieldConfig.cmake"),
        "lib/cmake/Deepfield/DeepfieldConfigVersion.cmake": filled("DeepfieldConfigVersion.cmake"),
        "docs/EMBED.md": file("docs/EMBED.md"), "docs/SERVER.md": file("docs/SERVER.md"),
        **{f"examples/{p.name}": file(f"native/dfv_lib/examples/{p.name}") for p in sorted((REPO / "native/dfv_lib/examples").glob("*.c"))},
        "LICENSE.txt": file("LICENSE"), "licences.txt": file(f"native/third_party/notices/engine-{system}.txt")}.items()}


def write_zip(tree, out):
    out.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as z:
        for path, (mode, data) in sorted(tree.items()):
            info = zipfile.ZipInfo(path, time.gmtime(unix.when())[:6])
            info.external_attr, info.compress_type, info.create_system = mode << 16, zipfile.ZIP_DEFLATED, 3
            z.writestr(info, data)


def main():
    ap = argparse.ArgumentParser(description="What lies where in the packages of the engine.")
    what = ap.add_subparsers(dest="what", required=True)
    what.add_parser("names")
    for name, *more in (("server", "arch"), ("context", "arch", "fonts"), ("library", "system")):
        p = what.add_parser(name)
        p.add_argument("program", type=Path)
        for m in more:
            p.add_argument(m, **({"type": Path} if m == "fonts" else {"choices": SYSTEMS if m == "system" else ("x64", "arm64")}))
        p.add_argument("out", type=Path)
    a = ap.parse_args()
    v = version()
    if a.what == "names":
        print(f"version={v}", *(f"{k}={n}" for k, n in names(v).items()), sep="\n")
    elif a.what == "server":
        unix.write_tar(server_tree(a.program.read_bytes(), a.arch, v), a.out / names(v)[f"server_{a.arch}"])
    elif a.what == "context":
        unix.write_folder(context_tree(a.program.read_bytes(), a.arch, a.fonts), a.out)
        (a.out / "work").mkdir()
    else:
        out = a.out / names(v)[f"library_{a.system.replace('-', '_')}"]
        (write_zip if out.suffix == ".zip" else unix.write_tar)(library_tree(a.program, a.system, v), out)


if __name__ == "__main__":
    main()
