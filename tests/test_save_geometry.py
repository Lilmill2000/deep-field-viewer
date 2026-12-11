"""Where the pixels land when a crop is resampled. A soft blob sits at a known
place between pixels; in the saved file its centre of mass must be where
arithmetic says, to a fiftieth of a pixel: made smaller or bigger, level or
turned, from memory or streamed from the file. (libvips' own enlarging puts
everything half a pixel right and down, which is what this guards against.)"""
import math

import tifffile
from PIL import Image

from _util import im, np, opened, tmp

W, H, BX, BY = 600, 400, 300.3, 200.7      # (a smaller picture is never streamed)
x, y = np.arange(W)[None, :], np.arange(H)[:, None]
blob = np.round(20 + 200 * np.exp(-((x - BX) ** 2 + (y - BY) ** 2) / (2 * 9.0 ** 2))).astype(np.uint8)
pic = np.repeat(blob[:, :, None], 3, 2)
src = tmp("blob.tif")
tifffile.imwrite(src, pic, photometric="rgb")
in_ram, streamed = opened(src), opened(src, ram=1)
assert in_ram.full is not None and streamed.full is None
CLOSE = 0.02    # px
TURNED = 0.03   # px, for a turned crop: the bicubic step's weights are in whole 128ths or so
EDGE = 0.06     # px, for a box cut off by the picture's edge
RESAMPLER = "dfv_core" if im.native.available else "libvips"     # who resamples a picture held in memory


def centre(a):
    a = a[..., 0].astype(float) - 20.0
    a[a < 0] = 0
    yy, xx = np.mgrid[0:a.shape[0], 0:a.shape[1]]
    return (xx * a).sum() / a.sum(), (yy * a).sum() / a.sum()


def saved(source, name, box, size, **kw):
    out = tmp(name + ".png")
    info = im.export_image(source, out, box, size, fmt="png", **kw)
    with Image.open(out) as f:
        got = np.asarray(f.convert("RGB"))
    assert got.shape == (size[1], size[0], 3) and (info["width"], info["height"]) == size, (name, got.shape)
    return got, info


# -- a level crop, 200 x 140 px, made smaller and bigger ------------------------------------
bx, by, bw, bh = 200, 130, 200, 140
box = (bx + bw / 2, by + bh / 2, bw, bh)
worst = 0.0
sizes = [(round(bw * s), round(bh * s)) for s in (0.25, 0.5, 0.73, 1.37, 1.5, 2.0, 3.0)]
sizes += [(199, 139), (201, 141), (201, 139), (199, 141), (200, 280), (400, 140)]   # a pixel either way; one side only
for size in sizes:
    want = ((BX - bx + 0.5) * size[0] / bw - 0.5, (BY - by + 0.5) * size[1] / bh - 0.5)
    pixels = {}
    for label, source in (("RAM", in_ram), ("streamed", streamed), ("path", src)):
        got, info = saved(source, "level", box, size)
        cx, cy = centre(got)
        off = max(abs(cx - want[0]), abs(cy - want[1]))
        assert off < CLOSE, (size, label, cx - want[0], cy - want[1])
        assert info["resampled"] and got.min() >= 19, (size, label, got.min())    # no black let in at an edge
        worst = max(worst, off)
        pixels[label] = got.astype(int)
        assert info["resampler"] == (RESAMPLER if label == "RAM" else "libvips"), (size, label, info["resampler"])
    # From memory dfv_core.dll does the resampling and from the file libvips, with the same
    # kernels: a level or two apart at most (one, when libvips does both).
    assert np.abs(pixels["RAM"] - pixels["streamed"]).max() <= (2 if im.native.available else 1), size
    assert (pixels["streamed"] == pixels["path"]).all(), size
for size in ((100, 70), (150, 105)):        # averaging in linear light moves nothing either
    got, info = saved(in_ram, "linear", box, size, linear=True)
    cx, cy = centre(got)
    want = ((BX - bx + 0.5) * size[0] / bw - 0.5, (BY - by + 0.5) * size[1] / bh - 0.5)
    assert max(abs(cx - want[0]), abs(cy - want[1])) < 0.1, (size, cx - want[0], cy - want[1])   # (a centre of light, not of numbers)
got, info = saved(in_ram, "same", box, (bw, bh))
assert not info["resampled"] and (got == pic[by:by + bh, bx:bx + bw]).all()
print(f"level crops, {len(sizes)} sizes from x0.25 to x3: the blob is within {worst:.3f} px of its place")

# -- turned crops -----------------------------------------------------------------------------
cx0, cy0, bw, bh = 300.0, 200.0, 160.0, 110.0
worst = 0.0
for angle in (10.0, -33.0, 90.0, -90.0, 180.0):
    for scale in (0.31, 0.5, 0.731, 1.0, 1.37, 2.0):    # (at 0.31 and 0.731 the area resized is no whole number of pixels)
        size = (round(bw * scale), round(bh * scale))
        t = math.radians(angle)
        dx, dy = BX + 0.5 - cx0, BY + 0.5 - cy0             # from the box's centre to the blob's
        u, v = dx * math.cos(t) + dy * math.sin(t), -dx * math.sin(t) + dy * math.cos(t)
        s = size[0] / bw
        want = (size[0] / 2 + u * s - 0.5, size[1] / 2 + v * s - 0.5)
        pixels = {}
        for label, source in (("RAM", in_ram), ("streamed", streamed)):
            got, info = saved(source, "turned", (cx0, cy0, bw, bh), size, angle=angle)
            cx, cy = centre(got)
            off = max(abs(cx - want[0]), abs(cy - want[1]))
            assert off < TURNED, (angle, scale, label, cx - want[0], cy - want[1])
            assert got.min() >= 19, (angle, scale, label, got.min())
            worst = max(worst, off)
            pixels[label] = got.astype(int)
            assert info["resampler"] == (RESAMPLER if label == "RAM" else "libvips"), (angle, scale, label)
        assert np.abs(pixels["RAM"] - pixels["streamed"]).max() <= 2, (angle, scale)
print(f"turned crops, 5 angles at x0.31 to x2: the blob is within {worst:.3f} px of its place")

# -- turned boxes that reach the picture's edges ---------------------------------------------
# The area a box is resampled from is cut off there, on one side or on both, and must still
# be resized on the right grid; and a box against the edge must let no black in.
worst, count = 0.0, 0
for angle in (0.3, 3.0, -20.0, 45.0, 123.4):
    for where in ("whole picture", "bottom right", "top left"):
        for scale in (0.31, 0.731, 0.9, 1.0, 1.37):
            wide = im.max_box_width(W, H, 1.5, angle) * (1.0 if where == "whole picture" else 0.8)
            high = wide / 1.5
            ex, ey = im.box_extent(wide, high, angle)
            ecx, ecy = {"whole picture": (W / 2, H / 2), "bottom right": (W - ex, H - ey), "top left": (ex, ey)}[where]
            size = (round(wide * scale), round(high * scale))
            t = math.radians(angle)
            dx, dy = BX + 0.5 - ecx, BY + 0.5 - ecy
            u, v = dx * math.cos(t) + dy * math.sin(t), -dx * math.sin(t) + dy * math.cos(t)
            s = size[0] / wide
            want = (size[0] / 2 + u * s - 0.5, size[1] / 2 + v * s - 0.5)
            whole = min(want[0], want[1], size[0] - want[0], size[1] - want[1]) > 45 * s    # the blob is not cut by the box
            for label, source in (("RAM", in_ram), ("streamed", streamed)):
                got, info = saved(source, "edge", (ecx, ecy, wide, high), size, angle=angle)
                assert got.min() >= 19, (angle, where, scale, label, got.min())
                if whole:
                    cx, cy = centre(got)
                    off = max(abs(cx - want[0]), abs(cy - want[1]))
                    assert off < EDGE, (angle, where, scale, label, cx - want[0], cy - want[1])
                    worst, count = max(worst, off), count + 1
assert count > 60, count
print(f"turned boxes at the picture's edges: no dark pixels, and {count} blobs within {worst:.3f} px of their place")

# -- a quarter turn of whole pixels is still exact, and a turn of nothing is the level crop ------
quarter, _ = saved(in_ram, "quarter", (300, 200, 120, 80), (120, 80), angle=90.0)
assert (quarter == np.rot90(pic[140:260, 260:340], 1)).all()
level, _ = saved(in_ram, "level0", (300, 200, 120, 80), (240, 160))
barely, _ = saved(in_ram, "barely", (300, 200, 120, 80), (240, 160), angle=1e-5)
assert np.abs(level.astype(int) - barely).max() <= 1
print("a quarter turn is exact; enlarging by a turn of nothing equals enlarging the level crop")
print("ok")
