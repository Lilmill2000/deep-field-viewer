"""TIFF tones: floating-point and wide whole-number samples are shown with the
range their pixels call for (display-ready pictures exactly as stored, linear
ones auto-stretched like FITS), and samples past the colour ones follow what
the ExtraSamples tag says they are."""
import pyvips
import tifffile

from _util import formats, im, np, opened, photo, star_field, tmp

H, W = 96, 144
rgb = photo(H, W)
rgb[:4, :4] = 255                       # a little pure white, as real pictures have
rgb[4:8, :4] = 0
grey = rgb[:, :, 1]


def shown(data, name="t.tif", **kw):
    path = tmp(name)
    tifffile.imwrite(path, data, photometric="rgb" if data.ndim == 3 and data.shape[2] >= 3 else "minisblack", **kw)
    return opened(path)


def same(store, want, tolerance=0):
    want = want if want.ndim == 3 else np.repeat(want[:, :, None], 3, 2)
    return store.full.shape == want.shape and np.abs(store.full.astype(int) - want).max() <= tolerance


# -- pictures already made for display come out exactly as stored ------------------------
ready = {
    "float32 0..1 grey": (grey / 255).astype(np.float32),
    "float32 0..1 RGB": (rgb / 255).astype(np.float32),
    "float16 0..1 grey": (grey / 255).astype(np.float16),
    "float64 0..1 RGB": rgb / 255.0,
    "float32 0..255": grey.astype(np.float32),
    "float32 0..65535": grey.astype(np.float32) * 257,
    "uint32 full range": rgb.astype(np.uint32) * 16843009,
    "uint32 holding 16-bit numbers": grey.astype(np.uint32) * 257,
    "uint64 full range": grey.astype(np.uint64) * 72340172838076673,
    "int8 offset": (grey.astype(np.int16) - 128).astype(np.int8),
    "int16 offset": (grey.astype(np.int32) * 257 - 32768).astype(np.int16),
    "int32 offset": (grey.astype(np.int64) * 16843009 - 2**31).astype(np.int32),
    "int16 from zero up": (grey.astype(np.int32) * 32767 // 255).astype(np.int16),
}
for label, data in ready.items():
    want = rgb if data.ndim == 3 else grey
    for layout in ({}, dict(compression="zlib", rowsperstrip=16), dict(compression="lzw", tile=(32, 48))):
        store = shown(data, **layout)
        assert "libvips" not in store.how and "whole" not in store.how, (label, store.how)
        assert same(store, want, 1), (label, layout, store.how, np.abs(store.full.astype(int) - np.atleast_3d(want)).max())
        assert store.bits == data.dtype.itemsize * 8 and not store.streamable, (label, store.bits)
print(f"{len(ready)} display-ready float / 32-bit / 64-bit / signed TIFFs x 3 layouts: shown as stored")

# A dim finished picture whose brightest pixel is well under white is not brightened.
dim = (grey / 255 * 0.8).astype(np.float32)
assert same(shown(dim), np.round(dim * 255).astype(int), 1)
# Big-endian, and with the floating-point predictor.
assert same(shown((rgb / 255).astype(">f4"), byteorder=">", rowsperstrip=16), rgb, 1)
assert same(shown((rgb / 255).astype(np.float32), compression="zlib", predictor=True, rowsperstrip=16), rgb, 1)
# Not-a-number is black, infinity white; neither upsets the rest.
odd = (grey / 255).astype(np.float32)
odd[20, :10], odd[21, :10], odd[22, :10] = np.nan, np.inf, -np.inf
store = shown(odd)
assert (store.full[20, :10] == 0).all() and (store.full[21, :10] == 255).all() and (store.full[22, :10] == 0).all()
assert (store.full[30:] == np.repeat(grey[30:, :, None], 3, 2)).all()
print("dim, big-endian, predictor and NaN/Inf floats: as stored")

# -- linear frames get the astronomy auto-stretch, whatever numbers they are written in ----
h, w = 240, 320
counts = star_field(h, w)                                    # sky near 200 of 60,000 counts
path = tmp("linear.fits")
with open(path, "wb") as fh:                                 # the same frame as FITS, for comparison
    from _util import fits_header
    fh.write(fits_header([("SIMPLE", True), ("BITPIX", -32), ("NAXIS", 2), ("NAXIS1", w), ("NAXIS2", h)]))
    fh.write(counts[::-1].astype(">f4").tobytes())
    fh.write(b"\0" * (-counts.size * 4 % 2880))
as_fits = opened(path).full[:, :, 0].astype(int)
sky = np.s_[:30, :60]
assert 45 < np.median(as_fits[sky]) < 85, np.median(as_fits[sky])
linear = {
    "float32 counts": counts.astype(np.float32),
    "float32 0..1": (counts / 65535).astype(np.float32),
    "float64 0..1": counts / 65535,
    "uint32 counts": counts.astype(np.uint32),
    "uint32 full range": (counts * 65537).astype(np.uint32),
    "int32 with a little below zero": (counts - 150).astype(np.int32),
    "float32 counts, deflate strips": counts.astype(np.float32),
    "float32 counts, lzw tiles": counts.astype(np.float32),
}
for label, data in linear.items():
    layout = (dict(compression="zlib", rowsperstrip=16) if "strips" in label
              else dict(compression="lzw", tile=(64, 64)) if "tiles" in label else {})
    got = shown(data, **layout).full[:, :, 0].astype(int)
    assert 45 < np.median(got[sky]) < 85, (label, np.median(got[sky]))          # the sky lifted to about 25% grey
    assert got.max() >= 250, (label, got.max())                                  # stars still white
    assert np.abs(got - as_fits).mean() < 6, (label, np.abs(got - as_fits).mean())
print(f"{len(linear)} linear frames (floats, 32-bit counts, compressed): auto-stretched like the same frame in FITS")

# -- 16-bit and grey pictures keep their plain 8-bit meaning ------------------------------
for label, data, want in (("uint16 RGB", rgb.astype(np.uint16) * 257, rgb), ("uint16 grey", grey.astype(np.uint16) * 257, grey),
                          ("uint8 grey", grey, grey), ("uint16 dark", (rgb.astype(np.uint16) * 257) >> 4, rgb >> 4)):
    for layout in ({}, dict(compression="zlib", rowsperstrip=16)):
        assert same(shown(data, **layout), want), (label, layout)
print("unsigned 8- and 16-bit pictures are untouched (a dark 16-bit one stays dark)")

# -- samples past the colour ones -----------------------------------------------------------
alpha = np.tile(np.linspace(0, 255, W).astype(np.uint8), (H, 1))
cover = alpha[:, :, None].astype(np.uint16)
page = np.array(formats.PAGE, np.uint16)
on_page = ((rgb * cover + page * (255 - cover) + 127) // 255).astype(np.uint8)
ink = ((rgb * cover + 127) // 255).astype(np.uint8)          # colour already multiplied by its alpha
mask = np.ascontiguousarray(rgb[::-1, :, 0])                   # a fourth channel that is not transparency
grey_on_page = ((grey[:, :, None] * cover + page * (255 - cover) + 127) // 255).astype(np.uint8)
extras = [
    ("alpha", np.dstack([rgb, alpha]), ["unassalpha"], on_page),
    ("alpha, 16-bit", np.dstack([rgb, alpha]).astype(np.uint16) * 257, ["unassalpha"], on_page),
    ("associated alpha", np.dstack([ink, alpha]), ["assocalpha"], on_page),
    ("associated alpha, 16-bit", np.dstack([ink, alpha]).astype(np.uint16) * 257, ["assocalpha"], on_page),
    ("one unspecified sample", np.dstack([rgb, mask]), ["unspecified"], rgb),
    ("two unspecified samples", np.dstack([rgb, mask, mask]), ["unspecified", "unspecified"], rgb),
    ("four unspecified samples", np.dstack([rgb, mask, mask, mask, mask]), ["unspecified"] * 4, rgb),
    ("unspecified, then alpha", np.dstack([rgb, mask, alpha]), ["unspecified", "unassalpha"], on_page),
    ("grey + unspecified", np.dstack([grey, mask]), ["unspecified"], np.repeat(grey[:, :, None], 3, 2)),
    ("grey + alpha", np.dstack([grey, alpha]), ["unassalpha"], grey_on_page),
    ("float32 + alpha", np.dstack([rgb, alpha]).astype(np.float32) / 255, ["unassalpha"], on_page),
    ("float32 + unspecified", np.dstack([rgb, mask]).astype(np.float32) / 255, ["unspecified"], rgb),
]
for label, data, tags, want in extras:
    for layout in ({}, dict(compression="zlib", rowsperstrip=16), dict(compression="lzw", tile=(32, 48))):
        path = tmp("extra.tif")
        tifffile.imwrite(path, data, photometric="minisblack" if label.startswith("grey") else "rgb",
                         extrasamples=tags, **layout)
        store = opened(path)
        assert "libvips" not in store.how, (label, store.how)
        assert same(store, want, 1), (label, layout, np.abs(store.full.astype(int) - want).max())
# The roads off the parallel one follow the same rules: planes stored apart, a
# picture stored sideways, and libvips itself for plain alpha.
path = tmp("extra.tif")
tifffile.imwrite(path, np.moveaxis(np.dstack([rgb, mask]), 2, 0).copy(), photometric="rgb", planarconfig="separate",
                 extrasamples=["unspecified"])
assert same(opened(path), rgb), "planar RGB + unspecified"
tifffile.imwrite(path, np.dstack([rgb, mask]), photometric="rgb", extrasamples=["unspecified"],
                 extratags=[(274, "H", 1, 3, True)])
assert same(opened(path), rgb[::-1, ::-1]), "upside-down RGB + unspecified"
tifffile.imwrite(path, np.dstack([ink, alpha]), photometric="rgb", extrasamples=["assocalpha"],
                 extratags=[(274, "H", 1, 3, True)])
store = opened(path)
assert same(store, on_page[::-1, ::-1], 2), store.how
tifffile.imwrite(path, np.moveaxis(np.dstack([rgb, alpha]), 2, 0).copy(), photometric="rgb", planarconfig="separate",
                 extrasamples=["unassalpha"])
store = opened(path)
assert "libvips" in store.how and same(store, on_page, 1), store.how
print(f"{len(extras)} kinds of extra samples x 3 layouts: alpha laid on the page, associated alpha not darkened "
      "twice, other channels ignored")

# -- one page colour under every transparent picture -------------------------------------------
# (the libvips road, the whole-image decoders, and a save streamed from the file)
assert formats.PAGE == (255, 255, 255)
rgba = np.dstack([rgb, alpha])
assert np.abs(formats.to_rgb8(rgba)[0].astype(int) - on_page).max() <= 1
assert np.abs(formats.to_rgb8(np.dstack([ink, alpha]), premultiplied=True)[0].astype(int) - on_page).max() <= 1
assert np.abs(formats.to_rgb8(np.dstack([grey, alpha]))[0].astype(int) - grey_on_page).max() <= 1
for name, picture in (("a8.png", pyvips.Image.new_from_array(rgba, interpretation="srgb")),
                      ("a16.png", pyvips.Image.new_from_array(rgba.astype(np.uint16) * 257, interpretation="rgb16")),
                      ("a.webp", pyvips.Image.new_from_array(rgba, interpretation="srgb"))):
    path = tmp(name)
    picture.write_to_file(path, **({"lossless": True} if name.endswith("webp") else {}))
    store = opened(path)
    assert same(store, on_page, 1), (name, store.how)
    im.export_image(path, tmp("streamed.png"), fmt="png")            # straight from the file, through libvips
    assert same(opened(tmp("streamed.png")), on_page, 1), name
    im.export_image(store, tmp("from_ram.tif"), fmt="tiff")
    assert same(opened(tmp("from_ram.tif")), on_page, 1), name
path = tmp("clear.svg")
with open(path, "w") as fh:
    fh.write('<svg xmlns="http://www.w3.org/2000/svg" width="80" height="40"><rect x="10" y="10" width="20" height="20"/></svg>')
store = opened(path)
times = store.width // 80        # a small drawing is drawn enlarged
assert times == 50 and store.full[2, 2].tolist() == list(formats.PAGE)
assert store.full[20 * times, 20 * times].tolist() == [0, 0, 0]
print("transparent PNG (8- and 16-bit), WebP and SVG: the same white page, loaded or saved straight from the file")
print("ALL OK")
