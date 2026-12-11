"""A load that goes wrong must still end: `done` set, `error` set, the file free
to delete, and the bands not yet started called off. Also what export_image
does with a store that failed, was cancelled, or has no pixels."""
import os
import threading
import time

import tifffile

from _util import can_delete, formats, im, load, np, opened, photo, png_chunk, raises, tmp


def must_fail(path, kind=BaseException, **kw):
    """The load ends with an error of this kind, the loader thread is gone and
    the file can be deleted while the failed store is still held."""
    store = load(path, timeout=20, **kw)
    assert store.error is not None, f"{os.path.basename(path)} loaded without error"
    assert isinstance(store.error, kind), repr(store.error)
    # export_image waits on `done`: it must come straight back with the same error.
    assert raises(type(store.error), im.export_image, store, tmp("never.png"), fmt="png") is store.error
    assert can_delete(path), f"{os.path.basename(path)} is still held open after the failed load"
    return store


def damage(path, offset, count, fill=0xFF):
    with open(path, "r+b") as fh:
        fh.seek(offset)
        fh.write(bytes([fill]) * count)


def strips(path):
    with tifffile.TiffFile(path) as tif:
        return list(zip(tif.pages[0].dataoffsets, tif.pages[0].databytecounts))


pixels = photo(1024, 600)

# -- damaged TIFF strips and tiles ---------------------------------------------
for label, kw, hit in (("zlib strips", dict(compression="zlib", rowsperstrip=128), [3]),
                       ("zlib strips, three bad", dict(compression="zlib", rowsperstrip=128), [2, 4, 5]),
                       ("lzw strips", dict(compression="lzw", rowsperstrip=128), [3]),
                       ("zlib 37-row strips (decoded strip by strip)", dict(compression="zlib", rowsperstrip=37), [9]),
                       ("zlib tiles", dict(compression="zlib", tile=(256, 256)), [5])):
    path = tmp("bad.tif")
    tifffile.imwrite(path, pixels, photometric="rgb", **kw)
    good = opened(path)
    assert (good.full == pixels).all(), label
    del good
    where = strips(path)
    for i in hit:
        damage(path, *where[i])
    store = must_fail(path)
    assert "TIFF" in store.how and "libvips" not in store.how, (label, store.how)
print("damaged strips and tiles: load ends, error reported, file free")

# A download cut short: everything after the third strip is zeros.
path = tmp("cut.tif")
tifffile.imwrite(path, pixels, photometric="rgb", compression="lzw", rowsperstrip=128)
where = strips(path)
damage(path, where[3][0], os.path.getsize(path) - where[3][0], fill=0)
must_fail(path)

# -- damaged PNG slabs -----------------------------------------------------------
tall = photo(9000, 200, seed=2)        # three slabs of 4096 rows


def own_png(name="slabs.png"):
    path = tmp(name)
    formats.write_png(path, tall, threads=4)
    info = formats.read_png_slabs(path)
    assert info is not None and len(info["slabs"]) == 3, info
    return path, info["slabs"]


path, slabs = own_png()
good = opened(path)
assert good.how == "parallel PNG" and (good.full == tall).all()
del good
damage(path, slabs[1][0], slabs[1][1])                       # not a deflate stream at all
must_fail(path)

path, slabs = own_png()
damage(path, slabs[2][0] + 40, 40, fill=0x55)                # a deflate stream that goes wrong part-way
must_fail(path)
print("damaged PNG slabs: load ends, error reported, file free")

# -- a band that runs out of memory ----------------------------------------------
path, slabs = own_png()
real_slab = formats.read_png_slab


def slab_out_of_memory(buffer, info, index, out):
    if index:
        raise MemoryError("stand-in for a band that could not get its memory")
    return real_slab(buffer, info, index, out)


formats.read_png_slab = slab_out_of_memory
try:
    # The parallel reader holds a slab's worth a worker: libvips reads the file instead,
    # a few rows at a time, and the picture is the same.
    store = load(path, timeout=20)
    assert store.error is None and "libvips" in store.how, (store.error, store.how)
    assert can_delete(path), "slabs.png is still held open after the second reader"
finally:
    formats.read_png_slab = real_slab

path = tmp("mem.tif")
tifffile.imwrite(path, pixels, photometric="rgb", compression="zlib", rowsperstrip=128)
real_half, calls = im._half, []


def half_out_of_memory(a):
    calls.append(1)
    if len(calls) > 3:
        raise MemoryError("stand-in for a band that could not get its memory")
    return real_half(a)


im._half = half_out_of_memory
try:
    must_fail(path, MemoryError)
finally:
    im._half = real_half
print("MemoryError in a band: load ends, error reported, file free")

# -- after the first failure the bands not yet started are called off ------------
many = photo(128 * 64, 64, seed=3)
path = tmp("many.tif")
tifffile.imwrite(path, many, photometric="rgb", compression="zlib", rowsperstrip=128)
damage(path, *strips(path)[1])
store = must_fail(path, workers=1)
assert len(store.band_done) == 64 and store.band_done.sum() < 8, int(store.band_done.sum())
print(f"after a failure: {int(store.band_done.sum())} of 64 bands were decoded, the rest called off")

# -- nothing is left running -------------------------------------------------------
time.sleep(0.2)
assert [t.name for t in threading.enumerate()] == ["MainThread"], threading.enumerate()

# -- a load that was called off part-way can't be saved; one called off after it finished can ----
path = tmp("whole.tif")
tifffile.imwrite(path, many, photometric="rgb", compression="zlib", rowsperstrip=128)
real_band = im.ImageStore._band


def band_then_cancel(self, b, fill):
    real_band(self, b, fill)
    if b == 5:
        self.cancel()


im.ImageStore._band = band_then_cancel
try:
    part = load(path, workers=1)
finally:
    im.ImageStore._band = real_band
assert part.error is None and part.cancelled and not part.band_done.all()
message = str(raises(ValueError, im.export_image, part, tmp("part.png"), fmt="png"))
assert "not loaded completely" in message, message
stop = threading.Event()
stop.set()   # the window closing while a save waits: that is a cancel, not an error
raises(im.Cancelled, im.export_image, part, tmp("part.png"), fmt="png", cancel=stop)
assert not os.path.exists(tmp("part.png")) and not os.path.exists(tmp("part.png.part"))

whole = opened(path)
whole.cancel()                           # too late to matter: every band is in
info = im.export_image(whole, tmp("whole.png"), fmt="png")
assert (opened(info["path"]).full == many).all()
print("cancelled loads: half-loaded refused, fully loaded saved")

# -- files that claim to have no pixels -------------------------------------------
path = tmp("zero_height.png")
with open(path, "wb") as fh:
    fh.write(b"\x89PNG\r\n\x1a\n" + png_chunk(b"IHDR", b"\0\0\0\x40" + b"\0\0\0\0" + b"\x08\x02\0\0\0")
             + png_chunk(formats.PNG_SLAB_CHUNK, b"\x01\0\0\0\x80") + png_chunk(b"IDAT", b"\0\0\0\x01")
             + png_chunk(b"IEND", b""))
assert formats.read_png_slabs(path) is not None     # it does look like one of the app's own
assert "no pixels" in str(raises(ValueError, im.ImageStore.open, path))

for name, value in (("ImageWidth", 0), ("ImageLength", 0)):
    path = tmp("zero.tif")
    tifffile.imwrite(path, np.zeros((8, 8, 3), np.uint8), photometric="rgb")
    with tifffile.TiffFile(path, mode="r+") as tif:
        tif.pages[0].tags[name].overwrite(value)
    raises(Exception, im.ImageStore.open, path)      # refused by one reader or another, never opened empty
    assert can_delete(path)
print("zero-size headers: refused")
print("ALL OK")
