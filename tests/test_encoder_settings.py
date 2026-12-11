"""The quality setting means one thing in every format ("looks like a JPEG of
this quality, colour kept whole"), and the encoder settings measured for speed
and size are the ones used: the mapping tables, each format's default, JPEG
XL's effort, AVIF always 4:4:4, JPEG 2000 measured on the picture, lossy WebP
refused (in plain words) at a size its encoder can't manage while lossless WebP
goes on, and both JPEG roads (jpeg_parallel and libvips) meaning the same thing
by a quality. Runs itself a second time on a copy of the engine without
dfv_core.dll."""
import dataclasses
import os
import shutil
import subprocess
import sys

import imagecodecs
import pyvips
from PIL import Image, ImageDraw

from _util import REPO, formats, im, np, opened, photo, raises, tmp

BARE = os.environ.get("DFV_BARE") == "1"
SAVE = formats.SAVE

# -- the mapping --------------------------------------------------------------------------------
knots = formats.Q_KNOTS
assert knots[0] == 1 and knots[-1] == 100 and list(knots) == sorted(set(knots))
grid = np.arange(1, 101)
for key, table in formats.NATIVE_QUALITY.items():
    assert len(table) == len(knots), key
    values = np.array([formats.native_quality(key, q) for q in grid])
    step = np.diff(values)
    if key == "jxl":        # a distance: less loss as quality rises
        assert (step < 0).all(), key
    else:
        assert (step > 0).all(), key
    for q, want in zip(knots, table):                       # the knots are met exactly
        assert abs(formats.native_quality(key, q) - want) < 1e-9, (key, q)
    assert formats.native_quality(key, 0) == table[0] and formats.native_quality(key, 250) == table[-1]
assert formats.native_quality("webp", 100) == 100 and formats.native_quality("avif", 100) == 100
assert formats.native_quality("webp", 1) == 1 and formats.native_quality("avif", 1) == 1

# Every encoder's own setting runs the right way across the whole scale, through the *_settings functions.
webp_q = [formats.webp_settings(q, False)["Q"] for q in grid]
avif_q = [formats.avif_settings(q, False)["Q"] for q in grid]
jxr_l = [formats.jxr_settings(q)["level"] for q in grid]
jxl_d = [formats.jxl_settings(q, False).get("distance", 0.0) for q in grid]
assert webp_q == sorted(webp_q) and avif_q == sorted(avif_q) and jxr_l == sorted(jxr_l)
assert jxl_d == sorted(jxl_d, reverse=True)
assert all(1 <= v <= 100 and isinstance(v, int) for v in webp_q + avif_q)
assert jxr_l[-1] == 1.0 and max(jxr_l[:-1]) < 1.0         # 100 is jxrlib's lossless level, as before
print("mapping: tables match the knots, every format's setting rises (JPEG XL's distance falls) from 1 to 100")

# -- defaults and the settings measured for speed and size ---------------------------------------
assert SAVE["jpeg"].quality == 95 and SAVE["pdf"].quality == 95
assert SAVE["webp"].quality == SAVE["avif"].quality == SAVE["jxl"].quality == SAVE["jp2"].quality \
    == SAVE["jxr"].quality == 90
assert formats.webp_settings(90, False) == dict(Q=92, effort=2)
assert formats.avif_settings(90, False) == dict(compression="av1", Q=80, effort=3, subsample_mode="off")
assert formats.jxl_settings(90, False) == dict(distance=1.05, effort=5)
assert abs(formats.jxr_settings(90)["level"] - 0.77) < 1e-9
for q in (1, 30, 50, 89, 90, 99):                           # AVIF keeps colour whole at every quality
    assert formats.avif_settings(q, False)["subsample_mode"] == "off", q
    assert formats.webp_settings(q, False)["effort"] == 2, q        # never 0 or 1: they fail on big pictures
assert formats.avif_settings(50, True) == dict(compression="av1", lossless=True, effort=2, subsample_mode="off")
assert formats.webp_settings(50, True) == dict(lossless=True, Q=0, effort=2)
assert formats.jxl_settings(90, True) == formats.jxl_settings(100, False) == dict(lossless=True, effort=3)
assert formats.jp2_settings(90, True) == formats.jp2_settings(100, False) == dict(reversible=True, mct=False)
raises(ValueError, formats.jp2_settings, 90, False)         # a lossy level needs the picture to measure
print("defaults: quality 90 is WebP Q92, AVIF Q80 at 4:4:4, JPEG XL distance 1.05 at effort 5, JPEG XR 0.77")

# -- JPEG 2000: the level is measured on each picture ---------------------------------------------
smooth = photo(300, 400, seed=3)
rng = np.random.default_rng(5)
busy = rng.integers(0, 256, (300, 400, 3), dtype=np.uint8)
levels = [formats.jp2_level(smooth, q) for q in (20, 50, 70, 90, 95)]
assert levels == sorted(levels) and levels[-1] <= 70, levels
assert formats.jp2_level(busy, 90) < formats.jp2_level(smooth, 90) - 3      # one quality, different pictures
assert formats.jp2_level(np.full((50, 60, 3), 77, np.uint8), 90) == 70.0     # nothing to lose: the top
assert 20 < formats.jp2_level(photo(7, 5), 90) <= 70                        # smaller than one sample tile
big = photo(2000, 1700, seed=8)                                             # tiles spread over the picture
back = imagecodecs.jpeg8_decode(imagecodecs.jpeg8_encode(big, 80, subsampling="444"))
whole = 10 * np.log10(255**2 / np.mean((big.astype(float) - back) ** 2)) + 2
assert abs(formats.jp2_level(big, 80) - whole) < 0.5, (formats.jp2_level(big, 80), whole)
# It measures the JPEG this app writes: imagecodecs' libjpeg gives libvips' pixels.
v = pyvips.Image.new_from_memory(np.ascontiguousarray(smooth).data, 400, 300, 3, "uchar")
for q in (40, 90):
    ours = imagecodecs.jpeg8_decode(imagecodecs.jpeg8_encode(smooth, q, subsampling="444"))
    assert np.array_equal(ours, imagecodecs.jpeg8_decode(v.jpegsave_buffer(Q=q, subsample_mode="off"))), q
print("JPEG 2000: level from the picture (busy pictures get a lower one), the app's own JPEG as the yardstick")

# -- the quality scale in real files: every format rises with it and sits near JPEG -----------------
pic = photo(256, 384, seed=11)
page = Image.fromarray(pic[128:])
draw = ImageDraw.Draw(page)
for i, colour in enumerate(((220, 30, 30), (30, 160, 60), (30, 60, 220), (250, 250, 250))):
    draw.text((6, 4 + 30 * i), "Deep Field Viewer 0123456789 coloured text", fill=colour)
pic[128:] = np.asarray(page)
pic[::17, ::23] = 255                                                       # a few stars
src = tmp("quality.tif")
Image.fromarray(pic).save(src)
store = opened(src)


def saved(key, q):
    out = tmp(f"q{q}{SAVE[key].ext}")
    info = im.export_image(store, out, fmt=key, quality=q)
    if key == "jpeg":
        got = np.asarray(Image.open(out).convert("RGB"))
    else:
        with open(out, "rb") as fh:
            data = fh.read()
        got = {"webp": imagecodecs.webp_decode, "avif": imagecodecs.avif_decode, "jxl": imagecodecs.jpegxl_decode,
               "jp2": imagecodecs.jpeg2k_decode, "jxr": imagecodecs.jpegxr_decode}[key](data)[..., :3]
    psnr = 10 * np.log10(255**2 / np.mean((got.astype(float) - pic) ** 2))
    return psnr, info["bytes"]


table = {key: [saved(key, q) for q in (50, 70, 90)] for key in ("jpeg", "webp", "avif", "jxl", "jp2", "jxr")}
jpeg = table["jpeg"]
for key, row in table.items():
    assert [p for p, _ in row] == sorted(p for p, _ in row), (key, row)       # more quality, less loss
    assert [b for _, b in row] == sorted(b for _, b in row), (key, row)       # and a bigger file
    if key in ("jpeg", "webp"):     # (WebP is always 4:2:0, so coloured text costs it a few dB against 4:4:4)
        continue
    # At 90, within a few dB of the JPEG: before, AVIF's 90 was JPEG's 96 and JPEG 2000's anything from 85 to 99.
    assert abs(row[2][0] - jpeg[2][0]) < 4.5, (key, row[2][0], jpeg[2][0])
print("in files: " + "; ".join(f"{k} " + "/".join(f"{p:.1f}" for p, _ in r) + " dB" for k, r in table.items())
      + " at quality 50/70/90")

# -- JPEG: both roads mean the same by a quality ---------------------------------------------------
vimg = store.vips_image()
for q in (50, 90, 100):
    out = tmp(f"road{q}.jpg")
    im.export_image(store, out, fmt="jpeg", quality=q)                     # jpeg_parallel when the DLL is there
    formats.save_vips(SAVE["jpeg"], vimg, tmp(f"vips{q}.jpg"), quality=q)  # libvips, as without the DLL
    with Image.open(out) as a, Image.open(tmp(f"vips{q}.jpg")) as b:
        assert a.quantization == b.quantization, q
        assert np.array_equal(np.asarray(a), np.asarray(b)), q              # the same pixels too
road = "jpeg_parallel" if formats.saver(SAVE["jpeg"]) == "array" else "libvips"
print(f"JPEG: the {road} road and the libvips road give the same tables and pixels at 50, 90, 100")

# -- lossy WebP: refused before the work at a size libwebp can't manage; lossless goes on --------------
webp = SAVE["webp"]
limit = webp.lossy_max_pixels
assert 100_000_000 <= limit <= 150_000_000 and webp.max_side == 16383
im.check_size(webp, 16383, 16383)                           # not decided yet (the window, before asking): no
im.check_size(webp, 16383, 16383, lossless=True)            # lossless works at the largest size there is
im.check_size(webp, 12247, 12247, lossless=False)          # 149,989,009 pixels: under the limit
error = raises(ValueError, im.check_size, webp, 13000, 12000, lossless=False)
text = str(error)
assert "Lossy WebP" in text and "13,000 x 12,000" in text and "Tick Lossless" in text and "JPEG" in text, text
im.check_size(webp, 13000, 12000)
im.check_size(webp, 13000, 12000, lossless=True)
for key, spec in SAVE.items():                              # nothing else has a lossy-only limit
    assert key == "webp" or not spec.lossy_max_pixels, key
im.check_size(SAVE["avif"], 13000, 12000, lossless=False)

formats.SAVE["webp"] = dataclasses.replace(webp, lossy_max_pixels=256 * 384 - 1)   # this picture is over it
try:
    seen = []
    error = raises(ValueError, im.export_image, store, tmp("over.webp"), fmt="webp", quality=90,
                   on_progress=seen.append)
    assert "Lossy WebP" in str(error) and not seen and not os.path.exists(tmp("over.webp"))
    info = im.export_image(store, tmp("over_lossless.webp"), fmt="webp", lossless=True)
    assert np.array_equal(np.asarray(Image.open(tmp("over_lossless.webp")).convert("RGB")), pic)
finally:
    formats.SAVE["webp"] = webp

# libwebp's own refusal, should a picture under the limit still meet it, reads as plain words.
real = pyvips.Image.webpsave


def refuse(self, path, **kw):
    raise pyvips.Error("unable to call webpsave", "webpsave: unable to encode\nwbuffer_write: write failed\n")


pyvips.Image.webpsave = refuse
try:
    error = raises(ValueError, im.export_image, store, tmp("refused.webp"), fmt="webp", quality=90)
    assert str(error).startswith("The WebP encoder gave up") and "Tick Lossless" in str(error), str(error)
    error = raises(RuntimeError, im.export_image, store, tmp("refused_ll.webp"), fmt="webp", lossless=True)
    assert "unable to encode" in str(error)
finally:
    pyvips.Image.webpsave = real
left = [f for f in os.listdir(os.path.dirname(src)) if f.startswith("refused") or f.endswith(".part")]
assert not left, left
print(f"WebP: lossy refused in plain words above {limit / 1e6:.0f} MP before any work, lossless saved")

# -- the sRGB profile put into saved files doesn't carry the time it was made ------------------------
icc = im.srgb_profile_bytes()
assert icc[24:36] == bytes.fromhex("07e8000100010000" "00000000") and im.srgb_profile_bytes() is icc
assert im.profile_is_srgb(icc)
print("sRGB profile: fixed date, so saving the same picture twice gives the same file")

# -- once more, without dfv_core.dll ---------------------------------------------------------------
if not BARE:
    bare = tmp("engine-without-dll")
    os.makedirs(bare)
    for name in os.listdir(REPO):
        if name.endswith(".py"):
            shutil.copy(os.path.join(REPO, name), bare)
    done = subprocess.run([sys.executable, os.path.abspath(__file__)], env=dict(os.environ, DFV_ENGINE=bare, DFV_BARE="1"),
                          stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, encoding="utf-8",
                          errors="replace", timeout=240)
    assert done.returncode == 0, f"fails without dfv_core.dll:\n{done.stdout[-4000:]}"
    assert "JPEG: the libvips road" in done.stdout, done.stdout[-2000:]
    print("without dfv_core.dll: the same")
else:
    assert not im.native.available
print("ok")
