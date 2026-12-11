"""The app's own native routines (dfv_core.dll) wired into the engine, and what
stands in for each when the DLL is missing: half-size copies, the PNG writer
and its slab reader, and the resampling of exports.

Everything here holds with and without the DLL: test_without_dll.py runs this
file again against a copy of the engine that has none. Where the two differ,
DLL says which is expected. no_dll() switches the DLL off inside one process,
for the roads that look at native.available each time they are taken."""
import contextlib
import os
import threading

import tifffile
from PIL import Image

from _util import (formats, im, load, np, opened, photo, png_slab_file, raises, rgb_profile, tmp,
                   to_srgb)

native = im.native
DLL = native.available
WANT = "dfv_core" if DLL else "libvips"      # who resamples a picture that is held in memory
print("dfv_core.dll:", "loaded" if DLL else f"not there ({native.why_unavailable})")


@contextlib.contextmanager
def no_dll():
    was = native.available
    native.available = False
    try:
        yield
    finally:
        native.available = was


def with_and_without():
    yield "as found", contextlib.nullcontext()
    if DLL:
        yield "DLL switched off", no_dll()


def pillow(path):
    with Image.open(path) as f:
        return np.asarray(f.convert("RGB")), dict(f.info)


def put(name, data):
    with open(tmp(name), "wb") as fh:
        fh.write(data)
    return tmp(name)


rng = np.random.default_rng(5)

# -- half-size copies: one arithmetic, whoever does it -----------------------------------------
for shape in ((64, 64, 3), (7, 9, 3), (129, 301, 3), (2, 2, 3), (1, 5, 3), (6, 1, 3)):
    whole = rng.integers(0, 256, shape, dtype=np.uint8)
    for a in (whole, whole[:, ::2], whole[::-1], whole[1:, 1:]):      # views are read in place or copied, never misread
        h, w = a.shape[0] & ~1, a.shape[1] & ~1
        s = (a[0:h:2, 0:w:2].astype(np.uint16) + a[0:h:2, 1:w:2] + a[1:h:2, 0:w:2] + a[1:h:2, 1:w:2] + 2) >> 2
        got = im._half(a)
        assert got.shape == s.shape and got.dtype == np.uint8 and (got == s).all(), (shape, a.strides)
assert (im._native_half is not None) == DLL
print("half-size copies: the rounded mean of each 2 x 2 block, for whole arrays and views")

# -- the PNG writer -------------------------------------------------------------------------------
pic = photo(700, 300)
srgb = im.srgb_profile_bytes()
own, seen = tmp("own.png"), []
formats.write_png(own, pic, icc=srgb, ppi=300, threads=4, on_progress=seen.append)
layout = formats.read_png_slabs(own)
assert layout["version"] == (2 if DLL else 1) and (layout["width"], layout["height"]) == (300, 700), layout
assert layout["rows_per"] % 128 == 0 and len(layout["slabs"]) == -(-700 // layout["rows_per"])
assert seen and seen == sorted(seen) and seen[-1] == 100, seen
got, meta = pillow(own)                                   # any program reads it
assert (got == pic).all() and meta.get("icc_profile") == srgb and abs(meta["dpi"][0] - 300) < 0.05
store = opened(own)
assert store.how == "parallel PNG" and (store.full == pic).all()
assert store.icc == srgb and abs(store.ppi - 300) < 0.05
crop = pic[100:400, 50:250]                               # a view into a bigger picture: not one block of memory
formats.write_png(tmp("crop.png"), crop)
assert (pillow(tmp("crop.png"))[0] == crop).all() and (opened(tmp("crop.png")).full == crop).all()
formats.write_png(tmp("fine.png"), crop, ppi=101_600)     # a real slide scanner's resolution is kept
assert abs(opened(tmp("fine.png")).ppi - 101_600) < 3
formats.write_png(tmp("one.png"), pic[:1, :1])
assert (opened(tmp("one.png")).full == pic[:1, :1]).all()
with no_dll():
    formats.write_png(tmp("python.png"), pic, icc=srgb, ppi=300)
    assert formats.read_png_slabs(tmp("python.png"))["version"] == 1
assert (pillow(tmp("python.png"))[0] == pic).all()
if DLL:
    assert os.path.getsize(own) < os.path.getsize(tmp("python.png")), "the DLL's files are the smaller ones"
stop = threading.Event()
stop.set()
raises(formats.Cancelled, formats.write_png, tmp("stopped.png"), pic, cancel=stop)
assert not os.path.exists(tmp("stopped.png")), "a file that was not finished is not left behind"
for silly in (-3, float("nan"), float("inf"), 1e12):         # a resolution PNG can't record is left out, not an error
    formats.write_png(tmp("silly.png"), crop, ppi=silly)
    assert opened(tmp("silly.png")).ppi is None and (pillow(tmp("silly.png"))[0] == crop).all(), silly
print(f"PNG writer: dfSL version {layout['version']}, exact in Pillow and in the app, profile and resolution kept")

# -- the slab reader: both layouts, with the DLL and without -------------------------------------
tall = photo(600, 90, seed=3)
v1 = put("v1.png", png_slab_file(tall, 128, 1, icc=srgb, ppi=72))
v2 = put("v2.png", png_slab_file(tall, 128, 2, icc=srgb, ppi=72))
v9 = put("v9.png", png_slab_file(tall, 128, 9))
assert (pillow(v1)[0] == tall).all() and (pillow(v2)[0] == tall).all(), "the hand-made files are valid PNGs"
for label, switch in with_and_without():
    with switch:
        parallel = native.available
        store = opened(v1)                  # the first layout: read slab by slab either way
        assert store.how == "parallel PNG" and (store.full == tall).all(), (label, store.how)
        assert store.icc == srgb and abs(store.ppi - 72) < 0.05
        found = formats.read_png_slabs(v2)  # the DLL's layout: slab by slab with the DLL, libvips without
        assert (found is not None and found["version"] == 2) if parallel else found is None, (label, found)
        store = opened(v2)
        assert store.how == ("parallel PNG" if parallel else "PNG via libvips"), (label, store.how)
        assert (store.full == tall).all() and store.icc == srgb and abs(store.ppi - 72) < 0.05, label
        assert formats.read_png_slabs(v9) is None           # a layout from the future: an ordinary PNG
        store = opened(v9)
        assert store.how == ("PNG via dfv_core" if parallel else "PNG via libvips"), (label, store.how)
        assert (store.full == tall).all(), label
        store = opened(own)                 # and what write_png itself made above
        assert (store.full == pic).all() and store.how == ("parallel PNG" if parallel or not DLL else "PNG via libvips")
del store
print("PNG slab reader: version 1 read in parallel with and without the DLL, version 2 with it, through libvips without")

# -- damage: checksum, bounds and size are looked at by both readers -------------------------------
good = png_slab_file(tall, 128, 1)
for label, switch in with_and_without():
    with switch:
        path = put("damage.png", good)
        info = formats.read_png_slabs(path)
        offset, size = info["slabs"][1]
        out = np.empty((128, 90, 3), np.uint8)
        formats.read_png_slab(good, info, 1, out)
        assert (out == tall[128:256]).all()

        bad = bytearray(good)               # one flipped bit in the second slab: its chunk's checksum catches it
        bad[offset + size // 2] ^= 0x10
        error = raises(ValueError, formats.read_png_slab, bytes(bad), info, 1, out)
        assert "checksum" in str(error), (label, error)
        store = load(put("damage.png", bad))
        assert isinstance(store.error, formats.Damaged) and "row 129 to row 256" in str(store.error), (label, store.error)
        assert "checksum" in str(store.error.__cause__), (label, store.error.__cause__)
        del store

        # Slabs that are not where the file says, or reach past its end: an error, not a read out of bounds.
        for where in ((len(good) - 2, 100), (len(good) + 5, 10), (offset, len(good)), (2**40, 16), (offset, 0)):
            lying = dict(info, slabs=[info["slabs"][0], where] + info["slabs"][2:])
            raises(ValueError, formats.read_png_slab, good, lying, 1, out)
        raises(ValueError, formats.read_png_slab, good[:offset + 20], info, 1, out)      # the file ends inside the slab

        # A slab that holds more rows than its place in the picture has: refused, and nothing
        # is written past the rows it was given.
        frame = np.full((65, 90, 3), 77, np.uint8)
        raises(ValueError, formats.read_png_slab, good, dict(info, rows_per=64, height=64), 0, frame[:64])
        assert (frame[64] == 77).all(), label
        # ... or fewer.
        raises(ValueError, formats.read_png_slab, good, dict(info, rows_per=256, height=600), 0,
               np.empty((256, 90, 3), np.uint8))
        # A filter the layout can't have, under a checksum that is right: version 1 is "Sub" throughout.
        forged = bytearray(png_slab_file(tall, 128, 2))
        at = forged.index(b"dfSL") + 4
        forged[at] = 1
        forged[at + 5:at + 9] = (formats.zlib.crc32(b"dfSL" + bytes(forged[at:at + 5]))).to_bytes(4, "big")
        store = load(put("forged.png", forged))
        if store.error is None:             # (the DLL undoes any filter, so it reads the rows as they are)
            assert native.available and (store.full == tall).all(), label
        else:
            assert isinstance(store.error, formats.Damaged), (label, store.error)
        del store
print("PNG slab reader: a failed checksum, a slab outside the file and a slab of the wrong size are errors on both roads")

# -- exports: who resamples, and that nothing dark comes in at the picture's edges ------------------
W, H = 640, 480
detail = photo(H, W, seed=8)
src = tmp("detail.tif")
tifffile.imwrite(src, detail, photometric="rgb")
in_ram, streamed = opened(src), opened(src, ram=1)
assert in_ram.full is not None and streamed.full is None


def export(source, name, **kw):
    info = im.export_image(source, tmp(name), **kw)
    return info, pillow(tmp(name))[0]


def leftovers():
    return [f for f in os.listdir(os.path.dirname(src)) if ".part" in f or ".rotating." in f]


CASES = {"smaller": dict(out_size=(320, 240)), "bigger": dict(out_size=(960, 720)),
         "one side each way": dict(out_size=(320, 720)),
         "turned, smaller": dict(box=(320, 240, 300, 200), angle=20.0, out_size=(150, 100)),
         "turned, as it is": dict(box=(320, 240, 300.4, 200.3), angle=20.0, out_size=(300, 200)),
         "turned, bigger": dict(box=(320, 240, 300, 200), angle=-75.0, out_size=(450, 300))}
for name, kw in CASES.items():
    for fmt in ("png", "jpeg", "webp"):            # handed the pixels, or encoded by libvips
        info, got = export(in_ram, "case" + formats.SAVE[fmt].ext, fmt=fmt, **kw)
        assert info["resampler"] == WANT and info["resampled"] and info["from_ram"], (name, fmt, info)
        assert got.shape[:2] == kw["out_size"][::-1], (name, fmt, got.shape)
    info, far = export(streamed, "case.png", fmt="png", **kw)
    assert info["resampler"] == "libvips" and not info["from_ram"], (name, info)
    near = export(in_ram, "case.png", fmt="png", **kw)[1]
    # (the same kernels on both roads: a noisy picture comes out a few levels apart at the most)
    assert np.abs(near.astype(int) - far).mean() < 1.5, (name, np.abs(near.astype(int) - far).mean())
info, got = export(in_ram, "same.png", fmt="png", box=(320, 240, 200, 100))
assert info["resampler"] is None and not info["resampled"] and (got == detail[190:290, 220:420]).all()
info, got = export(in_ram, "same.jpg", fmt="jpeg")
assert info["resampler"] is None and got.shape == detail.shape

bright = np.clip(photo(300, 420, seed=4) // 12 + 228, 0, 255).astype(np.uint8)     # nothing darker than 228
tifffile.imwrite(tmp("bright.tif"), bright, photometric="rgb")
light = opened(tmp("bright.tif"))
count = 0
for trial in range(60):
    crop = im.CropBox(420, 300, float(rng.choice([1.5, 0.75, 1.0, 16 / 9])))
    crop.set_angle(float(rng.choice([0.01, 0.3, -0.5, 2.0, 45.0, 90.0, 180.0, rng.uniform(-180, 180)])))
    wmax = im.max_box_width(420, 300, crop.aspect, crop.angle)
    crop.place(rng.uniform(0, 420), rng.uniform(0, 300), wmax * float(rng.choice([1.0, 1.0, rng.uniform(0.3, 1)])))
    scale = float(rng.choice([1.0, rng.uniform(0.08, 1.0), rng.uniform(1.0, 2.5)]))
    size = (max(1, round(crop.w * scale)), max(1, round(crop.h * scale)))
    info, got = export(light, "edge.png", fmt="png", box=crop.as_tuple(), angle=crop.angle, out_size=size)
    assert info["resampler"] == WANT, (crop.as_tuple(), crop.angle, size, info["resampler"])
    assert got.min() >= 222, (crop.as_tuple(), crop.angle, size, got.min())     # a box at the edge lets no black in
    count += 1
    if im._turn_shrinks(crop.w, size[0]):
        x0, y0, x1, y1, bx, by, bw, bh, mw, mh = im._turn_shrink(420, 300, crop.as_tuple(), crop.angle, size[0] / crop.w)
        assert bx >= 0 and by >= 0 and bx + bw <= x1 - x0 and by + bh <= y1 - y0 and mw >= 1 and mh >= 1
print(f"exports from memory are resampled by {WANT}, streamed ones by libvips; {count} boxes at the picture's "
      "edges come out without a dark pixel")

# -- linear light, on both roads --------------------------------------------------------------------
board = np.zeros((256, 256, 3), np.uint8)
board[::2, ::2] = board[1::2, 1::2] = 255
tifffile.imwrite(tmp("board.tif"), board, photometric="rgb")
checks = opened(tmp("board.tif"))
for label, switch in with_and_without():
    with switch:
        for name, kw in (("level", dict(out_size=(64, 64))),
                         ("turned", dict(box=(128, 128, 160, 120), angle=20.0, out_size=(40, 30)))):
            plain = export(checks, "board.png", fmt="png", **kw)[1][8:-8, 8:-8].mean()
            lit = export(checks, "board.png", fmt="png", linear=True, **kw)[1][8:-8, 8:-8].mean()
            # Half black and half white: 127.5 as numbers, but half the light is sRGB 187.5.
            assert abs(plain - 127.5) < 3 and abs(lit - 187.5) < 3, (label, name, plain, lit)
print("linear light: black and white squares average to 188, not 128, with the DLL and with libvips")

# -- progress and cancel reach the resampling step ---------------------------------------------------
for name, kw in (("level", dict(out_size=(1600, 1200))),
                 ("turned", dict(box=(320, 240, 400, 300), angle=10.0, out_size=(240, 180)))):
    seen = []
    info, got = export(in_ram, "progress.png", fmt="png", on_progress=seen.append, **kw)
    assert seen and all(b >= a for a, b in zip(seen, seen[1:])) and seen[-1] == 100, (name, seen)
    if DLL:     # the DLL reports from its first moment, in the share of the bar that is its own
        assert seen[0] <= im.NATIVE_SHARE, (name, seen)
    for when in (0, 50):                    # while resampling; while encoding
        stop = threading.Event()
        target = tmp("stopped.png")

        def on_progress(p, when=when, stop=stop):
            if p >= when:
                stop.set()
        raises(formats.Cancelled, im.export_image, in_ram, target, fmt="png", on_progress=on_progress,
               cancel=stop, **kw)
        assert not os.path.exists(target) and not leftovers(), (name, when, leftovers())
    stop = threading.Event()
    stop.set()
    raises(formats.Cancelled, im.export_image, in_ram, tmp("stopped.png"), fmt="png", cancel=stop, **kw)
    assert not os.path.exists(tmp("stopped.png")) and not leftovers()
print("progress runs from the resampling into the encoder without going back; a cancel in either stops the save")

# -- colour: converted after the resampling, by libvips, whoever did the resampling ----------------
wide = rgb_profile("Wide test space", "prophoto", 1.8)       # not a print space: converted to sRGB
adobe = rgb_profile("Adobe RGB (1998)", "adobe", 2.2)        # a print space: kept
A, B = (250, 30, 20), (20, 240, 30)
flat = np.empty((200, 300, 3), np.uint8)
flat[:, :150], flat[:, 150:] = A, B
stripes = np.empty((240, 240, 3), np.uint8)                  # one pixel of A, one of B, and so on
stripes[:, ::2], stripes[:, 1::2] = A, B
mixed = tuple((np.array(A) + B + 1) // 2)
averaged_after = to_srgb(wide, mixed)                        # the two colours averaged, then converted
averaged_before = (to_srgb(wide, A) + to_srgb(wide, B)) / 2  # each converted (and clipped to sRGB), then averaged
assert np.abs(averaged_after - averaged_before).max() > 8, "the test colours must tell the two orders apart"
for label, switch in with_and_without():
    with switch:
        tifffile.imwrite(tmp("wide.tif"), flat, photometric="rgb", iccprofile=wide)
        source = opened(tmp("wide.tif"))
        for fmt, close in (("png", 2), ("jpeg", 6)):
            for name, kw in (("level", dict(out_size=(150, 100))),
                             ("turned", dict(box=(150, 100, 200, 120), angle=180.0, out_size=(100, 60)))):
                info, got = export(source, "wide" + formats.SAVE[fmt].ext, fmt=fmt, **kw)
                assert info["resampler"] == ("dfv_core" if native.available else "libvips"), (label, info)
                assert "converted Wide test space to sRGB" in info["colour"], info["colour"]
                left, right = (got[20, 10], got[20, -10]) if name == "level" else (got[20, -10], got[20, 10])
                assert np.abs(left - to_srgb(wide, A)).max() <= close, (label, fmt, name, left, to_srgb(wide, A))
                assert np.abs(right - to_srgb(wide, B)).max() <= close, (label, fmt, name, right, to_srgb(wide, B))
                assert im.profile_is_srgb(pillow(tmp("wide" + formats.SAVE[fmt].ext))[1]["icc_profile"])
        tifffile.imwrite(tmp("stripes.tif"), stripes, photometric="rgb", iccprofile=wide)
        source = opened(tmp("stripes.tif"))
        info, got = export(source, "stripes.png", fmt="png", out_size=(60, 60))
        middle = got[10:-10, 10:-10].reshape(-1, 3).mean(0)
        assert np.abs(middle - averaged_after).max() <= 3, (label, middle, averaged_after, averaged_before)
        tifffile.imwrite(tmp("adobe.tif"), flat, photometric="rgb", iccprofile=adobe)
        source = opened(tmp("adobe.tif"))
        info, got = export(source, "adobe.png", fmt="png", out_size=(150, 100))
        assert "kept Adobe RGB (1998)" in info["colour"] and pillow(tmp("adobe.png"))[1]["icc_profile"] == adobe
        assert np.abs(got[20, 10].astype(int) - A).max() <= 1 and np.abs(got[20, -10].astype(int) - B).max() <= 1
        del source
print("colour: a wide-gamut picture is resampled in its own numbers and converted to sRGB afterwards, on both roads")

# -- a result too big to hold goes to libvips, as before --------------------------------------------
limit = im.IN_RAM_LIMIT
im.IN_RAM_LIMIT = 1000
try:
    for name, kw in CASES.items():
        info, got = export(in_ram, "big.png", fmt="png", **kw)
        assert info["resampler"] == "libvips" and got.shape[:2] == kw["out_size"][::-1], (name, info)
finally:
    im.IN_RAM_LIMIT = limit
# ... and so does a job the DLL turns down.
if DLL:
    real = native.affine

    def refuses(*args, **kw):
        raise ValueError("stand-in for an error from the DLL")
    native.affine = refuses
    try:
        info, got = export(in_ram, "refused.png", fmt="png", **CASES["turned, bigger"])
        assert info["resampler"] == "libvips" and got.shape == (300, 450, 3)
    finally:
        native.affine = real
print("exports the DLL can't hold in memory, or turns down, are made by libvips")
print("ok")
