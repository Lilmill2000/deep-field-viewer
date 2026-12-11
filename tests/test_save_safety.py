"""A save that can't work is refused before any work is done, in words that say
what to do: a picture too big for the format, an encoder that needs more memory
than is free, a file that can't be replaced. Whatever happens, no '.part' file
stays behind. And the source's EXIF (with its orientation tag) never rides
along, whichever road the pixels take."""
import os
import stat

import tifffile
from PIL import Image

from _util import formats, im, np, opened, photo, raises, tmp

MB = 1 << 20
H, W = 400, 600                 # 0.69 MB of pixels
pic = photo(H, W, seed=21)
src = tmp("src.tif")
tifffile.imwrite(src, pic, photometric="rgb", resolution=(300, 300), resolutionunit="INCH")
store = opened(src)
RAW = H * W * 3


def path_for(key, name="out"):
    return tmp(name + formats.SAVE[key].ext)


def export(key, name="out", source=None, **kw):
    out = path_for(key, name)
    return out, im.export_image(source or store, out, fmt=key, **kw)


def pillow(path):
    with Image.open(path) as f:
        return np.asarray(f.convert("RGB"))


def leftovers():
    return [f for f in os.listdir(os.path.dirname(src)) if ".part" in f or ".rotating." in f]


def refused(key, name="refused", source=None, **kw):
    """The export must be turned down before it starts: no progress, no file, nothing left."""
    seen = []
    error = raises(ValueError, export, key, name, source, on_progress=seen.append, **kw)
    assert not seen and not os.path.exists(path_for(key, name)) and not leftovers(), (key, seen, leftovers())
    return str(error)


# -- the format's own limit on pixels in all (QOI) --------------------------------------------
qoi = formats.SAVE["qoi"]
im.check_size(qoi, 19_999, 20_000)
text = str(raises(ValueError, im.check_size, qoi, 20_000, 20_000))
assert "QOI" in text and "399,999,999 pixels" in text and "20,000 x 20,000" in text and "TIFF or PNG" in text, text
im.check_size(formats.SAVE["png"], 100_000, 100_000)
print("QOI: 400 million pixels are refused by check_size, as a side too long is for other formats")

# -- memory: asked before encoding, on both roads -------------------------------------------------
real_ram = im.available_ram
try:
    im.available_ram = lambda: 10 * MB          # of which 60% may be used: 6 MB
    # Straight from the loaded pixels: JPEG 2000 takes 11 times the picture, 7.6 MB.
    text = refused("jp2")
    assert "JPEG 2000" in text and "600 x 400 px" in text and "TIFF, PNG or JPEG" in text and "memory" in text, text
    assert "lossless JPEG 2000" in refused("jp2", lossless=True)
    assert "lossless WebP" in refused("webp", lossless=True)       # the streamed formats are asked too
    assert "AVIF" in refused("avif")
    for key in ("webp", "gif", "jxl", "qoi", "png", "tiff", "jpeg", "bmp"):   # these fit
        out, info = export(key)
        assert info["from_ram"] and os.path.getsize(out) > 0, key
    # The same test, for the window to make before it asks for a file name.
    assert "JPEG 2000" in str(raises(ValueError, im.check_memory, formats.SAVE["jp2"], W, H))
    im.check_memory(formats.SAVE["gif"], W, H)
    im.check_memory(formats.SAVE["png"], 10**6, 10**6)             # PNG and TIFF are never refused
    # A picture that has to be made first is held whole for an "array" format: GIF then
    # needs 1 + 4 times its pixels. Refused before the turning starts.
    im.available_ram = lambda: 5 * MB + MB // 2
    kw = dict(box=(300, 200, 400, 300), out_size=(600, 450), angle=12.0)
    text = refused("gif", **kw)
    assert "GIF" in text and "600 x 450 px" in text, text
    assert "GIF" in str(raises(ValueError, im.check_memory, formats.SAVE["gif"], 600, 450, built=True))
    im.check_memory(formats.SAVE["gif"], 600, 450)
    out, info = export("jpeg", **kw)                                # streamed: needs next to nothing
    assert (info["width"], info["height"]) == (600, 450)
    # With almost nothing free, PNG and TIFF are still written (by libvips, piece by piece),
    # and the uncompressed formats, which copy one band at a time, don't mind either.
    im.available_ram = lambda: MB // 8
    out, info = export("png", "low")
    assert np.array_equal(pillow(out), pic) and formats.read_png_slabs(out) is None      # not write_png's work
    out, info = export("tiff", "low")
    with tifffile.TiffFile(out) as tif:
        assert tif.is_bigtiff and np.array_equal(tif.asarray(), pic)                     # libvips' file
    for key in ("bmp", "ppm", "fits"):
        out, info = export(key, "low", box=(300, 200, 301, 200))    # a crop: not copied whole either
        assert (info["width"], info["height"]) == (301, 200)
    assert "QOI" in refused("qoi")
    # A picture too wide for JPEG: the advice doesn't name JPEG.
    wide = tmp("wide.tif")
    tifffile.imwrite(wide, np.zeros((2, 65_501, 3), np.uint8), photometric="rgb")
    text = refused("jp2", source=opened(wide))
    assert "TIFF or PNG can be written" in text and "JPEG can" not in text, text
finally:
    im.available_ram = real_ram
out, info = export("jp2")       # with real memory it is saved
print("memory: encoders that need many times the picture are refused when it isn't free, with formats that work named")

# -- a target that can't be replaced: said before encoding, nothing left behind ---------------------
for key in ("jpeg", "png", "tiff", "jxl", "bmp"):
    out, info = export(key, "print")
    with open(out, "rb") as viewer:                 # the last export is still open in some viewer
        before = viewer.read()
        seen = []
        error = raises(ValueError, export, key, "print", on_progress=seen.append)
        text = str(error)
        assert os.path.basename(out) in text and "open in another program" in text and "another name" in text, text
        assert not seen and not leftovers(), (key, seen, leftovers())
    with open(out, "rb") as fh:
        assert fh.read() == before                  # and the old file is as it was
    export(key, "print")                            # closed: replaced as usual
    os.chmod(out, stat.S_IREAD)
    try:
        error = raises(ValueError, export, key, "print")
        assert "read-only" in str(error) and "another name" in str(error) and not leftovers(), str(error)
    finally:
        os.chmod(out, stat.S_IWRITE | stat.S_IREAD)
text = str(raises(ValueError, im.export_image, store, os.path.join(tmp("no such folder"), "a.png"), fmt="png"))
assert "doesn't exist" in text and "another place" in text, text
os.makedirs(tmp("a folder.png"))
text = str(raises(ValueError, im.export_image, store, tmp("a folder.png"), fmt="png"))
assert "is a folder" in text, text
assert not leftovers()

# If the swap fails all the same (the file was opened while the picture was being written), the
# finished '.part' is not left lying there at full size.
real_replace = os.replace


def stuck(a, b):
    raise PermissionError(13, "Access is denied")


os.replace = stuck
try:
    error = raises(ValueError, export, "png", "swap")
    assert "swap.png" in str(error) and "open in another program" in str(error), str(error)
    assert not leftovers() and not os.path.exists(path_for("png", "swap"))
finally:
    os.replace = real_replace
with open(path_for("png", "stale") + ".part", "wb") as fh:  # left by a crash long ago: just written over
    fh.write(b"junk")
out, info = export("png", "stale")
assert np.array_equal(pillow(out), pic) and not leftovers()
print("a file that is open elsewhere or read-only: refused up front in plain words, no .part left, old file intact")

# -- a picture read from its file can't be saved over that file; one held in memory can -------------
own = tmp("own.jpg")
Image.fromarray(pic).save(own, quality=90)
with open(own, "rb") as fh:
    before = fh.read()
streamed = opened(own, ram=1)
assert streamed.full is None
text = str(raises(ValueError, im.export_image, streamed, own, fmt="jpeg"))
assert "own.jpg" in text and "another name" in text and not leftovers(), text
with open(own, "rb") as fh:
    assert fh.read() == before
held = opened(own)
info = im.export_image(held, own, fmt="jpeg", quality=80)
assert info["bytes"] == os.path.getsize(own) != len(before)
print("saving over the file being read from is refused; over a file held in memory it works")

# -- EXIF stays behind on both roads; profile and resolution go along -----------------------------
tagged = tmp("sideways.jpg")
exif = Image.Exif()
exif[274] = 6                   # "turn me a quarter"
exif[0x010F] = "CameraMaker"
exif[0x8298] = "(c) someone"
profile = im.srgb_profile_bytes()
Image.fromarray(pic).save(tagged, quality=92, exif=exif, dpi=(300, 300), icc_profile=profile)
for label, source in (("held", opened(tagged)), ("streamed", opened(tagged, ram=1)), ("path", tagged)):
    for key in ("jpeg", "webp", "png", "tiff", "avif"):
        out = path_for(key, "meta")
        info = im.export_image(source, out, (200, 200, 300, 200), fmt=key)
        with Image.open(out) as f:
            tags = f.getexif()
            assert f.size == (300, 200), (label, key, f.size)
            assert tags.get(274) in (None, 1), (label, key, tags.get(274))      # saved as shown: nothing to turn
            assert tags.get(0x010F) is None and tags.get(0x8298) is None, (label, key, dict(tags))
            assert f.info.get("icc_profile"), (label, key)
            if key in ("jpeg", "png", "tiff"):
                assert abs(f.info["dpi"][0] - 300) < 0.01 and info["ppi"] == 300, (label, key, f.info.get("dpi"))
low = opened(src, ram=1)        # the TIFF, read through libvips this time: the same 300 ppi, to the last digit
assert low.full is None and low.ppi == store.ppi == 300
assert im.export_image(low, tmp("low.jpg"), fmt="jpeg")["ppi"] == 300
print("EXIF and the orientation tag stay behind, from memory and streamed alike; profile and resolution are kept")
print("ok")
