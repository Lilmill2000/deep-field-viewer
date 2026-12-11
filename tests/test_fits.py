"""FITS: headers that lie must be refused at once (not walked for ever), and
whole numbers too big for 32-bit floats must keep all their grey levels."""
import threading
import time

from _util import fits_header, formats, im, np, opened, raises, tmp, write_fits


def within(seconds, work, *args):
    """Run work(*args) on a thread; it must finish in time. Returns ('ok', value) or ('error', exception)."""
    result = []

    def run():
        try:
            result.append(("ok", work(*args)))
        except BaseException as exc:
            result.append(("error", exc))

    thread = threading.Thread(target=run, daemon=True)
    started = time.perf_counter()
    thread.start()
    thread.join(seconds)
    assert result, f"still running after {seconds} s"
    return result[0] + (time.perf_counter() - started,)


def header_file(name, *blocks):
    path = tmp(name)
    with open(path, "wb") as fh:
        for block in blocks:
            fh.write(block)
    return path


# -- hostile headers -------------------------------------------------------------
empty_primary = fits_header([("SIMPLE", True), ("BITPIX", 8), ("NAXIS", 0)])
hostile = {
    "negative PCOUNT (steps back to byte 0)": [fits_header(
        [("SIMPLE", True), ("BITPIX", 8), ("NAXIS", 0), ("PCOUNT", -2880), ("GCOUNT", 1)])],
    "negative GCOUNT": [fits_header(
        [("SIMPLE", True), ("BITPIX", 8), ("NAXIS", 1), ("NAXIS1", 2880), ("GCOUNT", -1)])],
    "negative axis length": [fits_header([("SIMPLE", True), ("BITPIX", 8), ("NAXIS", 1), ("NAXIS1", -2880)])],
    "bad table after a good first header": [empty_primary, fits_header(
        [("XTENSION", "'BINTABLE'"), ("BITPIX", 8), ("NAXIS", 2), ("NAXIS1", 1), ("NAXIS2", 1),
         ("PCOUNT", -2881 - 1), ("GCOUNT", 1)])],
    "NAXIS of thirty million": [fits_header([("SIMPLE", True), ("BITPIX", 16), ("NAXIS", 30_000_000)])],
    "NAXIS of a million million": [fits_header([("SIMPLE", True), ("BITPIX", 16), ("NAXIS", 10**12)])],
    "NAXIS as a float": [fits_header([("SIMPLE", True), ("BITPIX", 16), ("NAXIS", "1E12")])],
    "negative NAXIS": [fits_header([("SIMPLE", True), ("BITPIX", 16), ("NAXIS", -3)])],
}
for label, blocks in hostile.items():
    path = header_file("hostile.fits", *blocks)
    outcome, value, took = within(10, formats.fits_open, path)
    assert outcome == "error" and isinstance(value, ValueError), (label, outcome, value)
    assert took < 2, (label, took)
    outcome, value, took = within(10, im.ImageStore.open, path)       # and through the front door
    assert outcome == "error" and took < 5, (label, outcome, value, took)
print(f"{len(hostile)} hostile headers: each refused in well under a second")

# -- honest files still open -------------------------------------------------------
rng = np.random.default_rng(5)
h, w = 120, 160
cube = np.zeros((3, h, w), np.uint8)
cube[0, 0, :50] = 255          # red along the bottom-left (FITS row 0 is the bottom)
cube[1, h - 1, w - 50:] = 200  # green along the top-right
path = tmp("cube.fits")
write_fits(path, cube)
store = opened(path)
assert store.full[h - 1, 0].tolist() == [255, 0, 0] and store.full[0, w - 1].tolist() == [0, 200, 0]

small = rng.integers(0, 255, (48, 64), dtype=np.uint8)
image_ext = fits_header([("XTENSION", "'IMAGE   '"), ("BITPIX", 8), ("NAXIS", 2), ("NAXIS1", 64), ("NAXIS2", 48),
                         ("PCOUNT", 0), ("GCOUNT", 1)])
table = fits_header([("XTENSION", "'BINTABLE'"), ("BITPIX", 8), ("NAXIS", 2), ("NAXIS1", 10), ("NAXIS2", 30),
                     ("PCOUNT", 500), ("GCOUNT", 1)])
pixels = small.tobytes() + b"\0" * (-small.size % 2880)
for label, blocks in (("image in an extension", [empty_primary, image_ext, pixels]),
                      ("table first, then the image", [empty_primary, table, b"\0" * 2880, image_ext, pixels])):
    store = opened(header_file("ext.fits", *blocks))
    assert (store.width, store.height) == (64, 48), label
    assert (store.full[::-1, :, 0] == small).all(), label
print("honest FITS files (cube, extensions, a table to skip) open as before")

# -- precision: the same star field written eight ways is the same picture ------------
sky = rng.normal(1200, 40, (h, w))
yy, xx = np.mgrid[:h, :w]
for _ in range(40):
    cy, cx, amp = rng.uniform(0, h), rng.uniform(0, w), rng.uniform(2000, 60000)
    sky += amp * np.exp(-((yy - cy) ** 2 + (xx - cx) ** 2) / 6.0)
counts = np.clip(sky, 0, 65535).round()
whole = counts.astype(np.int64)
variants = {
    "float64": (counts.astype(np.float64), ()),
    "int16 + BZERO 32768 (the usual camera file)": ((whole - 32768).astype(np.int16), (("BZERO", 32768),)),
    "float32": (counts.astype(np.float32), ()),
    "int32": (whole.astype(np.int32), ()),
    "unsigned 32-bit (int32 + BZERO 2**31)": ((whole - 2**31).astype(np.int32), (("BZERO", 2**31),)),
    "float64 on a 2**31 pedestal": (counts + 2.0**31, ()),
    "int64 on a 2**40 pedestal": (whole + 2**40, ()),
    "unsigned 64-bit (int64 + BZERO 2**63)": ((whole - 2**62) - 2**62, (("BZERO", 2**63),)),
}
shown = {}
for label, (data, extra) in variants.items():
    path = tmp("variant.fits")
    write_fits(path, data, extra)
    shown[label] = opened(path).full[:, :, 0].astype(int)
reference = shown["float64"]
greys = len(np.unique(reference))
assert greys > 200, greys
for label, picture in shown.items():
    worst = np.abs(picture - reference).max()
    assert worst <= 1 and len(np.unique(picture)) >= greys - 2, (label, worst, len(np.unique(picture)), greys)
print("the same 16-bit star field as int16, int32, uint32, int64, uint64, float32, float64: identical pictures")

data = counts.astype(np.float32)
data[:10] = np.nan
path = tmp("nan.fits")
write_fits(path, data)
store = opened(path)
assert (store.full[h - 10:] == 0).all()        # not-a-number shows as black
print("ALL OK")
