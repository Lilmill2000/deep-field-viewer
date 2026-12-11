"""The app without dfv_core.dll. A copy of the engine's Python files, with no DLL
beside them, must do everything the engine does with it:

  - pass the wiring and geometry tests on its own roads (libvips, numpy, the
    Python PNG writer and reader),
  - open a PNG that the DLL wrote,
  - make exports that agree with the DLL's: same kernels, so the same picture
    to within the figures in AGREE (measured, with a little room; the big
    10800 x 7200 comparison is in the commit that wired the DLL in).

When the engine under test has no DLL itself, the two sides are the same code
and the comparison only shows that it is repeatable.
"""
import json
import math
import os
import shutil
import subprocess
import sys

from PIL import Image

import _resample_cases as cases
from _util import REPO, formats, im, np, photo, tmp

HERE = os.path.dirname(os.path.abspath(__file__))
DLL = im.native.available

bare = tmp("engine-without-dll")
os.makedirs(bare)
for name in os.listdir(REPO):
    if name.endswith(".py"):
        shutil.copy(os.path.join(REPO, name), bare)
assert not os.path.exists(os.path.join(bare, "dfv_core.dll"))


def run_bare(script, *args):
    """Run one of the test scripts in a fresh process against the engine copy that has no DLL."""
    done = subprocess.run([sys.executable, os.path.join(HERE, script), *args], env=dict(os.environ, DFV_ENGINE=bare),
                          stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, encoding="utf-8",
                          errors="replace", timeout=240)
    assert done.returncode == 0, f"{script} fails without dfv_core.dll:\n{done.stdout[-4000:]}"
    return done.stdout


out = run_bare("test_native_wiring.py")
assert "dfv_core.dll: not there" in out and out.rstrip().endswith("ok"), out[-2000:]
out = run_bare("test_save_geometry.py")
assert out.rstrip().endswith("ok"), out[-2000:]
print("without the DLL: the wiring and geometry tests pass on libvips, numpy and the Python PNG code")

# -- the same exports from both engines -------------------------------------------------------
ours, theirs = tmp("with"), tmp("without")
os.makedirs(theirs)
given = photo(700, 500, seed=12)
formats.write_png(os.path.join(theirs, "given.png"), given, icc=im.srgb_profile_bytes(), ppi=300)
np.save(os.path.join(theirs, "given.npy"), given)
here = cases.export_all(ours)
run_bare("_resample_cases.py", theirs)
with open(os.path.join(theirs, "cases.json"), encoding="utf-8") as fh:
    there = json.load(fh)
assert here["dll"] == DLL and there["dll"] is False, (here["dll"], there["dll"])
# A PNG from the DLL's writer is an ordinary PNG to an app without the DLL (the Python writer's is read in parallel).
assert there["given"] == ("PNG via libvips" if DLL else "parallel PNG"), there["given"]
print(f"without the DLL: a PNG written {'by the DLL' if DLL else 'by the Python writer'} opens as {there['given']}, exactly")

# What the two resamplers may differ by: (least PSNR in dB, most any one value may differ).
# Measured with the DLL: 55 dB and 2 or 3 levels for a shrink (48 dB and 4 at 11.9x, where
# libvips box-averages first), 55 dB and 1 or 2 for the bicubic steps. A turned crop made
# smaller is two steps (shrink, then turn) whose in-between picture sits on a slightly
# different grid on each road, which shows in fine detail: 51 dB, 3 to 6 levels. And a
# conversion from a wide gamut magnifies a level's difference many times over in colours
# at the edge of sRGB: 49 dB, 27 levels, on either side of the same resampling.
AGREE = {"shrink": (51, 5), "shrink 11.9x": (44, 8), "enlarge": (51, 3), "turned": (51, 4),
         "turned 7.3 deg, x0.3": (47, 9), "turned -40 deg, x0.62": (47, 10), "wide gamut": (45, 40)}
worst = {}
for case in cases.CASES:
    assert here["cases"][case] == ("dfv_core" if DLL else "libvips") and there["cases"][case] == "libvips", case
    with Image.open(os.path.join(ours, cases.file_name(case))) as f:
        a = np.asarray(f.convert("RGB")).astype(int)
    with Image.open(os.path.join(theirs, cases.file_name(case))) as f:
        b = np.asarray(f.convert("RGB")).astype(int)
    assert a.shape == b.shape, (case, a.shape, b.shape)
    diff = np.abs(a - b)
    mse = float((diff ** 2).mean())
    psnr = 99.0 if mse == 0 else 10 * math.log10(255 * 255 / mse)
    key = max((k for k in AGREE if case.startswith(k)), key=len)
    floor, most = AGREE[key]
    assert psnr >= floor and diff.max() <= most, f"{case}: {psnr:.1f} dB, a value differs by {diff.max()} (allowed {floor} dB, {most})"
    worst[case] = (round(psnr, 1), int(diff.max()))
    if not DLL:
        assert diff.max() == 0, case
for case, (psnr, most) in worst.items():
    print(f"  {case:<46} {psnr:5.1f} dB   max {most}")
print("exports made with and without the DLL agree")
print("ok")
