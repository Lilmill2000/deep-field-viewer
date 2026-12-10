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
# imagecodecs loads each codec (deflate, LZW, ...) lazily by name, so
# PyInstaller can't see them: take the whole package.
for package in ("pyvips", "imagecodecs"):
    d, b, h = collect_all(package)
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

a = Analysis(
    [os.path.join(ROOT, "deep_field_viewer.py")],
    pathex=[ROOT],
    binaries=binaries,
    datas=datas,
    hiddenimports=hiddenimports + ["imaging"],
    excludes=["tkinter", "matplotlib", "IPython", "pytest", "scipy", "pandas",
              "PySide6.QtNetwork", "PySide6.QtQml", "PySide6.QtQuick", "PySide6.QtSql",
              "PySide6.QtTest", "PySide6.QtOpenGL", "PySide6.QtPdf"],
    noarchive=False,
)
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
