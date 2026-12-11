"""The memory budget covers everything a load takes, not just the pixels kept:
formats decoded whole are refused from their header when they won't fit, the
band-by-band loaders run only as many workers as there is room for (or hand
over to libvips), and an SVG can't ask for a canvas of any size it likes."""
import struct
import time

import imagecodecs
import tifffile
from PIL import Image

from _util import formats, halved, im, limit_memory, load, np, opened, peak_mb, photo, pyramid_ok, raises, tmp

limit_memory(6)   # a regression gets a MemoryError here instead of the PC's memory
MB = 1 << 20

# -- formats that are decoded whole: sized up from the header first ---------------------
H, W = 400, 600
pic = photo(H, W, seed=2)
real = pic.astype(np.float32) / 255
samples = {
    "a.jxl": imagecodecs.jpegxl_encode(pic, lossless=True),
    "a.jp2": imagecodecs.jpeg2k_encode(pic, codecformat="jp2", reversible=True),
    "a.j2k": imagecodecs.jpeg2k_encode(pic, codecformat="j2k", reversible=True),
    "a.jxr": imagecodecs.jpegxr_encode(pic),
    "a.exr": imagecodecs.exr_encode(real),
    "a.hdr": imagecodecs.rgbe_encode(real),
    "a.qoi": imagecodecs.qoi_encode(pic),
    "a.jls": imagecodecs.jpegls_encode(pic),
}
for name, blob in samples.items():
    with open(tmp(name), "wb") as fh:
        fh.write(bytes(blob))
for name in ("a.ppm", "a.bmp", "a.tga", "a.pcx", "a.sgi", "a.dds"):
    Image.fromarray(pic).save(tmp(name))
    samples[name] = None
for name in samples:
    path = tmp(name)
    store = opened(path, ram=64 * MB)                       # room enough: opens as ever
    assert (store.width, store.height) == (W, H), name
    del store
    before = peak_mb()
    error = raises(formats.TooBig, im.ImageStore.open, path, ram=MB)   # 0.6 MB to spare for a 0.7 MB picture
    text = str(error)
    assert isinstance(error, ValueError) and "600 x 400 px" in text and " MB" in text, text
    assert "Close other programs" in text and "0.0" not in text, text
    assert peak_mb() - before < 8, (name, peak_mb() - before)
    rgb, info = formats.decode(path)                        # no budget given: no limit
    assert rgb.shape == (H, W, 3)
print(f"{len(samples)} whole-file formats: refused from the header when over budget, in plain words")

# A few bytes of header claiming 50,000 x 50,000 px: refused at once, nothing reserved.
side = 50_000
claims = {
    "claim.ppm": b"P6\n%d %d\n255\n" % (side, side),
    "claim.pgm": b"P5\n%d %d\n65535\n" % (side, side),
    "claim.bmp": (b"BM" + struct.pack("<IHHI", 54, 0, 0, 54)
                  + struct.pack("<IiiHHIIiiII", 40, side, side, 1, 24, 0, 0, 2835, 2835, 0, 0)),
    "claim.tga": struct.pack("<BBBHHBHHHHBB", 0, 0, 2, 0, 0, 0, 0, 0, side, side, 24, 0x20),
    "claim.qoi": b"qoif" + struct.pack(">IIBB", side, side, 3, 0) + bytes(8),
    "claim.psd": b"8BPS" + struct.pack(">H6xHIIHH", 1, 3, side, side, 8, 3) + bytes(14),
    "claim.hdr": b"#?RADIANCE\nFORMAT=32-bit_rle_rgbe\n\n-Y %d +X %d\n" % (side, side),
    "claim.sgi": struct.pack(">HBBHHHHii", 474, 0, 1, 3, side, side, 3, 0, 255) + bytes(492),
}
for name, head in claims.items():
    path = tmp(name)
    with open(path, "wb") as fh:
        fh.write(head)
    before, started = peak_mb(), time.perf_counter()
    error = raises(formats.TooBig, im.ImageStore.open, path, ram=1024 * MB)
    assert "50,000 x 50,000 px" in str(error) and " GB" in str(error), str(error)
    assert peak_mb() - before < 40 and time.perf_counter() - started < 5, (name, peak_mb() - before)
print(f"{len(claims)} headers claiming 50,000 px a side: refused before anything is reserved")

# One frame of an animation is what gets shown, so one frame is what is counted.
frames = np.stack([pic[:100, :150]] * 6)
path = tmp("anim.jxl")
with open(path, "wb") as fh:
    fh.write(imagecodecs.jpegxl_encode(frames, lossless=True))
store = opened(path, ram=MB)
assert (store.width, store.height) == (150, 100) and (store.full == pic[:100, :150]).all()

# -- band-by-band loaders: each worker's own needs are counted ---------------------------
recorded = []


class CountingPool(im.ThreadPoolExecutor):
    def __init__(self, max_workers=None, *args, **kw):
        recorded.append(max_workers)
        super().__init__(max_workers, *args, **kw)


im.ThreadPoolExecutor = CountingPool
side = 2048
big = photo(side, side, seed=4)                            # 12.6 MB of pixels, 16.7 MB with its small copies
cases = {}
cases["8-bit tiles"] = (tmp("tiles.tif"), dict(compression="lzw", tile=(512, 512)), big)
cases["16-bit tiles"] = (tmp("tiles16.tif"), dict(compression="lzw", tile=(512, 512)), big.astype(np.uint16) * 257)
cases["8-bit strips"] = (tmp("strips.tif"), dict(compression="zlib", rowsperstrip=128), big)
for label, (path, kw, pixels) in cases.items():
    tifffile.imwrite(path, pixels, photometric="rgb", **kw)

    recorded.clear()                                       # plenty of memory: every worker asked for
    store = opened(path, workers=6, ram=1024 * MB)
    assert store.top == 0 and "libvips" not in store.how and recorded[:1] == [6], (label, store.how, recorded)
    assert (store.full == big).all()

    recorded.clear()                                       # room for the picture and for some workers only
    store = opened(path, workers=64, ram=30 * MB)
    assert store.top == 0 and "libvips" not in store.how, (label, store.top, store.how)
    assert recorded and 1 <= recorded[0] < 64, (label, recorded)
    assert (store.full == big).all()

    store = opened(path, workers=6, ram=8 * MB)            # half-size copy only, and no room for a whole band
    assert store.top == 1 and store.full is None, (label, store.top)
    if "tiles" in label:
        assert "libvips" in store.how, (label, store.how)  # a band of 512 rows is 3 MB, a tile nearly 1 MB more
    assert pyramid_ok(store)
    assert np.abs(store.levels[1].astype(int) - halved(big, 1)).max() <= 1, label
    del store
print("TIFF bands: all workers when there is room, fewer when it is tight, libvips when one band won't fit")

path = tmp("own.png")
formats.write_png(path, big)
store = opened(path, workers=6, ram=1024 * MB)
assert store.how == "parallel PNG" and (store.full == big).all()
store = opened(path, workers=6, ram=8 * MB)
assert store.top == 1 and pyramid_ok(store)
assert np.abs(store.levels[1].astype(int) - halved(big, 1)).max() <= 1
del store
im.ThreadPoolExecutor = CountingPool.__mro__[1]

# A TIFF stored as one strip the height of the picture: its only band is the whole file.
path = tmp("one_strip.tif")
tifffile.imwrite(path, big[:, :, 0], photometric="minisblack", compression="zlib", rowsperstrip=2048)
store = load(path, workers=4, ram=8 * MB)
assert store.error is None and store.top == 1 and pyramid_ok(store), (store.how, store.error)
print("own PNG and one-strip TIFF under the same squeeze: loaded through whichever road fits")

# -- SVG: the drawing chooses its own canvas, so there is a limit ---------------------------
def svg(width, height):
    path = tmp("canvas.svg")
    with open(path, "w", encoding="ascii") as fh:
        fh.write(f'<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}">'
                 f'<rect width="{width}" height="{height}" fill="#246"/></svg>')
    return path


store = opened(svg(300, 200))                              # small drawings are drawn enlarged, to look into
assert (store.width, store.height) == (4200, 2800) and store.full[100, 150].tolist() == [0x22, 0x44, 0x66]
store = opened(svg(5000, 3000))                            # big ones at their own size
assert (store.width, store.height) == (5000, 3000)
store = opened(svg(20_000, 8))                             # and never past the limit
assert (store.width, store.height) == (20_000, 8)
store = opened(svg(30_000, 8))                             # a long thin banner is fine
assert store.width == 30_000
for width, height in ((100_000, 100_000), (40_000, 8), (8, 2_000_000)):
    started = time.perf_counter()
    error = raises(ValueError, im.ImageStore.open, svg(width, height), ram=2048 * MB)
    assert "32,767" in str(error) and "SVG" in str(error), str(error)
    assert time.perf_counter() - started < 5
print("SVG: canvases over 32,767 px a side refused at once, ordinary ones drawn")
print("ALL OK")
