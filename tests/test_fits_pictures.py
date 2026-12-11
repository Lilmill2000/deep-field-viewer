"""FITS pictures: a stray dark pixel or a BLANK marker must not flatten the
stretch; rows come out the way ROWORDER says; cubes that are not colour show
their first plane; a negative BSCALE is not a negative; tile-compressed files
(fpack, astropy CompImageHDU) open; and what the FITS reader says about a FITS
file is the last word on it."""
import os

from _util import (deflated_zeros, fits_header, formats, im, np, opened, peak_mb, photo, raises, star_field, tmp,
                   write_fits, write_fits_tiles)

h, w = 200, 280
counts = np.round(star_field(h, w))             # sky near 200, stars up to 60,000; whole counts
SKY = np.s_[:30, :60]


def shown(data, extra=(), name="t.fits"):
    path = tmp(name)
    write_fits(path, data, extra)
    return opened(path).full


control = shown(counts.astype(np.float32))[:, :, 0].astype(int)
assert 45 < np.median(control[SKY]) < 85 and control.max() >= 250, (np.median(control[SKY]), control.max())

# -- the black point ---------------------------------------------------------------------
for label, edit in (("one dead pixel", lambda a: a.__setitem__((5, 5), -30000.0)),
                    ("a streak of dead pixels", lambda a: a.__setitem__((slice(40, 70), 7), -5000.0)),
                    ("a zero border", lambda a: a.__setitem__((slice(0, 3), slice(None)), 0.0))):
    data = counts.astype(np.float32) + 5000        # a pedestal, so the stray values lie far below the sky
    if "border" in label:
        data -= 5000                               # the usual stacked frame: sky a little above a border of zeros
    edit(data)
    got = shown(data)[:, :, 0].astype(int)
    untouched = np.ones((h, w), bool)
    untouched[::-1][data < np.median(data) - 150] = False          # FITS rows run bottom to top
    assert np.abs(got - control)[untouched].mean() < 3, (label, np.abs(got - control)[untouched].mean())
    assert (got[~untouched] == 0).all(), label     # the stray values are simply black
print("a dead pixel, a streak of them or a zero border does not wash the picture out")

# A finished picture with a thin black edge keeps its tones: its black is real.
finished = np.clip(0.12 + (counts - 200) / 60000 * 0.8 + np.random.default_rng(1).normal(0, 0.004, (h, w)), 0, 1)
finished[0, :50] = 0.0                              # under 0.1% of the pixels
got = shown(finished.astype(np.float32))[:, :, 0].astype(int)
want = np.round(finished[::-1] / np.percentile(finished, 99.995) * 255).clip(0, 255)
assert np.abs(got - want).max() <= 2, np.abs(got - want).max()
print("a finished picture with a thin black edge is not stretched again")

# A finished picture (already bright, no stray values) is still shown exactly as it was.
ready = photo(h, w)
assert (shown(np.moveaxis(ready, 2, 0)[:, ::-1].copy()) == ready).all()
grey16 = ready[:, :, 0].astype(np.int32) * 257 - 32768
got = shown(grey16[::-1].astype(np.int16), (("BZERO", 32768),))
assert np.abs(got[:, :, 0].astype(int) - ready[:, :, 0]).max() <= 1
print("display-ready FITS pictures are left alone")

# -- BLANK: whole numbers that mean "nothing was measured here" ------------------------------
stored = (counts - 32768).astype(np.int16)
stored[:40, :50] = -32768                          # a masked corner
got = shown(stored, (("BZERO", 32768), ("BLANK", -32768)))[:, :, 0].astype(int)
plain = shown((counts - 32768).astype(np.int16), (("BZERO", 32768),))[:, :, 0].astype(int)
kept = np.ones((h, w), bool)
kept[::-1][:40, :50] = False
assert np.abs(got - plain)[kept].max() <= 1, np.abs(got - plain)[kept].max()
assert (got[~kept] == 0).all()
# A BLANK value above the data must not become the white point either.
stored = counts.astype(np.int32)
stored[:40, :50] = 2**31 - 1
got = shown(stored, (("BLANK", 2**31 - 1),))[:, :, 0].astype(int)
plain = shown(counts.astype(np.int32))[:, :, 0].astype(int)
assert np.abs(got - plain)[kept].max() <= 1 and (got[~kept] == 0).all(), np.abs(got - plain)[kept].max()
# In a float file BLANK means nothing (the standard reserves it for whole numbers).
assert np.abs(shown(counts.astype(np.float32), (("BLANK", 200),))[:, :, 0].astype(int) - control).max() == 0
print("BLANK pixels are left out of the stretch and shown black")

# -- row order -------------------------------------------------------------------------------
ramp = np.zeros((h, w), np.uint8)
ramp[:20] = 250                                    # bright rows first in the file
assert (shown(ramp)[-20:] == 250).all() and (shown(ramp)[:20] == 0).all()                 # FITS default: bottom first
top = shown(ramp, (("ROWORDER", "'TOP-DOWN'"),))
assert (top[:20] == 250).all() and (top[-20:] == 0).all()
assert (shown(ramp, (("ROWORDER", "'BOTTOM-UP'"),))[-20:] == 250).all()
cube = np.moveaxis(ready, 2, 0).copy()
assert (shown(cube, (("ROWORDER", "'TOP-DOWN'"),)) == ready).all()
# What the app writes says which way up it is, and comes back the same.
path = tmp("saved.fits")
seen = []
formats.write_fits(path, ready, on_progress=seen.append)
with open(path, "rb") as fh:
    assert b"ROWORDER= 'BOTTOM-UP'" in fh.read(2880)
assert (opened(path).full == ready).all()
assert seen and max(seen) <= 100 and seen == sorted(seen), (max(seen), seen[:5])
print("ROWORDER is honoured when reading and written when saving; saving never reports more than 100%")

# -- cubes -----------------------------------------------------------------------------------
planes = np.stack([ready[::-1, :, 0], ready[::-1, :, 1], ready[::-1, :, 2], ready[::-1, ::-1, 0], ready[::-1, ::-1, 1]])
first = np.repeat(ready[:, :, :1], 3, 2)
for count, want in ((1, first), (2, first), (3, ready), (4, ready), (5, first)):
    got = shown(planes[:count].copy())
    assert got.shape == want.shape and (got == want).all(), f"{count} planes"
print("FITS cubes: 3 or 4 planes are colour (the first three), any other count shows the first plane in grey")

# -- negative BSCALE -------------------------------------------------------------------------
got = shown((-counts).astype(np.float32), (("BSCALE", -1.0),))[:, :, 0].astype(int)
assert np.abs(got - control).max() <= 1, np.abs(got - control).max()
got = shown((60000 - counts).astype(np.int32), (("BSCALE", -1), ("BZERO", 60000)))[:, :, 0].astype(int)
assert np.abs(got - control).max() <= 2, np.abs(got - control).max()
got = shown(255 - ready[::-1, :, 0], (("BSCALE", -1), ("BZERO", 255)))
assert (got == first).all()
print("a negative BSCALE: bright stays bright")

# -- tile-compressed files ---------------------------------------------------------------------
whole = counts.astype(np.int32)
plain16 = shown((whole - 32768).astype(np.int16), (("BZERO", 32768),))
tiled = {
    "Rice, 16-bit, a row a tile": ((whole - 32768).astype(np.int16), dict(extra=(("BZERO", 32768),)), plain16),
    "Rice, 16-bit, 64 x 50 tiles": ((whole - 32768).astype(np.int16), dict(tile=(64, 50), extra=(("BZERO", 32768),)), plain16),
    "Rice, 32-bit": (whole, dict(tile=(100, 100)), shown(whole)),
    "Rice, 8-bit": (ready[::-1, :, 0].copy(), {}, first),
    "gzip, 16-bit": ((whole - 32768).astype(np.int16), dict(method="GZIP_1", extra=(("BZERO", 32768),)), plain16),
    "shuffled gzip, 16-bit": ((whole - 32768).astype(np.int16), dict(method="GZIP_2", tile=(64, 50), extra=(("BZERO", 32768),)), plain16),
    "shuffled gzip, floats kept whole": (counts.astype(np.float32), dict(method="GZIP_2"), shown(counts.astype(np.float32))),
    "Rice, RGB cube": (np.moveaxis(ready, 2, 0)[:, ::-1].copy(), {}, ready),
    "Rice, top-down rows": (np.moveaxis(ready, 2, 0).copy(), dict(extra=(("ROWORDER", "'TOP-DOWN'"),)), ready),
}
for label, (data, kw, want) in tiled.items():
    path = tmp("tiles.fits")
    write_fits_tiles(path, data, **kw)
    store = opened(path)
    assert store.how.endswith("FITS, unpacked"), (label, store.how)
    assert store.full.shape == want.shape and (store.full == want).all(), label
# Floats packed as scaled whole numbers (what fpack does by default), with a gap in them.
real = counts.astype(np.float32)
real[:15] = np.nan
path = tmp("tiles.fits")
write_fits_tiles(path, real, scale=1.25, tile=(70, 40))
unpacked = np.asarray(formats.fits_open(path)["data"])[0]
assert np.isnan(unpacked[:15]).all() and np.nanmax(np.abs(unpacked[15:] - real[15:])) <= 0.626
got = opened(path).full[:, :, 0].astype(int)
want = shown(real)[:, :, 0].astype(int)
assert np.abs(got - want).max() <= 2 and (got[-15:] == 0).all(), np.abs(got - want).max()
print(f"{len(tiled) + 1} tile-compressed FITS files (Rice, gzip, shuffled gzip, quantised floats): unpacked, same picture as plain")

path = tmp("hcompress.fits")
write_fits_tiles(path, (whole - 32768).astype(np.int16), method="GZIP_1")
with open(path, "r+b") as fh:
    packed = fh.read()
    fh.seek(0)
    fh.write(packed.replace(b"'GZIP_1'     ", b"'HCOMPRESS_1'"))
error = raises(formats.Damaged, im.ImageStore.open, path)
assert "HCOMPRESS_1" in str(error) and "funpack" in str(error), str(error)
# A damaged tile is reported, not shown as stripes.
path = tmp("bad_tile.fits")
write_fits_tiles(path, (whole - 32768).astype(np.int16), method="GZIP_1", tile=(w, 20))
size = os.path.getsize(path)
with open(path, "r+b") as fh:
    fh.seek(size - 2880 - 3000)
    fh.write(bytes(range(256)) * 4)
error = raises(formats.Damaged, im.ImageStore.open, path)
assert "damaged" in str(error), str(error)
# A tile that unpacks to far more than its place in the picture is not unpacked that far.
import zlib
real_compress = zlib.compress
bomb = deflated_zeros(300 << 20)
zlib.compress = lambda raw: bomb
try:
    write_fits_tiles(path, (whole - 32768).astype(np.int16), method="GZIP_1", tile=(w, 20))
finally:
    zlib.compress = real_compress
before = peak_mb()
error = raises(formats.Damaged, im.ImageStore.open, path)
assert "damaged" in str(error) and peak_mb() - before < 150, (str(error), peak_mb() - before)
print("an unsupported packing, a damaged tile or a tile that unpacks to 300 MB: said in plain words")

# -- the FITS reader has the last word ---------------------------------------------------------
table_only = [fits_header([("SIMPLE", True), ("BITPIX", 8), ("NAXIS", 0), ("EXTEND", True)]),
              fits_header([("XTENSION", "'BINTABLE'"), ("BITPIX", 8), ("NAXIS", 2), ("NAXIS1", 16), ("NAXIS2", 100),
                           ("PCOUNT", 0), ("GCOUNT", 1), ("TFIELDS", 1), ("TFORM1", "'16A'")]),
              bytes(2880)]
path = tmp("table.fits")
with open(path, "wb") as fh:
    fh.write(b"".join(table_only))
error = raises(formats.Damaged, im.ImageStore.open, path)
assert "no picture in this FITS file" in str(error) and "decoder" not in str(error), str(error)

path = tmp("cut.fits")
write_fits(path, np.moveaxis(ready, 2, 0).copy())
size = os.path.getsize(path)
for keep in (size - 2880, size // 2, 2880 + 100):
    with open(path, "r+b") as fh:
        fh.truncate(keep)
    error = raises(formats.Damaged, im.ImageStore.open, path)
    assert "incomplete" in str(error) and f"{keep:,}" in str(error) and "fresh copy" in str(error), str(error)
path = tmp("cut_tiles.fits")
write_fits_tiles(path, (whole - 32768).astype(np.int16))
with open(path, "r+b") as fh:
    fh.truncate(os.path.getsize(path) - 5760)
error = raises(formats.Damaged, im.ImageStore.open, path)
assert "incomplete" in str(error), str(error)
# The padding after the last pixel may be missing: every pixel is there, so it opens.
path = tmp("unpadded.fits")
write_fits(path, np.moveaxis(ready, 2, 0)[:, ::-1].copy())
with open(path, "r+b") as fh:
    fh.truncate(2880 + ready.size)
assert (opened(path).full == ready).all()
print("a FITS file with no picture, or cut short, says so (no other reader is tried); missing padding is forgiven")
print("ALL OK")
