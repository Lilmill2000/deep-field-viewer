# PyInstaller spec for the standalone Deep Field Viewer (a folder with
# "Deep Field Viewer.exe" and everything it needs). Built by packaging\build.ps1.
import glob
import os
import sysconfig
from PyInstaller.utils.hooks import collect_all

ROOT = os.path.abspath(os.path.join(SPECPATH, ".."))
SITE = sysconfig.get_paths()["purelib"]

datas = [(os.path.join(ROOT, "icon.ico"), ".")]
binaries, hiddenimports = [], []

# imagecodecs loads each codec lazily by name, so PyInstaller can't see which
# ones are used. Of its 60-odd codec modules (44 MB) these are the ones the app
# and tifffile can reach: TIFF's compressions, and the formats formats.py reads
# or writes through it. The rest (AVIF alone is 15 MB; libvips does AVIF) stay out.
CODECS = {
    "_shared", "_shared_cython", "_imcd", "_deflate", "_zlib", "_zlibng", "_zstd", "_lzma",
    "_lz4", "_lerc", "_pixarlog", "_jpeg", "_jpeg8", "_ljpeg", "_jpegsof3", "_jpegls",
    "_jpeg2k", "_jpegxl", "_jpegxr", "_png", "_apng", "_spng", "_webp", "_gif", "_qoi",
    "_bmp", "_tga", "_bcn", "_dds", "_exr", "_rgbe", "_pcx", "_wic",
}


def codec_wanted(name):
    """name: a module's last part, e.g. '_avif'. Non-codec modules are always kept."""
    return not name.startswith("_") or name.startswith("__") or name in CODECS


d, b, h = collect_all("imagecodecs")
datas += d
binaries += [(src, dst) for src, dst in b
             if not src.lower().endswith(".pyd") or codec_wanted(os.path.basename(src).split(".")[0])]
hiddenimports += [m for m in h if codec_wanted(m.rsplit(".", 1)[-1])]
if "imagecodecs._imcd" not in hiddenimports:
    raise SystemExit("imagecodecs codec modules not found")

d, b, h = collect_all("pyvips")
datas += d
binaries += b
hiddenimports += h
# pyvips-binary puts libvips (one DLL) and its compiled binding _libvips.pyd
# loose in site-packages, where PyInstaller doesn't look for them.
for pattern in ("libvips-*.dll", "_libvips*.pyd"):
    binaries += [(path, ".") for path in glob.glob(os.path.join(SITE, pattern))]
if not any("libvips-" in os.path.basename(src) for src, _ in binaries):
    raise SystemExit("libvips DLL not found in " + SITE)
hiddenimports += ["_libvips", "_cffi_backend"]
# The app's own native routines (built from the native folder by native/build.ps1).
native = glob.glob(os.path.join(ROOT, "dfv_*.dll"))
if not native:
    raise SystemExit("dfv_*.dll not found: run native/build.ps1 first")
binaries += [(path, ".") for path in native]

a = Analysis(
    [os.path.join(ROOT, "deep_field_viewer.py")],
    pathex=[ROOT],
    binaries=binaries,
    datas=datas,
    hiddenimports=hiddenimports + ["imaging", "formats"],
    excludes=["tkinter", "matplotlib", "IPython", "pytest", "scipy", "pandas", "cv2",
              "setuptools", "pkg_resources", "ssl", "_ssl", "_hashlib",
              "PIL._avif", "PIL._imagingft", "PIL._imagingtk",
              "PySide6.QtNetwork", "PySide6.QtQml", "PySide6.QtQuick", "PySide6.QtSql",
              "PySide6.QtTest", "PySide6.QtOpenGL", "PySide6.QtPdf", "PySide6.QtSvg"],
    noarchive=False,
)

# Qt brings along things this app never touches: a 20 MB software OpenGL (the
# window is drawn without OpenGL), networking, translations of Qt's own
# dialogs, and image plugins for formats the engine decodes itself. Qt only
# needs to read the cached JPEG previews and the .ico window icon.
QT_KEEP_PLUGINS = ("platforms/qwindows", "imageformats/qjpeg", "imageformats/qico", "styles/")
QT_DROP_FILES = {"opengl32sw.dll", "qt6network.dll", "qt6svg.dll", "qt6pdf.dll", "qt6opengl.dll",
                 "qt6qml.dll", "qt6qmlmodels.dll", "qt6qmlmeta.dll", "qt6qmlworkerscript.dll",
                 "qt6quick.dll", "qt6virtualkeyboard.dll", "d3dcompiler_47.dll",
                 "libcrypto-3.dll", "libssl-3.dll"}


def qt_wanted(entry):
    dest = entry[0].replace("\\", "/").lower()
    if os.path.basename(dest) in QT_DROP_FILES:
        return False
    if "pyside6/translations/" in dest:
        return False
    if "pyside6/plugins/" in dest:
        return any(keep in dest for keep in QT_KEEP_PLUGINS)
    return True


a.binaries = [e for e in a.binaries if qt_wanted(e)]
a.datas = [e for e in a.datas if qt_wanted(e)]
pyz = PYZ(a.pure)
exe = EXE(
    pyz,
    a.scripts,
    [],
    exclude_binaries=True,
    name="Deep Field Viewer",
    icon=os.path.join(ROOT, "icon.ico"),
    version=os.path.join(SPECPATH, "version_info.txt"),
    console=False,
    upx=False,
)
coll = COLLECT(exe, a.binaries, a.datas, name="Deep Field Viewer", upx=False)
