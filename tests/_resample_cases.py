"""A fixed set of resampled exports of one small, detailed picture, for comparing
what dfv_core.dll makes with what libvips makes (see test_without_dll.py).

    python _resample_cases.py FOLDER       (the engine is DFV_ENGINE, or this repository)

Writes one lossless PNG per case into FOLDER and cases.json: whether the
engine has the DLL, and who resampled each case. If FOLDER holds given.png
(with its pixels in given.npy), that file is opened first and must come back
exactly: a PNG written with the DLL, read here perhaps without it.
"""
import json
import os
import sys

import tifffile

from _util import im, np, opened, photo, rgb_profile

W, H = 900, 640
CASES = {
    "shrink 3.3x": dict(out_size=(273, 194)),
    "shrink 3.3x, linear light": dict(out_size=(273, 194), linear=True),
    "shrink 11.9x": dict(out_size=(76, 54)),
    "shrink 1.37x": dict(box=(450, 320, 600, 450), out_size=(438, 328)),
    "enlarge 1.5x": dict(box=(450, 320, 400, 300), out_size=(600, 450)),
    "enlarge 3x": dict(box=(500, 300, 150, 100), out_size=(450, 300)),
    "turned 7.3 deg, x0.3": dict(box=(450, 320, 780, 520), angle=7.3, out_size=(234, 156)),
    "turned 7.3 deg, x0.3, linear light": dict(box=(450, 320, 780, 520), angle=7.3, out_size=(234, 156), linear=True),
    "turned -40 deg, x0.62": dict(box=(450, 320, 480, 320), angle=-40.0, out_size=(298, 198)),
    "turned 30 deg, 1:1": dict(box=(450, 320, 450, 300), angle=30.0, out_size=(450, 300)),
    "turned 3 deg, its own size": dict(box=(450, 320, 600.4, 400.3), angle=3.0, out_size=(600, 400)),
    "turned 12 deg, x1.5": dict(box=(450, 320, 300, 200), angle=12.0, out_size=(450, 300)),
    "turned 90 deg, 1:1": dict(box=(450, 320, 400, 300), angle=90.0, out_size=(400, 300)),
    "wide gamut to sRGB, shrink 2x, linear light": dict(out_size=(450, 320), linear=True, wide=True),
    "wide gamut to sRGB, turned 12 deg, x1.5": dict(box=(450, 320, 300, 200), angle=12.0, out_size=(450, 300), wide=True),
}


def picture():
    """Smooth colour with fine texture, noise and a few hundred single bright pixels ("stars").
    Everything stays between 45 and 210: a resampling kernel's overshoot beside a star then
    has room, and what is compared is the resampling, not how each library clips at 0 and 255."""
    rng = np.random.default_rng(21)
    yy, xx = np.mgrid[:H, :W]
    pic = photo(H, W, seed=7).astype(np.float64) * 0.45
    pic += np.dstack([25 * np.sin(xx / 7.0) * np.cos(yy / 11.0), 25 * np.sin((xx + yy) / 5.0), 25 * np.cos(xx / 3.0 - yy / 9.0)])
    pic = np.clip(pic + 70, 45, 210).astype(np.uint8)
    pic.reshape(-1, 3)[rng.integers(0, H * W, 300)] = 200
    return pic


def file_name(case):
    return "".join(c if c.isalnum() else "_" for c in case) + ".png"


def export_all(folder):
    os.makedirs(folder, exist_ok=True)
    report = {"dll": im.native.available, "cases": {}}
    given = os.path.join(folder, "given.png")
    if os.path.exists(given):
        store = opened(given)
        assert (store.full == np.load(os.path.join(folder, "given.npy"))).all(), "given.png came back with other pixels"
        report["given"] = store.how
        del store
    pic = picture()
    stores = {}
    for wide in (False, True):
        src = os.path.join(folder, f"source{int(wide)}.tif")
        tifffile.imwrite(src, pic, photometric="rgb",
                         iccprofile=rgb_profile("Wide test space", "prophoto", 1.8) if wide else None)
        stores[wide] = opened(src)
    for case, kw in CASES.items():
        kw = dict(kw)
        info = im.export_image(stores[kw.pop("wide", False)], os.path.join(folder, file_name(case)), fmt="png", **kw)
        report["cases"][case] = info["resampler"]
    with open(os.path.join(folder, "cases.json"), "w", encoding="utf-8") as fh:
        json.dump(report, fh, indent=1)
    return report


if __name__ == "__main__":
    export_all(sys.argv[1])
