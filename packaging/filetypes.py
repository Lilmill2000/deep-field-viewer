"""The packages' file types, made from the program's own table (P6-R1).

    python packaging/filetypes.py [--app PROGRAM]           write the five files
    python packaging/filetypes.py [--app PROGRAM] --check   say which are out of date (exit code 1)

What `formats --json` says of the kinds that open goes into

    packaging/windows/filetypes.iss   the lists that installer.iss goes through
    packaging/linux/dfv.desktop       the MIME types
    packaging/linux/dfv.thumbnailer   the same: what file managers ask for small pictures of
    packaging/linux/dfv.xml           those that Linux' shared list of file types lacks, and endings it doesn't know
    packaging/macos/Info.plist        the document types, and the version of Cargo.toml

They are kept in the repository: run this after a kind was added or the version
changed, and commit what changes. HEIC is in all of them: on Linux it opens where
the system has libheif, which the PC that makes the packages needn't have.
PROGRAM is native/target/release/dfv_app unless another is named. Python 3.11's
standard library alone.
"""
import argparse
import json
import plistlib
import subprocess
import sys
import tomllib
from pathlib import Path
from xml.sax.saxutils import escape

HERE = Path(__file__).resolve().parent
REPO = HERE.parent
# What shared-mime-info 2.4 (Ubuntu 24.04) has no word for: a file with such an ending is of no kind to the
# desktop, and is never offered to us. A type of our own list, or a type it has and only the ending is new to it.
# (`check_package.py linux` puts the file beside the list of the system it runs on and looks up every ending.)
NO_TYPE = {".jph": "image/jph", ".erf": "image/x-epson-erf", ".hdr": "image/vnd.radiance", ".jls": "image/jls",
           ".pfm": "image/x-portable-floatmap", ".pam": "image/x-portable-arbitrarymap", ".im": "image/x-im", ".msp": "image/x-msp",
           ".dcx": "image/x-dcx", ".blp": "image/x-blp", ".dpx": "image/x-dpx"}
NO_ENDING = {".mpo": "image/jpeg", ".btf": "image/tiff", ".tf8": "image/tiff", ".heics": "image/heif", ".psb": "image/vnd.adobe.photoshop",
             ".bw": "image/x-sgi", ".dicom": "application/dicom",
             **dict.fromkeys((".srw", ".3fr", ".rwl", ".iiq", ".mos", ".mef", ".fff", ".gpr"), "image/x-dcraw")}
# (.blp is a user interface's text there, too: where two types claim an ending, the first bytes decide.)
MAGIC = {".blp": ("BLP1", "BLP2")}
# The camera files that macOS has a type for. It gives the default to the app that names a file's type most closely, whatever
# rank the app asks for, and Preview names only what these have in common: naming their endings, or each one's own type, made
# this app their default (asked on macOS 26 of both kinds, 2026-12-28). So it names the same as Preview does.
MAC_RAW, MAC_RAW_TYPE = {".dng", ".cr2", ".cr3", ".nef", ".nrw", ".arw", ".srf", ".sr2", ".raf", ".orf", ".rw2", ".pef", ".srw", ".erf", ".dcr",
                         ".mrw", ".3fr", ".crw", ".rwl", ".iiq", ".mos", ".fff", ".raw"}, "public.camera-raw-image"
APP = REPO / "native" / "target" / "release" / ("dfv_app.exe" if sys.platform == "win32" else "dfv_app")
NAME = "Deep Field Viewer"
ABOUT = "Opens and converts pictures of every kind, very large ones too"
FROM = "Made by packaging/filetypes.py; don't edit it by hand."


def version():
    """The program's: `version` of native/dfv_app/Cargo.toml, the one place it is written."""
    return tomllib.loads((REPO / "native" / "dfv_app" / "Cargo.toml").read_text(encoding="utf-8"))["package"]["version"]


def told(app):
    """Every kind, as `formats --json` has it."""
    told = json.loads(subprocess.run([str(app), "formats", "--json"], capture_output=True, check=True).stdout)
    if told["form"] != 1:
        raise SystemExit(f"formats --json has form {told['form']}: read native/dfv_jobs/src/list.rs, then change this script")
    return told["kinds"]


def kinds(app):
    return [k for k in told(app) if k["opens"] or k["kind"] == "heif"]


def called(kind):
    """What Windows and macOS call a file of this kind."""
    return kind["name"][0].upper() + kind["name"][1:] + (" document" if kind["kind"] == "pdf" else " picture")


def windows(kinds):
    exts = [(e, i) for i, k in enumerate(kinds) for e in k["extensions"]]
    lines = [f"; {FROM}", f"#define Kinds {len(kinds)}", "#dim Kind[Kinds]", "#dim KindName[Kinds]"]
    for i, k in enumerate(kinds):
        lines += [f'#define Kind[{i}] "{k["kind"]}"', f'#define KindName[{i}] "{called(k)}"']
    lines += [f"#define Exts {len(exts)}", "#dim Ext[Exts]", "#dim ExtKind[Exts]"]
    for n, (e, i) in enumerate(exts):
        lines += [f'#define Ext[{n}] "{e}"', f"#define ExtKind[{n}] {i}"]
    return "\n".join(lines) + "\n"


def mimes(kinds):
    return ";".join(m for k in kinds for m in (k["mime"], *k["more_mimes"])) + ";"


def linux(kinds):
    return "\n".join([f"# {FROM}", "[Desktop Entry]", "Type=Application", "Version=1.0", f"Name={NAME}", "GenericName=Image Viewer",
                      f"Comment={ABOUT}", "Exec=dfv %f", "Icon=dfv", "Terminal=false", "Categories=Graphics;Viewer;Photography;",
                      # (The window's name on X11 and Wayland: viewer/os/winit.)
                      "StartupWMClass=dfv", f"MimeType={mimes(kinds)}"]) + "\n"


def thumbnailer(kinds):
    """GNOME, Cinnamon, MATE and Xfce look for it in /usr/share/thumbnailers, and GNOME's runs it with nothing but /usr to
    see: a distribution's package can put it there, and no other. %i is the picture, %o the PNG, %s its longer side."""
    return "\n".join([f"# {FROM}", "[Thumbnailer Entry]", "TryExec=dfv",
                      # (One picture of an animation, the camera's own JPEG of a RAW file, and 8 bits in sRGB: nobody asks
                      # a small picture for its profile.)
                      "Exec=dfv convert %i %o --format png --fit %s --page 1 --raw preview --depth 8 --colour srgb --remove-details",
                      f"MimeType={mimes(kinds)}"]) + "\n"


def linux_types(kinds):
    by_ending = {e: k for k in kinds for e in k["extensions"]}
    lines = ['<?xml version="1.0" encoding="UTF-8"?>', f"<!-- {FROM} -->", '<mime-info xmlns="http://www.freedesktop.org/standards/shared-mime-info">']
    for ending, mime in {**NO_TYPE, **NO_ENDING}.items():
        kind = by_ending.get(ending)
        if not kind:
            continue
        if mime not in (kind["mime"], *kind["more_mimes"]):
            raise SystemExit(f"{ending} is said to be {mime}, which isn't a type of {kind['kind']}: change NO_TYPE or NO_ENDING")
        lines.append(f'  <mime-type type="{mime}">')
        if ending in NO_TYPE:
            lines.append(f"    <comment>{escape(called(kind))}</comment>")
        if ending in MAGIC:
            lines += ['    <magic priority="50">', *(f'      <match type="string" offset="0" value="{m}"/>' for m in MAGIC[ending]), "    </magic>"]
        lines += [f'    <glob pattern="*{ending}"/>', "  </mime-type>"]
    return "\n".join([*lines, "</mime-info>"]) + "\n"


def macos(kinds, version):
    types = []
    for k in kinds:
        # (macOS passes over the endings where a type is named: they are there for who reads the file.)
        theirs, own = [e[1:] for e in k["extensions"] if e in MAC_RAW], [e[1:] for e in k["extensions"] if e not in MAC_RAW]
        for endings, said in ((theirs, {"LSItemContentTypes": [MAC_RAW_TYPE]}), (own, {"CFBundleTypeMIMETypes": [k["mime"], *k["more_mimes"]]})):
            if endings:
                types.append({"CFBundleTypeName": called(k), "CFBundleTypeExtensions": endings, **said,
                              "CFBundleTypeRole": "Viewer", "LSHandlerRank": "Alternate"})
    text = plistlib.dumps({
        "CFBundleDevelopmentRegion": "en", "CFBundleDocumentTypes": types, "CFBundleExecutable": NAME, "CFBundleIconFile": "icon",
        "CFBundleIdentifier": "io.github.lilmill2000.deep-field-viewer", "CFBundleInfoDictionaryVersion": "6.0", "CFBundleName": NAME,
        "CFBundlePackageType": "APPL", "CFBundleShortVersionString": version, "CFBundleVersion": version,
        "LSApplicationCategoryType": "public.app-category.photography", "LSMinimumSystemVersion": "11.0",
        "NSHighResolutionCapable": True, "NSPrincipalClass": "NSApplication"}, sort_keys=False).decode()
    head, plist = text.split("<plist", 1)
    return f"{head}<!-- {FROM} -->\n<plist{plist}"


def make(kinds, version):
    """{file: what it must hold}."""
    return {HERE / "windows" / "filetypes.iss": windows(kinds), HERE / "linux" / "dfv.desktop": linux(kinds),
            HERE / "linux" / "dfv.thumbnailer": thumbnailer(kinds), HERE / "linux" / "dfv.xml": linux_types(kinds),
            HERE / "macos" / "Info.plist": macos(kinds, version)}


def stale(files):
    """Those that are missing or hold something else. (Git may have given them Windows' line ends.)"""
    return [f for f, text in files.items() if not f.is_file() or f.read_text(encoding="utf-8") != text]


def main():
    ap = argparse.ArgumentParser(description="The packages' file types, from the program's own table.")
    ap.add_argument("--app", default=APP)
    ap.add_argument("--check", action="store_true")
    a = ap.parse_args()
    files = make(kinds(a.app), version())
    old = [f.relative_to(REPO).as_posix() for f in stale(files)]
    if a.check:
        if old:
            sys.exit(f"Out of date: {', '.join(old)}. Run python packaging/filetypes.py and commit them.")
        print("The packages' file types are the program's.")
        return
    for f, text in files.items():
        f.parent.mkdir(exist_ok=True)
        f.write_text(text, encoding="utf-8", newline="\n")
    print(f"Written anew: {', '.join(old) or 'nothing'}.")


if __name__ == "__main__":
    main()
