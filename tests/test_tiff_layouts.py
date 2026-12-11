"""TIFF layouts: compressions libvips lacks are read by the whole-image
reader instead of coming out black; one giant strip; odd bit depths; planes
stored apart; the memory-mapped road for every plain uncompressed file; a
resolution with no unit; pyramids of very thin pictures; and files that are
missing, locked, empty or cut short, each refused in plain words."""
import ctypes
import os

import pyvips
import tifffile

from _util import can_delete, formats, im, np, opened, photo, pyramid_ok, raises, tmp

H, W = 120, 176
rgb = photo(H, W)
grey = rgb[:, :, 1]
RAM = 8 << 30


def shown(data, name="t.tif", **kw):
    path = tmp(name)
    kw.setdefault("photometric", "rgb" if data.ndim == 3 and data.shape[-1] in (3, 4) else "minisblack")
    tifffile.imwrite(path, data, **kw)
    return opened(path)


def same(store, want, tolerance=0):
    want = want if want.ndim == 3 else np.repeat(want[:, :, None], 3, 2)
    return store.full.shape == want.shape and np.abs(store.full.astype(int) - want).max() <= tolerance


# -- compressions libvips has no decoder for ----------------------------------------------
# (zstd and LZMA are what tifffile, GDAL and some scanners write.) Strips or
# tiles go the parallel road; the layouts only libvips took before (planes
# apart, one huge strip, turned pictures) are now read whole by tifffile.
for codec in ("zstd", "lzma"):
    store = shown(rgb, compression=codec, rowsperstrip=16)
    assert store.how == f"{codec} TIFF" and same(store, rgb), store.how
    tall = np.ascontiguousarray(np.tile(rgb, (40, 1, 1))[:4500, :64])          # one strip of 4,500 rows
    store = shown(tall, compression=codec, rowsperstrip=4500)
    assert store.how == f"{codec} TIFF read whole" and same(store, tall), store.how
    assert not store.streamable
    store = shown(np.moveaxis(rgb, 2, 0).copy(), compression=codec, planarconfig="separate", photometric="rgb")
    assert "read whole" in store.how and same(store, rgb), store.how
    store = shown(rgb, compression=codec, extratags=[(274, "H", 1, 6, True)])   # stored on its side
    assert "read whole" in store.how and same(store, np.ascontiguousarray(im._upright(rgb, 6))), store.how
    store = shown(grey.astype(np.uint16) * 257, compression=codec, extratags=[(274, "H", 1, 3, True)])
    assert same(store, grey[::-1, ::-1]) and store.bits == 16, store.how
    # Saving such a file without opening it would go through libvips: refused, not saved black.
    error = raises(ValueError, im.export_image, tmp("t.tif"), tmp("out.png"), fmt="png")
    assert "Open it and save from there" in str(error), str(error)
print("zstd and LZMA TIFFs in every layout: the right pixels, never black")

# The whole-image reader also does the kinds of TIFF the parallel road leaves to libvips.
palette = (np.arange(256, dtype=np.uint16)[None, :] * np.array([[257], [129], [65]], np.uint16))
store = shown(grey, compression="zstd", photometric="palette", colormap=palette)
want = np.stack([grey, (grey.astype(np.uint16) * 129 >> 8).astype(np.uint8), (grey.astype(np.uint16) * 65 >> 8).astype(np.uint8)], 2)
assert "read whole" in store.how and same(store, want, 1), store.how
store = shown(grey, compression="zstd", photometric="miniswhite", extratags=[(274, "H", 1, 3, True)])
assert same(store, 255 - grey[::-1, ::-1]), store.how
print("palette and white-is-zero TIFFs read whole: right colours")

# -- one compressed strip holding the whole picture ---------------------------------------
# libvips refuses to unpack more than about 50 MB in one go unless told the file is trusted.
big = np.zeros((4400, 4400, 3), np.uint8)
big[::7, :, 0], big[:, ::5, 1], big[100:200, 300:900] = 200, 90, (10, 20, 30)
for codec in ("zlib", "lzw", "packbits"):
    store = shown(big, compression=codec, rowsperstrip=4400)
    assert store.how == "TIFF via libvips" and store.error is None and (store.full == big).all(), codec
del big, store
print("a 58 MB picture in one compressed strip (deflate, LZW, PackBits) opens")

# -- odd bit depths ---------------------------------------------------------------------------
for bits in (2, 4, 10, 12, 14):
    top = (1 << bits) - 1
    values = (grey.astype(np.uint32) * top // 255).astype(np.uint8 if bits <= 8 else np.uint16)
    want = np.round(values * (255 / top)).astype(int)
    for layout in ({}, dict(rowsperstrip=16), dict(byteorder=">")):
        store = shown(values, bitspersample=bits, **layout)
        assert store.bits == bits and same(store, want, 1), (bits, layout, store.how)
        if bits > 8:        # beyond libvips: a save can't be streamed from the file, and says so
            assert not store.streamable
            error = raises(ValueError, im.export_image, tmp("t.tif"), tmp("out.png"), fmt="png")
            assert "Open it and save from there" in str(error), str(error)
    if bits < 8:        # and compressed, as libvips writes them
        for codec in ("lzw", "deflate", "packbits"):
            path = tmp("few.tif")
            pyvips.Image.new_from_array((values * (255 // top)).astype(np.uint8), interpretation="b-w").tiffsave(
                path, bitdepth=bits, compression=codec, predictor="none")
            store = opened(path)
            assert store.bits == bits and same(store, want, 1), (bits, codec, store.how)
bilevel = grey > 128
store = shown(bilevel, compression="packbits")
assert same(store, bilevel.astype(np.uint8) * 255), store.how
print("1-, 2-, 4-, 10-, 12- and 14-bit TIFFs fill black to white")

# -- planes stored apart, 64-bit samples --------------------------------------------------------
planes = np.moveaxis(rgb, 2, 0).copy()
for layout in (dict(tile=(32, 48)), dict(tile=(32, 48), compression="zlib"), dict(rowsperstrip=16, compression="lzw"), {}):
    assert same(shown(planes, planarconfig="separate", photometric="rgb", **layout), rgb), layout
    assert same(shown(planes.astype(np.uint16) * 257, planarconfig="separate", photometric="rgb", **layout), rgb), layout
assert same(shown(rgb / 255.0, tile=(32, 48), compression="zlib"), rgb, 1)
assert same(shown(grey.astype(np.uint64) * 72340172838076673), grey, 1)
assert same(shown((planes / 255).astype(np.float32), planarconfig="separate", photometric="rgb", tile=(32, 48)), rgb, 1)
print("planar tiled, float64 and uint64 TIFFs open")

# -- the memory-mapped road -----------------------------------------------------------------------
alpha = np.full((H, W), 255, np.uint8)
mapped = 0
for order in ("<", ">"):
    for label, data, want in (("grey 8", grey, grey), ("RGB 8", rgb, rgb), ("RGBA 8", np.dstack([rgb, alpha]), rgb),
                              ("grey 16", grey.astype(np.uint16) * 256 + 7, grey),
                              ("RGB 16", rgb.astype(np.uint16) * 256 + 7, rgb),
                              ("RGBA 16", np.dstack([rgb, alpha]).astype(np.uint16) * 257, rgb)):
        for rows in (H, 16):                       # one strip, or many laid end to end
            path = tmp("map.tif")
            tifffile.imwrite(path, data, byteorder=order, rowsperstrip=rows,
                             photometric="minisblack" if data.ndim == 2 else "rgb")
            probe = im.ImageStore(path)
            plan = probe._plan_tiff(4, RAM)
            assert plan["kind"] == "raw", (label, order, rows, plan["kind"])
            store = opened(path)
            assert same(store, want), (label, order, rows)
            assert store.how.endswith("uncompressed TIFF") and store.bits == data.dtype.itemsize * 8
            del store, probe, plan
            assert can_delete(path), (label, "the mapping was not let go")
            mapped += 1
# Strips with a gap between them can't be mapped as one block: still right, by the strip road.
path = tmp("gaps.tif")
tifffile.imwrite(path, rgb.astype(np.uint16) * 257, photometric="rgb", rowsperstrip=16)
with tifffile.TiffFile(path) as tif:
    offsets = list(tif.pages[0].dataoffsets)
    counts = list(tif.pages[0].databytecounts)
    where = tif.pages[0].tags["StripOffsets"].valueoffset
    raw = open(path, "rb").read()
strips = [raw[o:o + c] for o, c in zip(offsets, counts)]
with open(path, "r+b") as fh:
    fh.seek(0, 2)
    moved = []
    for strip in strips:
        fh.write(b"gap!")
        moved.append(fh.tell())
        fh.write(strip)
    fh.seek(where)
    fh.write(np.array(moved, "<u4").tobytes())
probe = im.ImageStore(path)
assert probe._plan_tiff(4, RAM)["kind"] == "tiff"
del probe
assert same(opened(path), rgb)
print(f"{mapped} plain uncompressed TIFFs (8/16-bit, 1-4 samples, both byte orders, one strip or many): memory-mapped")

# -- resolution ----------------------------------------------------------------------------------
path = tmp("ppi.tif")
tifffile.imwrite(path, rgb, photometric="rgb", resolution=(300, 300), resolutionunit="INCH")
with tifffile.TiffFile(path) as tif:
    where = tif.pages[0].tags["ResolutionUnit"].offset
with open(path, "r+b") as fh:                       # give the tag a private number: now no unit is recorded
    fh.seek(where)
    fh.write((65000).to_bytes(2, "little"))
with tifffile.TiffFile(path) as tif:
    assert "ResolutionUnit" not in tif.pages[0].tags
assert opened(path).ppi == 300.0                    # TIFF 6.0: no unit recorded means inches
tifffile.imwrite(path, rgb, photometric="rgb", resolution=(118.11, 118.11), resolutionunit="CENTIMETER")
assert abs(opened(path).ppi - 300.0) < 0.01
tifffile.imwrite(path, rgb, photometric="rgb", resolution=(72, 72), resolutionunit="NONE")
assert opened(path).ppi is None                     # "no unit" said outright: an aspect ratio, not a size
print("resolution: inches when the unit is left out, converted from centimetres, none when the file says none")

# -- very thin pictures ----------------------------------------------------------------------------
for shape in ((1, 5000), (5000, 1), (3, 9000), (9000, 2), (1, 1), (2, 2), (300, 5)):
    line = np.ascontiguousarray(np.resize(rgb, shape + (3,)))
    for layout in ({}, dict(compression="zlib")):
        store = shown(line, **layout)
        assert same(store, line), shape
        assert all(min(level.shape[:2]) >= 1 for level in store.levels), [level.shape for level in store.levels]
        assert pyramid_ok(store), shape
        assert store.level_for(0.001) == len(store.levels) - 1
    path = tmp("thin.png")
    pyvips.Image.new_from_array(line, interpretation="srgb").pngsave(path)
    store = opened(path)
    assert same(store, line) and all(min(level.shape[:2]) >= 1 for level in store.levels), shape
print("pictures one to a few pixels thin: no empty pyramid levels")

# -- files that can't be read, said plainly ---------------------------------------------------------
error = raises(FileNotFoundError, im.ImageStore.open, tmp("not_there.tif"))
assert "no longer there" in str(error), str(error)
error = raises(ValueError, im.ImageStore.open, os.path.dirname(tmp("x")))
assert "folder" in str(error), str(error)
for name in ("empty.tif", "empty.fits", "empty.jpg", "empty.png"):
    open(tmp(name), "wb").close()
    error = raises(formats.Damaged, im.ImageStore.open, tmp(name))
    assert "empty" in str(error) and "fresh copy" in str(error), str(error)

kernel = ctypes.windll.kernel32
kernel.CreateFileW.restype = ctypes.c_void_p
for name in ("locked.tif", "locked.fits", "locked.png"):
    path = tmp(name)
    if name.endswith("tif"):
        tifffile.imwrite(path, rgb, photometric="rgb", compression="lzw")
    elif name.endswith("png"):
        pyvips.Image.new_from_array(rgb, interpretation="srgb").pngsave(path)
    else:
        formats.write_fits(path, rgb)
    handle = kernel.CreateFileW(path, 0x80000000 | 0x40000000, 0, None, 3, 0x80, None)    # shared with nobody
    assert handle not in (None, ctypes.c_void_p(-1).value)
    try:
        error = raises(PermissionError, im.ImageStore.open, path)
        assert "another program has it open" in str(error) and "try again" in str(error), str(error)
    finally:
        kernel.CloseHandle(ctypes.c_void_p(handle))
    assert same(opened(path), rgb), name            # and once it is let go, it opens
print("missing, folder, empty and locked files: each says what is wrong and what to do")

kinds = {"uncompressed": {}, "uncompressed 16-bit": {}, "LZW strips": dict(compression="lzw", rowsperstrip=16),
         "deflate tiles": dict(compression="zlib", tile=(32, 48)), "zstd strips": dict(compression="zstd", rowsperstrip=16),
         "float32": dict(compression="zlib", rowsperstrip=16)}
for label, layout in kinds.items():
    data = rgb.astype(np.uint16) * 257 if "16" in label else (rgb / 255).astype(np.float32) if "float" in label else rgb
    path = tmp("cut.tif")
    tifffile.imwrite(path, data, photometric="rgb", **layout)
    whole = os.path.getsize(path)
    for keep in (whole - 1, whole * 6 // 10):
        with open(path, "r+b") as fh:
            fh.truncate(keep)
        error = raises(formats.Damaged, im.ImageStore.open, path)
        text = str(error)
        assert "incomplete" in text and f"{keep:,}" in text and f"{whole:,}" in text and "fresh copy" in text, (label, text)
        assert "decoder" not in text and "libvips" not in text and "Windows codecs" not in text, text
    with open(path, "r+b") as fh:                   # only the first bytes arrived
        fh.truncate(64)
    error = raises(formats.Damaged, im.ImageStore.open, path)
    assert "can't be opened" in str(error) and "fresh copy" in str(error), (label, str(error))
    assert can_delete(path), label
# A TIFF whose directory is at the end (as Pillow and libtiff write) loses it when cut short.
path = tmp("tail.tif")
from PIL import Image
Image.fromarray(rgb).save(path, compression="tiff_lzw")
with open(path, "r+b") as fh:
    fh.truncate(os.path.getsize(path) - 40)
error = raises(formats.Damaged, im.ImageStore.open, path)
assert "TIFF" in str(error) and "fresh copy" in str(error), str(error)
print(f"{len(kinds)} kinds of TIFF cut short: 'incomplete', with the byte counts; nothing shown half black")

# -- a reader that gives up part-way hands over to the next one ---------------------------------------
# (libvips is told to stop at the first error instead of painting the rest black.)
path = tmp("turned.tif")
tifffile.imwrite(path, rgb, photometric="rgb", compression="zlib", extratags=[(274, "H", 1, 3, True)])
real = im.ImageStore._load_vips


def gives_up(self, pool, futures, turn=1, strict=True):
    real(self, pool, futures, turn, strict)
    raise pyvips.Error("tiff2vips: read error (made up by the test)")


im.ImageStore._load_vips = gives_up
try:
    store = opened(path)
    assert store.how == "deflate TIFF read whole" and same(store, rgb[::-1, ::-1]) and pyramid_ok(store), store.how
    # With no second reader able to take it, the error is in plain words.
    whole = im.ImageStore._plan_whole_tiff
    im.ImageStore._plan_whole_tiff = lambda self, workers, ram: None
    try:
        store = im.ImageStore.open(path)
        assert store.done.wait(30)
        assert isinstance(store.error, formats.Damaged), store.error
        assert "damaged or incomplete" in str(store.error) and "made up by the test" in str(store.error)
    finally:
        im.ImageStore._plan_whole_tiff = whole
finally:
    im.ImageStore._load_vips = real
del store
assert can_delete(path)
print("libvips stopping part-way: the whole-image reader takes over, or the error says the file is damaged")
print("ALL OK")
