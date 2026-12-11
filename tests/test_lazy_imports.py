"""Start-up: the engine no longer loads libvips, tifffile and Pillow's colour
engine when it is imported, only when each is first used; libvips' cache of
finished operations is off whoever loads libvips first; the window's module
loads neither the engine nor numpy by being imported; and the preview cache's
file names are the same from previews.py (numpy-free) as from the engine."""
import json
import os
import subprocess
import sys

import tifffile
from PIL import Image

from _util import REPO as ENGINE, im, photo, tmp

HEAVY = ("pyvips", "tifffile", "PIL.Image", "PIL.ImageCms")


def fresh(code, *args):
    """Run code in a new Python, with the app folder on its path; what it prints, as JSON."""
    env = dict(os.environ, QT_QPA_PLATFORM="offscreen", LOCALAPPDATA=tmp("appdata"))
    run = subprocess.run([sys.executable, "-c", "import sys; sys.path.insert(0, sys.argv[1]); HEAVY = " + repr(HEAVY)
                          + "\n" + code, ENGINE, *args], env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                         text=True, timeout=120)
    assert run.returncode == 0, run.stderr[-3000:]
    return json.loads(run.stdout.strip().splitlines()[-1])


pic = photo(120, 160, seed=2)
tif = tmp("plain.tif")
tifffile.imwrite(tif, pic, photometric="rgb", compression="zlib", rowsperstrip=40)
png = tmp("plain.png")
Image.fromarray(pic).save(png)

# -- importing the engine loads none of them ---------------------------------------------------
got = fresh("""
import json
import imaging
after_import = [m for m in HEAVY if m in sys.modules]
names = [type(getattr(imaging, n)).__name__ for n in ("pyvips", "tifffile", "Image", "ImageCms")]
store = imaging.ImageStore.open(sys.argv[2])
store.done.wait()
after_tiff = [m for m in HEAVY if m in sys.modules]
shape = list(store.full.shape)
profile = store.profile
store = imaging.ImageStore.open(sys.argv[3])
store.done.wait()
after_png = [m for m in HEAVY if m in sys.modules]
import pyvips
imaging.warm_up()
print(json.dumps(dict(after_import=after_import, names=names, after_tiff=after_tiff, shape=shape, profile=profile,
                      error=str(store.error), after_png=after_png, cache=pyvips.cache_get_max(),
                      real=[type(getattr(imaging, n)).__name__ for n in ("pyvips", "tifffile", "Image", "ImageCms")],
                      after_warm=[m for m in HEAVY if m in sys.modules])))
""", tif, png)
assert got["after_import"] == [], got["after_import"]
assert got["names"] == ["_Later"] * 4, got["names"]
assert got["after_tiff"] == ["tifffile"] and got["shape"] == [120, 160, 3] and got["profile"] is None, got
assert got["error"] == "None" and "PIL.ImageCms" not in got["after_png"], got
assert got["cache"] == 0
assert got["real"] == ["module"] * 4 and sorted(got["after_warm"]) == sorted(HEAVY), got
print("engine import: libvips, tifffile and Pillow wait for their first use; warm_up loads them")

# -- libvips' operation cache is off whoever imports it first -----------------------------------
# (formats.py imports pyvips on its own to read a profile; with the cache left on, a
# file just read stays open and can't be replaced or deleted.)
got = fresh("""
import json
import imaging
import pyvips
first = pyvips.cache_get_max()
image = pyvips.Image.new_from_file(sys.argv[2])
image.avg()
del image
import os
os.remove(sys.argv[2])
print(json.dumps(dict(first=first, gone=not os.path.exists(sys.argv[2]), same=imaging.pyvips is pyvips or
                      imaging.pyvips.__name__ == "pyvips")))
""", png)
assert got == {"first": 0, "gone": True, "same": True}, got
got = fresh("""
import json
import pyvips
import imaging
print(json.dumps(dict(cache=pyvips.cache_get_max(), kind=type(imaging.pyvips).__name__)))
""")
assert got == {"cache": 0, "kind": "module"}, got
print("libvips: cache off whether the engine or anything else loads it first")

# -- the codes that stood for tifffile's names ---------------------------------------------------
names = ("NONE", "CCITTRLE", "CCITT_T4", "CCITT_T6", "LZW", "JPEG", "ADOBE_DEFLATE", "DEFLATE", "PACKBITS", "WEBP")
assert im._VIPS_TIFF == {int(getattr(tifffile.COMPRESSION, n)) for n in names}, sorted(im._VIPS_TIFF)

# -- the window's module: no engine, no numpy, until something is opened --------------------------
got = fresh("""
import json
import deep_field_viewer as d
import previews
loaded = [m for m in ("imaging", "formats", "numpy", "pyvips", "tifffile", "PIL") if m in sys.modules]
before = d.im is None
engine = d.ENGINE.get()
print(json.dumps(dict(loaded=loaded, before=before, after=d.im is engine and engine.__name__ == "imaging",
                      path=previews.preview_cache_path(sys.argv[2]), same=engine.preview_cache_path(sys.argv[2]),
                      max=[previews.PREVIEW_MAX, engine.PREVIEW_MAX])))
""", tif)
assert got["loaded"] == [] and got["before"] and got["after"], got
assert got["path"] == got["same"] and got["path"].endswith(".jpg") and got["max"][0] == got["max"][1]
assert os.path.normcase(tmp("appdata")) in os.path.normcase(got["path"])
print("window module: imports without the engine or numpy; previews.py and the engine name the same cache file")

# -- ImageStore.profile is worked out when asked, and follows the profile ---------------------------
from _util import opened, rgb_profile  # noqa: E402

adobe = rgb_profile("Adobe RGB (1998)", "adobe", 2.2)
src = tmp("adobe.tif")
tifffile.imwrite(src, pic, photometric="rgb", iccprofile=adobe)
store = opened(src)
assert store.profile == "Adobe RGB (1998)" and store.profile == "Adobe RGB (1998)"
store.icc = None
assert store.profile is None
store.icc = im.srgb_profile_bytes()
assert "sRGB" in store.profile

# -- needs_srgb: the rule export follows, for the screen --------------------------------------------
from _util import grey_profile  # noqa: E402

gamma18 = grey_profile("Gray Gamma 1.8", 1.8)
assert im.needs_srgb(adobe) and im.needs_srgb(gamma18, grey=True)
assert im.needs_srgb(adobe, grey=True)      # an RGB profile on a grey picture is applied too, as a save does
for icc, grey in ((None, False), (b"", False), (im.srgb_profile_bytes(), False), (gamma18, False),
                  (adobe[:200], False), (b"not a profile" * 20, False)):
    assert not im.needs_srgb(icc, grey), (len(icc or b""), grey)
print("profile name on demand; needs_srgb agrees with export's rule")
