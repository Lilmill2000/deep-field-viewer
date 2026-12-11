# PyInstaller spec for the standalone Deep Field Viewer (a folder with
# "Deep Field Viewer.exe" and everything it needs). Built by packaging\build.ps1.
import glob
import os
import sys
import sysconfig
from PyInstaller.utils.hooks import collect_all

ROOT = os.path.abspath(os.path.join(SPECPATH, ".."))
SITE = sysconfig.get_paths()["purelib"]

datas = [(os.path.join(ROOT, "icon.ico"), ".")]
binaries, hiddenimports = [], []

# Which imagecodecs modules ship, and the check that the app's own calls are
# all among them, live in bundle.py (the tests use them too).
sys.path.insert(0, SPECPATH)
import bundle  # noqa: E402

for where in [os.path.join(SPECPATH, n) for n in os.listdir(SPECPATH) if n.endswith((".iss", ".spec", ".txt"))]:
    if bundle.control_characters(where):
        raise SystemExit(f"{where} holds control characters (a backslash turned into one?)")
missing = bundle.missing_codecs()
if missing:
    raise SystemExit("The app calls imagecodecs functions whose modules bundle.CODECS leaves out: "
                     + ", ".join(f"{fn} ({mod})" for fn, mod in missing.items()))
codec_wanted = bundle.codec_wanted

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
# The app's own native routines (built from the native folder by native/build.ps1),
# by name: a stale DLL of an older name left in the folder must not stand in for it.
core = os.path.join(ROOT, "dfv_core.dll")
if not os.path.isfile(core):
    raise SystemExit("dfv_core.dll not found: run native/build.ps1 first")
binaries.append((core, "."))

a = Analysis(
    [os.path.join(ROOT, "deep_field_viewer.py")],
    pathex=[ROOT],
    binaries=binaries,
    datas=datas,
    hiddenimports=hiddenimports + list(bundle.APP_MODULES[1:]) + ["PIL.ImageCms", "PIL.AvifImagePlugin"],
    excludes=["tkinter", "matplotlib", "IPython", "pytest", "scipy", "pandas", "cv2",
              "setuptools", "pkg_resources", "ssl", "_ssl", "_hashlib",
              "PIL._imagingft", "PIL._imagingtk",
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
