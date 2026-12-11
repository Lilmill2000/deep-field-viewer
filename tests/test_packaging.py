"""Packaging: what the release build carries matches what the sources need.

- Every imagecodecs function the app calls has its codec module in the build
  (packaging/bundle.CODECS), and the check notices when one is left out.
- Every module of the app's own, however it is imported, is named to PyInstaller.
- The spec bundles dfv_core.dll by name.
- setup.ps1's "Open with" list is exactly formats.READ_EXTS.
- No file the build reads holds a control character (installer.iss once had
  "\\b" and "\\f" turned into them, and Inno Setup could not find its include).
- The version is the same everywhere it is written.
"""
import ast
import glob
import os
import re
import sys

from _util import REPO, formats

PACKAGING = os.path.join(REPO, "packaging")
sys.path.insert(0, PACKAGING)
import bundle  # noqa: E402

# -- codecs -------------------------------------------------------------------------------------------
need = bundle.needed_codecs(REPO)
assert {"rcomp_decode", "avif_decode", "jpeg8_encode", "jpegxl_encode", "wic_decode"} <= set(need), sorted(need)
assert need["rcomp_decode"] == "_cfitsio" and need["avif_decode"] == "_avif", need
assert bundle.missing_codecs(REPO) == {}, bundle.missing_codecs(REPO)
saved = set(bundle.CODECS)
try:
    bundle.CODECS.discard("_cfitsio")
    assert bundle.missing_codecs(REPO) == {"rcomp_decode": "_cfitsio"}, bundle.missing_codecs(REPO)
finally:
    bundle.CODECS.clear()
    bundle.CODECS.update(saved)
print(f"bundle: {len(need)} imagecodecs functions called, every module shipped; a dropped one is caught")

# -- the app's own modules ----------------------------------------------------------------------------
own = {os.path.splitext(os.path.basename(p))[0] for p in glob.glob(os.path.join(REPO, "*.py"))}
imported = set()
for name in bundle.APP_MODULES:
    path = os.path.join(REPO, name + ".py")
    assert os.path.isfile(path), path
    for node in ast.walk(ast.parse(open(path, encoding="utf-8").read())):
        if isinstance(node, ast.Import):
            imported |= {a.name.split(".")[0] for a in node.names}
        elif isinstance(node, ast.ImportFrom) and node.module and not node.level:
            imported.add(node.module.split(".")[0])
local = imported & own
assert local <= set(bundle.APP_MODULES), local - set(bundle.APP_MODULES)
print("app modules:", ", ".join(sorted(local)))

# -- the spec -----------------------------------------------------------------------------------------
spec = open(os.path.join(PACKAGING, "deep_field_viewer.spec"), encoding="utf-8").read()
assert '"dfv_core.dll"' in spec and "dfv_*" not in spec
assert "bundle.APP_MODULES" in spec and "bundle.missing_codecs()" in spec
assert '"PIL._avif"' not in spec        # _read_avif opens the file with Pillow for its orientation
print("spec: dfv_core.dll by name, modules and codecs from bundle.py")

# -- setup.ps1's file types ---------------------------------------------------------------------------
setup = open(os.path.join(REPO, "setup.ps1"), encoding="utf-8").read()
block = setup.split("$Types = @(", 1)[1].split(")", 1)[0]
types = re.findall(r"'(\.[a-z0-9]+)'", block)
assert types == sorted(set(formats.READ_EXTS)), (sorted(set(formats.READ_EXTS) - set(types)),
                                                  sorted(set(types) - set(formats.READ_EXTS)))
print(f"setup.ps1: all {len(types)} types formats.READ_EXTS reads")

# -- control characters -------------------------------------------------------------------------------
files = [p for p in glob.glob(os.path.join(PACKAGING, "*")) + glob.glob(os.path.join(REPO, ".github", "workflows", "*"))
         + [os.path.join(REPO, n) for n in ("setup.ps1", "requirements.txt", "README.md", "launcher.cs")]
         if os.path.isfile(p)]
bad = {os.path.relpath(p, REPO): bundle.control_characters(p)[:5] for p in files if bundle.control_characters(p)}
assert not bad, bad
iss = open(os.path.join(PACKAGING, "installer.iss"), encoding="utf-8").read()
assert '#include AddBackslash(SourcePath) + "..\\build\\filetypes.iss"' in iss, \
    [line for line in iss.splitlines() if "#include" in line]
print(f"no control characters in {len(files)} build files; installer.iss includes build\\filetypes.iss")

# -- version ------------------------------------------------------------------------------------------
tree = ast.parse(open(os.path.join(REPO, "deep_field_viewer.py"), encoding="utf-8").read())
version = next(n.value.value for n in tree.body if isinstance(n, ast.Assign)
               and getattr(n.targets[0], "id", "") == "__version__")
assert re.fullmatch(r"\d+\.\d+\.\d+", version), version
assert f'#define AppVersion "{version}"' in iss
info = open(os.path.join(PACKAGING, "version_info.txt"), encoding="utf-8-sig").read()
tuple_ = ", ".join(version.split(".") + ["0"])
assert f"filevers=({tuple_})" in info and f"prodvers=({tuple_})" in info, info[:200]
assert f"'FileVersion', '{version}'" in info and f"'ProductVersion', '{version}'" in info
print(f"version {version} everywhere")
print("test_packaging: all passed")
