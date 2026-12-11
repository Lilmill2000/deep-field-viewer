"""What each encoder writes: a lossless JPEG 2000 really is, BMP / TGA / PPM come
straight from the array a band at a time, PDF pages and JPEGs keep full colour
detail, a lossless AVIF reads right in Windows, lossless WebP ignores the
quality box, a big TIFF becomes BigTIFF in time, progress stays inside 0-100,
and a cancel leaves nothing behind."""
import io
import os
import threading

import imagecodecs
import tifffile
from PIL import Image, JpegImagePlugin

from _util import formats, im, np, opened, photo, raises, rgb_profile, tmp, to_srgb

H, W = 240, 363                 # an odd width: BMP rows then need padding
pic = photo(H, W, seed=11)
src = tmp("src.tif")
tifffile.imwrite(src, pic, photometric="rgb", resolution=(300, 300), resolutionunit="INCH")
store = opened(src)


def export(key, name=None, source=None, **kw):
    out = tmp((name or "out_" + key) + formats.SAVE[key].ext)
    return out, im.export_image(source or store, out, fmt=key, **kw)


def pillow(path):
    with Image.open(path) as f:
        return np.asarray(f.convert("RGB"))


def leftovers():
    return [f for f in os.listdir(os.path.dirname(src)) if ".part" in f or ".rotating." in f]


# -- JPEG 2000: lossless means lossless ------------------------------------------------------
def blocks(seed):
    """Flat blocks of fully saturated colour: what OpenJPEG's lossless mode got wrong with its colour transform on."""
    rng = np.random.default_rng(seed)
    h, w = int(rng.integers(100, 260)), int(rng.integers(100, 260))
    cell = int(rng.integers(8, 60))
    cols = (rng.integers(0, 2, (h // cell + 1, w // cell + 1, 3)) * 255).astype(np.uint8)
    return np.ascontiguousarray(np.repeat(np.repeat(cols, cell, 0), cell, 1)[:h, :w])


assert formats.jp2_settings(90, True).get("mct") is False and formats.jp2_settings(100, False).get("mct") is False
still_broken = 0
for seed in (2, 10):
    hard = blocks(seed)
    path = tmp(f"blocks{seed}.tif")
    tifffile.imwrite(path, hard, photometric="rgb")
    s = opened(path)
    for kw in (dict(lossless=True), dict(quality=100)):
        out, info = export("jp2", f"blocks{seed}", source=s, **kw)
        with open(out, "rb") as fh:
            assert np.array_equal(imagecodecs.jpeg2k_decode(fh.read()), hard), (seed, kw)
        assert np.array_equal(pillow(out), hard) and np.array_equal(opened(out).full, hard), (seed, kw)
    theirs = imagecodecs.jpeg2k_encode(hard, codecformat="jp2", reversible=True)
    still_broken += not np.array_equal(imagecodecs.jpeg2k_decode(theirs), hard)
out, info = export("jp2", quality=90)                       # the lossy kind still works, and is lossy
assert 30 < 10 * np.log10(255**2 / ((pillow(out).astype(float) - pic) ** 2).mean()) < 99

# A small lossless file is read back before it is kept: a wrong one is refused, and nothing is left.
real_decode = imagecodecs.jpeg2k_decode
imagecodecs.jpeg2k_decode = lambda data, **kw: real_decode(data, **kw) ^ 1
try:
    error = raises(ValueError, export, "jp2", "refused", lossless=True)
    assert "JPEG 2000" in str(error) and "PNG, TIFF" in str(error), str(error)
    assert not os.path.exists(tmp("refused.jp2")) and not leftovers(), leftovers()
    export("jp2", "lossy_unchecked", quality=80)            # only the lossless kind is compared
    limit, formats.JP2_CHECK_MAX = formats.JP2_CHECK_MAX, H * W - 1
    export("jp2", "too_big_to_check", lossless=True)        # above the limit it is not read back
    formats.JP2_CHECK_MAX = limit
finally:
    imagecodecs.jpeg2k_decode = real_decode
print(f"JPEG 2000: lossless files exact and checked before they are kept "
      f"(OpenJPEG with its colour transform on still gets {still_broken} of 2 wrong here)")

# -- BMP, TGA, PPM: written from the array in bands --------------------------------------------
def codec(decode):
    def read(path):
        with open(path, "rb") as fh:
            return decode(fh.read())[..., :3]
    return read


def ppm_by_hand(path):
    with open(path, "rb") as fh:
        magic, size, top, pixels = fh.read().split(b"\n", 3)
    w, h = (int(n) for n in size.split())
    assert (magic, top) == (b"P6", b"255") and len(pixels) == w * h * 3
    return np.frombuffer(pixels, np.uint8).reshape(h, w, 3)


second_reader = {"bmp": codec(imagecodecs.bmp_decode), "tga": codec(imagecodecs.tga_decode), "ppm": ppm_by_hand}
formats.RAW_BAND = 50_000       # a few dozen rows a band, so this small picture takes many
crop_box = (150.5, 100, 201, 150)       # 201 px wide: padding of 1 byte a row in BMP; and not the full width
crop = pic[25:175, 50:251]
for key in formats.RAW_KEYS:
    seen = []
    out, info = export(key, on_progress=seen.append)
    assert np.array_equal(pillow(out), pic), key
    assert np.array_equal(second_reader[key](out), pic), key
    assert np.array_equal(opened(out).full, pic), key
    assert len(seen) > 5 and seen == sorted(seen) and seen[0] > 0 and seen[-1] == 100, (key, seen[:3], seen[-3:])
    out, info = export(key, "crop_" + key, box=crop_box)
    assert (info["width"], info["height"]) == (201, 150) and not info["resampled"]
    assert np.array_equal(pillow(out), crop) and np.array_equal(opened(out).full, crop), key
    for size in ((1, 1), (1, 7), (2, 3), (3, 2), (5, 1)):   # every padding there is, and single rows
        tiny = photo(size[1], size[0], seed=sum(size))
        path = tmp(f"tiny{size[0]}x{size[1]}.{key}")
        formats.write_raw(key, path, tiny, ppi=300)
        assert np.array_equal(pillow(path), tiny), (key, size)
with Image.open(tmp("out_bmp.bmp")) as f:
    assert abs(f.info["dpi"][0] - 300) < 0.01, f.info                 # the resolution travels in a BMP
    assert os.path.getsize(tmp("out_bmp.bmp")) == 54 + H * ((W * 3 + 3) & ~3)
for key in formats.RAW_KEYS:                                # cancelled between two bands: nothing left
    stop = threading.Event()
    calls = []
    error = raises(im.Cancelled, export, key, "stopped_" + key, cancel=stop,
                   on_progress=lambda p: (calls.append(p), len(calls) == 3 and stop.set()))
    assert len(calls) == 3 and not os.path.exists(tmp(f"stopped_{key}{formats.SAVE[key].ext}")) and not leftovers()
formats.RAW_BAND = 8 << 20
print("BMP, TGA, PPM: exact in three readers, any width, crops, progress as they go, cancel between bands")

# -- JPEG and PDF: full colour detail, sensible defaults ------------------------------------------
assert formats.SAVE["jpeg"].quality == 95
assert formats.jpeg_settings(95, 10_000_000)["optimize_coding"] is False       # the default: one pass
assert formats.jpeg_settings(98, 50_000_000)["optimize_coding"] is True        # top quality, ordinary size
assert formats.jpeg_settings(100, 50_000_001)["optimize_coding"] is False      # never for a huge picture
assert formats.jpeg_settings(40, 1000)["subsample_mode"] == "off"
out, info = export("jpeg")
with Image.open(out) as f:
    assert JpegImagePlugin.get_sampling(f) == 0 and f.info["dpi"] == (300, 300) and f.info.get("icc_profile")
    assert 64 < sum(f.quantization[0]) and max(f.quantization[0]) <= 16     # quality 95: not 100 (all ones), not 90
for quality in (40, 95, 100):
    out, info = export("pdf", quality=quality)
    with open(out, "rb") as fh:
        data = fh.read()
    start = data.index(b"stream", data.index(b"/DCTDecode")) + len(b"stream")
    start += 2 if data[start:start + 2] == b"\r\n" else 1
    with Image.open(io.BytesIO(data[start:data.index(b"endstream", start)])) as page:
        assert page.size == (W, H) and JpegImagePlugin.get_sampling(page) == 0, (quality, page.size)
print("JPEG: default quality 95 in one pass, 4:4:4; PDF pages 4:4:4 at every quality")

# -- lossless WebP: the quality box plays no part ------------------------------------------------
files = []
for quality in (1, 90, 100):
    out, info = export("webp", f"lossless_q{quality}", lossless=True, quality=quality)
    assert np.array_equal(pillow(out), pic), quality
    with open(out, "rb") as fh:
        files.append(fh.read())
assert files[0] == files[1] == files[2]
settings = formats.webp_settings(90, True)
assert settings == formats.webp_settings(5, True) and settings["lossless"] is True
# (Lossy WebP goes through the shared quality scale: test_encoder_settings.py checks the mapping.)
assert formats.webp_settings(90, False)["Q"] == 92 and formats.webp_settings(45, False)["Q"] == 61
print("lossless WebP: the same file whatever the quality box says")

# -- lossless AVIF: no profile, so that the tag Windows needs is written -----------------------
spec = formats.SAVE["avif"]
assert spec.carries_profile(False) and not spec.carries_profile(True)
patches = pic.copy()
patches[:40, :60], patches[:40, 60:120], patches[:40, 120:180] = (255, 0, 0), (0, 255, 0), (0, 0, 255)
adobe = rgb_profile("Adobe RGB (1998)", "adobe", 2.2)
windows = None
for name, icc in (("plain", None), ("srgb", im.srgb_profile_bytes()), ("adobe", adobe)):
    path = tmp(f"avif_{name}.tif")
    tifffile.imwrite(path, patches, photometric="rgb", iccprofile=icc)
    s = opened(path)
    out, info = export("avif", "lossless_" + name, source=s, lossless=True)
    with open(out, "rb") as fh:
        data = fh.read()
    head = data[:data.index(b"mdat")]
    assert b"nclx" in head and b"prof" not in head and b"rICC" not in head, name
    with Image.open(out) as f:
        assert not f.info.get("icc_profile"), name
    got = pillow(out)
    if name == "adobe":         # there is no way to keep it: converted, and the note says so
        assert "converted Adobe RGB (1998) to sRGB" in info["colour"] and "lossless AVIF" in info["colour"]
        for y, x in ((10, 10), (10, 70), (10, 130), (200, 300)):
            want = to_srgb(adobe, patches[y, x])
            assert np.abs(got[y, x].astype(int) - want).max() <= 2, (got[y, x], want)
    else:
        assert np.array_equal(got, patches), name
        assert "converted" not in info["colour"], info["colour"]
        try:
            seen_by_windows = imagecodecs.wic_decode(data)[..., :3]
        except Exception as exc:        # Windows' AV1 extension is not on every PC
            windows = f"not checked ({formats.plain(exc)})"
        else:
            assert np.array_equal(seen_by_windows, patches), name
            windows = "exact"
    out, info = export("avif", "lossy_" + name, source=s, quality=80)   # the lossy kind keeps a profile as before
    with Image.open(out) as f:
        kept = f.info.get("icc_profile")
    assert kept and (kept == adobe) == (name == "adobe"), name
    assert ("kept" in info["colour"]) == (name != "plain"), info["colour"]
print(f"lossless AVIF: sRGB with the colour tag and no profile, Adobe RGB converted; Windows' own decoder: {windows}")

# -- TIFF: BigTIFF before LZW can push a noisy picture past 4 GB -------------------------------
assert formats.TIFF_CLASSIC_MAX <= 2**32 / 1.4      # LZW makes pure noise 1.37 times bigger
out, info = export("tiff", "classic")
with tifffile.TiffFile(out) as tif:
    assert not tif.is_bigtiff
limit, formats.TIFF_CLASSIC_MAX = formats.TIFF_CLASSIC_MAX, H * W * 3 - 1
out, info = export("tiff", "big")
formats.TIFF_CLASSIC_MAX = limit
with tifffile.TiffFile(out) as tif:
    assert tif.is_bigtiff and np.array_equal(tif.asarray(), pic)
assert np.array_equal(opened(out).full, pic)
print("TIFF: classic while it is sure to fit, BigTIFF from 2.8 GB of pixels")

# -- every format: progress inside 0-100 and never backwards; what can't be stopped says so ----
turned = dict(box=(180, 120, 200, 120), out_size=(300, 180), angle=17.0)
for key, spec in formats.SAVE.items():
    for label, kw in (("whole", {}), ("bigger", dict(box=(180, 120, 100, 80), out_size=(250, 200))), ("turned", turned)):
        seen = []
        out, info = export(key, f"progress_{label}", on_progress=seen.append, **kw)
        values = [p for p in seen if p != -1]
        assert all(0 <= p <= 100 for p in values) and values == sorted(values), (key, label, seen)
        assert os.path.getsize(out) == info["bytes"] > 0
assert [k for k, f in formats.SAVE.items() if not f.can_cancel] == ["jxl", "jp2", "jxr", "gif", "qoi", "pdf"]
for key, spec in formats.SAVE.items():
    stop = threading.Event()
    stop.set()                                              # cancelled before it starts
    raises(im.Cancelled, export, key, "cancelled", cancel=stop)
    assert not os.path.exists(tmp("cancelled" + spec.ext)) and not leftovers(), (key, leftovers())
    for kw in ({}, turned):                                 # cancelled at its first sign of life
        stop = threading.Event()
        raises(im.Cancelled, export, key, "cancelled", cancel=stop, on_progress=lambda p: stop.set(), **kw)
        assert not os.path.exists(tmp("cancelled" + spec.ext)) and not leftovers(), (key, leftovers())
out = tmp("progress.fits")
seen = []
formats.write_fits(out, pic, on_progress=seen.append)
with open(out, "rb") as fh:
    assert b"ROWORDER= 'BOTTOM-UP'" in fh.read(2880)
assert seen and max(seen) == 100 and seen == sorted(seen)
print(f"{len(formats.SAVE)} formats: progress within 0-100, cancel leaves no file; six say they can't be stopped part-way")
print("ok")
