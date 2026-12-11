"""Samples of 10, 12 or 14 bits arrive inside 16-bit numbers (and 2 or 4 bits
inside 8): they must be shown at full brightness, and store.bits must say what
the file really holds. Also TIFF transparency: associated alpha is not applied twice."""
import imagecodecs
import tifffile

from _util import formats, im, np, opened, tmp

H, W = 64, 320
SRGB = imagecodecs.JPEGXL.TRANSFER_FUNCTION.SRGB
ramp =np.tile(np.linspace(0, 1, W), (H, 1))          # black to white, left to right


def levels(bits):
    return np.round(ramp * (2**bits - 1)).astype(np.uint16 if bits > 8 else np.uint8)


def want8(bits):
    """The ramp as the 8-bit picture the app should show for a file of this depth."""
    v = levels(bits).astype(np.int64)
    return v >> (bits - 8) if bits > 8 else v * 255 // (2**bits - 1)


def check(path, bits, how_has, tolerance=0):
    store = opened(path)
    assert store.bits == bits, f"{path}: bits {store.bits}, want {bits}"
    assert how_has in store.how, store.how
    grey = store.full[:, :, 0].astype(int)
    assert (store.full[:, :, 1] == store.full[:, :, 0]).all()
    assert grey.max() == 255 and grey.min() == 0, (path, grey.min(), grey.max())
    assert np.abs(grey - want8(bits)).max() <= tolerance, (path, np.abs(grey - want8(bits)).max())
    return store


# -- to_rgb8 itself ------------------------------------------------------------
out, bits = formats.to_rgb8(np.array([[0, 16, 4095, 4096, 65535]], np.uint16), 12)
assert bits == 12 and out[0, :, 0].tolist() == [0, 1, 255, 255, 255]   # past the declared range: clamped, not wrapped
out, bits = formats.to_rgb8(np.array([[0, 1, 15, 16, 255]], np.uint8), 4)
assert bits == 4 and out[0, :, 0].tolist() == [0, 17, 255, 255, 255]
for depth in (None, 8, 16):                            # full-range data is left exactly as it was
    out, bits = formats.to_rgb8(np.array([[0, 255, 256, 65535]], np.uint16), depth)
    assert bits == 16 and out[0, :, 0].tolist() == [0, 0, 1, 255]
    out, bits = formats.to_rgb8(np.array([[0, 15, 255]], np.uint8), depth)
    assert bits == 8 and out[0, :, 0].tolist() == [0, 15, 255]

# -- JPEG 2000 and JPEG XL -------------------------------------------------------
for bits in (10, 12):
    grey = levels(bits)
    path = tmp(f"g{bits}.jp2")
    with open(path, "wb") as fh:
        fh.write(imagecodecs.jpeg2k_encode(grey, codecformat="jp2", reversible=True, bitspersample=bits))
    check(path, bits, "JPEG 2000")
    path = tmp(f"rgb{bits}.jp2")
    with open(path, "wb") as fh:
        fh.write(imagecodecs.jpeg2k_encode(np.dstack([grey] * 3), codecformat="jp2", reversible=True,
                                           bitspersample=bits))
    check(path, bits, "JPEG 2000")
    # (Said to be sRGB: left to itself imagecodecs marks 16-bit input as linear
    # light, and a file that says so is shown through the display curve.)
    path = tmp(f"g{bits}.jxl")
    with open(path, "wb") as fh:
        fh.write(imagecodecs.jpegxl_encode(grey, lossless=True, bitspersample=bits, transfer=SRGB))
    check(path, bits, "JPEG XL")
path = tmp("g4.jxl")
with open(path, "wb") as fh:
    fh.write(imagecodecs.jpegxl_encode(levels(4), lossless=True, bitspersample=4, transfer=SRGB))
check(path, 4, "JPEG XL")
print("JPEG 2000 and JPEG XL at 4, 10 and 12 bits: full range, real depth reported")

# -- TIFF --------------------------------------------------------------------------
for bits in (2, 4, 10, 12, 14):
    path = tmp(f"g{bits}.tif")
    tifffile.imwrite(path, levels(bits), photometric="minisblack", bitspersample=bits, rowsperstrip=16)
    store = check(path, bits, f"{bits}-bit")
    assert "libvips" not in store.how
    path = tmp(f"rgb{bits}.tif")
    tifffile.imwrite(path, np.dstack([levels(bits)] * 3), photometric="rgb", bitspersample=bits, rowsperstrip=16)
    check(path, bits, f"{bits}-bit")
print("TIFF at 2, 4, 10, 12 and 14 bits: full range, real depth reported")

# -- controls: ordinary 8- and 16-bit files are untouched ---------------------------
path = tmp("g16.tif")
tifffile.imwrite(path, levels(16), photometric="minisblack", compression="zlib", rowsperstrip=16)
check(path, 16, "16-bit")
path = tmp("rgb8.tif")
tifffile.imwrite(path, np.dstack([levels(8)] * 3), photometric="rgb", compression="zlib", rowsperstrip=16)
check(path, 8, "deflate TIFF")
path = tmp("g16.jp2")
with open(path, "wb") as fh:
    fh.write(imagecodecs.jpeg2k_encode(levels(16), codecformat="jp2", reversible=True))
check(path, 16, "JPEG 2000")
path = tmp("g12.pgm")                                  # Pillow scales a 12-bit PGM itself
with open(path, "wb") as fh:
    fh.write(b"P5\n%d %d\n4095\n" % (W, H) + levels(12).astype(">u2").tobytes())
store = opened(path)
assert store.full.max() == 255 and store.full.min() == 0
print("8- and 16-bit controls unchanged")

# -- TIFF transparency -----------------------------------------------------------------
# Transparent pixels show the page colour (formats.PAGE, white) through them.
colour, alpha = (100, 60, 30), 128
page = [round(c * (255 - alpha) / 255) for c in formats.PAGE]            # the page's share of each pixel
pre = np.zeros((32, 48, 4), np.uint8)
pre[...] = colour + (alpha,)                           # already multiplied by its alpha
for label, kw, want in (("associated", dict(extrasamples=["ASSOCALPHA"]), np.add(colour, page)),
                        ("unassociated", dict(extrasamples=["UNASSALPHA"]), np.add((50, 30, 15), page))):
    for dtype in (np.uint8, np.uint16):
        data = pre if dtype is np.uint8 else pre.astype(np.uint16) * 257
        for layout in (dict(compression="zlib", rowsperstrip=16), dict(compression="lzw", tile=(16, 16)), {}):
            path = tmp("alpha.tif")
            tifffile.imwrite(path, data, photometric="rgb", **kw, **layout)
            store = opened(path)
            assert "libvips" not in store.how, store.how
            got = store.full[5, 5].astype(int)
            assert np.abs(got - want).max() <= 1, (label, dtype.__name__, layout, got)
grey = np.zeros((32, 48, 2), np.uint8)
grey[...] = (100, 128)
for kw, want in ((dict(extrasamples=["ASSOCALPHA"]), 100 + page[0]), (dict(extrasamples=["UNASSALPHA"]), 50 + page[0])):
    path = tmp("grey_alpha.tif")
    tifffile.imwrite(path, grey, photometric="minisblack", compression="zlib", **kw)
    store = opened(path)
    assert store.grey and abs(int(store.full[5, 5, 0]) - want) <= 1, (kw, store.full[5, 5])
print("TIFF alpha: associated gets the page under it, unassociated is laid on the page")
print("ALL OK")
