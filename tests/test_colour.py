"""Colour on export: profiles are judged by what they do (not their name), a grey
profile is applied to grey pictures, a lossless JPEG XL keeps its colour space
(a lossy one is decoded to sRGB, linear ones are shown through the display
curve), and the streamed road to a file gives the same picture as the one from RAM."""
import os

import imagecodecs
import pyvips
import tifffile

from _util import formats, grey_profile, im, np, opened, raises, rgb_profile, tmp, to_srgb

H, W = 96, 144
PIXEL = (200, 100, 50)
flat = np.zeros((H, W, 3), np.uint8)
flat[...] = PIXEL


def save(source, key, **kw):
    out = tmp(f"out_{key}{formats.SAVE[key].ext}")
    info = im.export_image(source, out, fmt=key, lossless=True, **kw)
    back = opened(out)
    return info, back.full[5, 5].astype(int), back.profile


def near(got, want, by=2):
    return np.abs(np.asarray(got, int) - np.asarray(want, int)).max() <= by


srgb = im.srgb_profile_bytes()
linear = rgb_profile("sRGB Linear (g10)", "srgb", 1.0)      # sRGB by name only
adobe = rgb_profile("Adobe RGB (1998)", "adobe", 2.2)
prophoto = rgb_profile("ProPhoto RGB", "prophoto", 1.8)
gamma18 = grey_profile("Gray Gamma 1.8", 1.8)

# -- which profiles count as sRGB -------------------------------------------------
assert im.profile_is_srgb(srgb)
assert im.profile_is_srgb(rgb_profile("my own space", "srgb", 2.2)) is False   # 2.2 gamma is not the sRGB curve
for other in (linear, adobe, prophoto, gamma18, b"not a profile at all" * 20, srgb[:200]):
    assert im.profile_is_srgb(other) is False
print("profile_is_srgb: decided by behaviour")

# -- a linear-light profile with sRGB in its name ----------------------------------
src = tmp("linear.tif")
tifffile.imwrite(src, flat, photometric="rgb", iccprofile=linear)
store = opened(src)
want = to_srgb(linear, PIXEL)
assert not near(want, PIXEL, 20)                             # the conversion is a big one
for key in ("bmp", "jxl", "qoi"):                            # formats with no room for a profile
    info, pixel, profile = save(store, key)
    assert near(pixel, want) and "converted" in info["colour"], (key, pixel, info["colour"])
info, pixel, profile = save(store, "png")                    # the profile travels with the pixels
assert near(pixel, PIXEL, 0) and profile == "sRGB Linear (g10)" and "kept" in info["colour"]
for key in ("png", "tiff"):                                  # "always convert to sRGB" now does
    info, pixel, profile = save(store, key, colour="srgb")
    assert near(pixel, want) and "converted" in info["colour"] and "sRGB" in profile, (key, pixel, profile)
print("linear profile named sRGB: converted where it must be")

# -- real sRGB stays on the no-copy road, wide gamut is converted once ----------------
src = tmp("srgb.tif")
tifffile.imwrite(src, flat, photometric="rgb", iccprofile=srgb)
store = opened(src)
for key in ("png", "bmp", "tiff"):
    info, pixel, profile = save(store, key)
    assert near(pixel, PIXEL, 0) and info["colour"].startswith("kept") and not info["resampled"], info
src = tmp("prophoto.tif")
tifffile.imwrite(src, flat, photometric="rgb", iccprofile=prophoto)
store = opened(src)
info, pixel, profile = save(store, "png")
assert near(pixel, to_srgb(prophoto, PIXEL)) and "converted ProPhoto RGB" in info["colour"]
src = tmp("adobe.tif")
tifffile.imwrite(src, flat, photometric="rgb", iccprofile=adobe)
store = opened(src)
info, pixel, profile = save(store, "png")
assert near(pixel, PIXEL, 0) and profile == "Adobe RGB (1998)"
info, pixel, profile = save(store, "bmp")
assert near(pixel, to_srgb(adobe, PIXEL))
print("sRGB kept, Adobe RGB kept or converted, ProPhoto converted")

# -- a grey picture with a grey profile -----------------------------------------------
grey = np.full((H, W), 100, np.uint8)
want = to_srgb(gamma18, 100, "L")
assert want[0] == 119
sources = {}
sources["tif"] = tmp("grey.tif")
tifffile.imwrite(sources["tif"], grey, photometric="minisblack", iccprofile=gamma18, compression="zlib",
                 rowsperstrip=32)
sources["tif16"] = tmp("grey16.tif")
tifffile.imwrite(sources["tif16"], grey.astype(np.uint16) * 257, photometric="minisblack", iccprofile=gamma18,
                 compression="zlib", rowsperstrip=32)
sources["png"] = tmp("grey.png")                             # read through libvips
image = pyvips.Image.new_from_memory(grey.tobytes(), W, H, 1, "uchar").copy(interpretation="b-w")
image.set_type(pyvips.GValue.blob_type, "icc-profile-data", gamma18)
image.pngsave(sources["png"])
for label, src in sources.items():
    store = opened(src)
    assert store.grey and store.profile == "Gray Gamma 1.8", (label, store.grey, store.profile)
    assert near(store.full[5, 5], (100, 100, 100), 0)
    for key in ("png", "jpeg", "bmp"):
        for source in (store, src):                          # from RAM, and streamed from the file
            info, pixel, profile = save(source, key)
            assert near(pixel, want, 1), (label, key, pixel)
            assert info["colour"] == "converted Gray Gamma 1.8 to sRGB"
            assert profile is None or "sRGB" in profile
print("grey profile on a grey picture: converted (100 -> 119), from RAM and streamed")

# -- profiles that can't be used leave the pixels alone and say so ----------------------
for label, icc in (("grey profile on colour pixels", gamma18), ("cut short", prophoto[:200]),
                   ("not a profile", b"not an icc profile at all" * 10)):
    src = tmp("odd.tif")
    tifffile.imwrite(src, flat, photometric="rgb", iccprofile=icc)
    store = opened(src)
    for key in ("png", "jpeg", "bmp"):
        info, pixel, profile = save(store, key)
        assert near(pixel, PIXEL, 3 if key == "jpeg" else 0), (label, key, pixel)
        assert "can't be used" in info["colour"], info["colour"]
print("unusable profiles: pixels unchanged, note says so")

# -- JPEG XL: the file's own colour description is honoured -------------------------------
# A lossy file is decoded to sRGB by libjxl itself, whatever it was made from, so it
# is shown (and saved) right with no profile. A lossless one keeps its numbers and
# its profile, which the export converts.
J = imagecodecs.JPEGXL
wanted = {}
for label, kw in (("Display P3", dict(primaries=J.PRIMARIES.P3)),
                  ("linear", dict(transfer=J.TRANSFER_FUNCTION.LINEAR))):
    src = tmp("wide.jxl")
    data = imagecodecs.jpegxl_encode(flat, distance=0.5, **kw)
    with open(src, "wb") as fh:
        fh.write(data)
    want = imagecodecs.jpegxl_decode(data, primaries=J.PRIMARIES.SRGB, transfer=J.TRANSFER_FUNCTION.SRGB,
                                     whitepoint=J.WHITE_POINT.D65)[5, 5]
    assert not near(want, PIXEL, 3), (label, want)                       # (the test would prove nothing)
    wanted[label] = want
    store = opened(src)
    assert store.profile is None and near(store.full[5, 5], want, 1), (label, store.profile, store.full[5, 5], want)
    info, pixel, profile = save(store, "png")
    assert near(pixel, want, 1) and "no profile in source" in info["colour"], (label, pixel, want, info["colour"])
src = tmp("wide_lossless.jxl")
with open(src, "wb") as fh:
    fh.write(imagecodecs.jpegxl_encode(flat, lossless=True, primaries=J.PRIMARIES.P3))
store = opened(src)
assert store.profile is not None and near(store.full[5, 5], PIXEL, 0), store.profile
info, pixel, profile = save(store, "png")
assert near(pixel, wanted["Display P3"], 3) and "converted" in info["colour"], (pixel, info["colour"])
src = tmp("linear16.jxl")                # whole numbers that count light: shown through the display curve
with open(src, "wb") as fh:
    fh.write(imagecodecs.jpegxl_encode(np.full((16, 16, 3), 0.2140 * 65535, np.uint16), lossless=True,
                                       transfer=J.TRANSFER_FUNCTION.LINEAR))
store = opened(src)
assert store.profile is None and store.bits == 16 and near(store.full[5, 5], (128, 128, 128), 1), store.full[5, 5]
src = tmp("plain.jxl")
with open(src, "wb") as fh:
    fh.write(imagecodecs.jpegxl_encode(flat, lossless=True))
store = opened(src)
assert store.profile is None and near(store.full[5, 5], PIXEL, 0)      # plain sRGB: nothing to convert
info, pixel, profile = save(store, "jxl")                                # and the app's own JXL comes back exact
assert near(pixel, PIXEL, 0) and profile is None
src = tmp("float.jxl")
with open(src, "wb") as fh:
    fh.write(imagecodecs.jpegxl_encode((flat / 255).astype(np.float32), lossless=True))
assert opened(src).profile is None       # floats are gamma-encoded on load: no profile describes the result
src = tmp("plain.jp2")
with open(src, "wb") as fh:
    fh.write(imagecodecs.jpeg2k_encode(flat, codecformat="jp2", reversible=True))
store = opened(src)
assert store.profile is None and near(store.full[5, 5], PIXEL, 0)
print("JPEG XL: wide-gamut and linear files converted on export; sRGB, float and JPEG 2000 untouched")

# -- the streamed road gives the same picture as the one from RAM -------------------------
ramp = np.tile(np.linspace(0, 1, 600), (400, 1))
ramp = np.dstack([ramp, ramp * 0.8, ramp * 0.5])
sources = {"float32": tmp("f32.tif"), "16-bit": tmp("u16.tif"), "8-bit": tmp("u8.tif")}
tifffile.imwrite(sources["float32"], ramp.astype(np.float32), photometric="rgb")
tifffile.imwrite(sources["16-bit"], np.round(ramp * 65535).astype(np.uint16), photometric="rgb",
                 compression="zlib", rowsperstrip=64)
tifffile.imwrite(sources["8-bit"], np.round(ramp * 255).astype(np.uint8), photometric="rgb",
                 compression="zlib", rowsperstrip=64)
for label, src in sources.items():
    store = opened(src)
    for kw in ({}, dict(out_size=(300, 200)), dict(out_size=(300, 200), linear=True),
               dict(box=(300, 200, 240, 160), angle=7.0, out_size=(240, 160), linear=True)):
        a = im.export_image(store, tmp("ram.png"), fmt="png", **kw)
        if label == "float32":
            # The loader works out a float picture's range from its pixels (see
            # test_tiff_tones.py); libvips, streaming, would clip and re-gamma it.
            # So such a file is not streamed at all, rather than saved looking different.
            assert not store.streamable
            error = raises(ValueError, im.export_image, src, tmp("stream.png"), fmt="png", **kw)
            assert "Open it and save from there" in str(error), str(error)
            continue
        b = im.export_image(src, tmp("stream.png"), fmt="png", **kw)
        assert a["from_ram"] and not b["from_ram"]
        one, two = opened(a["path"]).full.astype(int), opened(b["path"]).full.astype(int)
        assert one.mean() > 60, (label, kw, one.mean())
        assert np.abs(one - two).max() <= 1, (label, kw, np.abs(one - two).max(), one.mean(), two.mean())
print("streamed export equals the in-RAM export for 16-bit and 8-bit sources; float is never streamed")

# -- resolution -----------------------------------------------------------------------------
src = tmp("ppi.tif")
tifffile.imwrite(src, flat, photometric="rgb", resolution=(300, 300), resolutionunit="INCH")
store = opened(src)
assert abs(store.ppi - 300) < 0.01
assert abs(im.export_image(store, tmp("p.png"), fmt="png")["ppi"] - 300) < 0.01
assert abs(im.export_image(src, tmp("p.png"), fmt="png")["ppi"] - 300) < 0.01      # a path keeps it too
assert im.export_image(src, tmp("p.png"), fmt="png", ppi_tag=150)["ppi"] == 150
assert abs(opened(tmp("p.png")).ppi - 150) < 0.05      # PNG records whole pixels per metre

# A damaged tag claiming billions of pixels per inch is dropped, whichever reader meets it.
silly = {"tifffile": tmp("silly.tif"), "libvips": tmp("silly_turned.tif"), "own PNG": tmp("silly.png")}
tifffile.imwrite(silly["tifffile"], flat, photometric="rgb", resolution=(4294967295, 1), resolutionunit="INCH")
tifffile.imwrite(silly["libvips"], flat, photometric="rgb", resolution=(4294967295, 1), resolutionunit="INCH",
                 extratags=[(274, "H", 1, 3)])               # stored upside down: libvips reads it
formats.write_png(silly["own PNG"], flat, ppi=4294967295 * 0.0254)
for label, path in silly.items():
    store = opened(path)
    assert store.ppi is None, (label, store.ppi)
    for key in formats.SAVE:
        info = im.export_image(store, tmp("silly_out" + formats.SAVE[key].ext), fmt=key)
        assert info["ppi"] == 96.0, (label, key, info["ppi"])
for good in (72, 300, 65535, 101_600):                       # 101,600 ppi is a real slide scanner (0.25 um a pixel)
    path = tmp("fine.tif")
    tifffile.imwrite(path, flat, photometric="rgb", resolution=(good, good), resolutionunit="INCH")
    assert abs(opened(path).ppi - good) < 0.01
assert im.sane_ppi(float("nan")) is None and im.sane_ppi(float("inf")) is None and im.sane_ppi(-300) is None
assert im.sane_ppi(None) is None and im.sane_ppi(0) is None
print("resolution: kept from stores and paths; absurd tags dropped and every format still saves")
assert not [f for f in os.listdir(os.path.dirname(src)) if f.endswith(".part")]
print("ALL OK")
