"""Write the fixtures of WebP, AVIF, JPEG XL, JPEG 2000 and GIF read richly (PHASE6_DESIGN 6.3, P6-E6).

make_rich.py runs it. The files go into native/target/fixtures/rich/, beside
the ones make.py wrote of these kinds (their names begin with ../), and

  codecs.json  for each of them that has transparency or more than 8 bits: its
               width, height, alpha, bits (8, 16, 32 a float), `near`, how far
               a sample may be from the ones here (0: the very same; a lossy
               file's colours are worked out in other steps), and `by`, the
               libraries whose samples these are
  <name>.rich  those samples, rows packed, little-endian: whole numbers of the
               file's own depth made wider with rounding. What can't be seen
               at all has any colour, but where nothing is lost.
"""
import io
import json
import os
import struct
import sys

import cv2
import imagecodecs
import numpy as np
import pyvips
from PIL import Image

import make
from make import jp2_box, jp2_file, photo, webp_chunks, webp_file

sys.path.insert(1, os.path.join(make.REPO, "bench"))
import heif_edit as he  # noqa: E402

TURN = {1: lambda a: a, 6: lambda a: a.swapaxes(0, 1)[:, ::-1], 7: lambda a: a[::-1, ::-1].swapaxes(0, 1), 8: lambda a: a.swapaxes(0, 1)[::-1],
        3: lambda a: a[::-1, ::-1]}
EXTENSIONS = (".webp", ".avif", ".jxl", ".jp2", ".j2k", ".j2c", ".gif")


def wider(v, depth):
    """Whole numbers of `depth` bits (over 8) in 16."""
    return ((v.astype(np.uint64) * 65535 + ((1 << depth) - 1) // 2) // ((1 << depth) - 1)).astype(np.uint16)


def srgb(v):
    return np.where(v <= 0.0031308, v * 12.92, 1.055 * np.maximum(v, 0.0031308) ** (1 / 2.4) - 0.055)


def rgba(v):
    """Grey as red, green and blue."""
    v = v[:, :, None] if v.ndim == 2 else v
    return np.dstack([v[:, :, :1]] * 3 + [v[:, :, 1:]]) if v.shape[2] < 3 else v


def make_files(out, icc):
    """The files, and what is to be known of some: {name: (samples or None, near)}."""
    known = {}

    def put(name, blob, want=None, near=0):
        with open(os.path.join(out, name), "wb") as fh:
            fh.write(blob)
        if want is not None:
            known[name] = (np.ascontiguousarray(want), near)

    h, w = 83, 117
    rng = np.random.default_rng(66)
    rgb, alpha = photo(np, h, w, 7), photo(np, h, w, 8)[:, :, :1]
    alpha[:12, :12], alpha[-12:, -12:] = 0, 255
    see = np.dstack([rgb, alpha])
    c16 = (rgb.astype(np.uint16) * 257) ^ rng.integers(0, 256, rgb.shape, np.uint16)
    a16 = (alpha.astype(np.uint16) * 257) ^ rng.integers(0, 256, alpha.shape, np.uint16)
    a16[:12, :12], a16[-12:, -12:] = 0, 65535
    see16 = np.dstack([c16, a16])

    def pillow(p, fmt, **kw):
        blob = io.BytesIO()
        Image.fromarray(p).save(blob, fmt, **kw)
        return blob.getvalue()

    # WebP: exact, what can't be seen too; turned by its EXIF; a plane of opacity that is all there.
    for turn in (1, 6, 7):
        exif = Image.Exif()
        exif[0x0112] = turn
        extra = {} if turn == 1 else dict(exif=exif.tobytes())
        put(f"webp_exact_turn{turn}.webp", pillow(see, "WEBP", lossless=True, exact=True, **extra), TURN[turn](see))
        lossy = pillow(see, "WEBP", quality=90, exact=True, **extra)
        put(f"webp_lossy_turn{turn}.webp", lossy, TURN[turn](np.asarray(Image.open(io.BytesIO(lossy)).convert("RGBA"))))
    chunks = [(k, b"\0" + b"\xff" * (w * h) if k == b"ALPH" else v) for k, v in webp_chunks(pillow(see, "WEBP", quality=90))]
    put("webp_opaque.webp", webp_file(chunks))

    # AVIF.
    def avif(p, bits, layout="444", level=100, **kw):
        p = p if bits == 8 else (p >> (16 - bits))
        return imagecodecs.avif_encode(np.ascontiguousarray(p), level=level, speed=9, bitspersample=bits, pixelformat="yuv" + layout, **kw)

    for bits in (10, 12):
        want = wider(see16 >> (16 - bits), bits)
        put(f"avif_exact_{bits}.avif", avif(see16, bits), want)
        put(f"avif_rgb_{bits}.avif", avif(c16, bits), want[:, :, :3])
        put(f"avif_lossy_{bits}.avif", avif(see16, bits, level=70))
        put(f"avif_lossy_{bits}_422.avif", avif(see16, bits, "422", 70))
    put("avif_exact_8.avif", avif(see, 8), see)
    put("avif_grey_alpha_10.avif", avif(np.dstack([c16[:, :, 1:2], a16]), 10, "400"), rgba(wider(np.dstack([c16[:, :, 1:2], a16]) >> 6, 10)))
    put("avif_alpha_irot.avif", he.add_properties(avif(see16, 10), [he.irot(1)]), None)
    big = np.dstack([photo(np, 256, 384, 9), photo(np, 256, 384, 10)[:, :, :1]]).astype(np.uint16) * 257
    cut = [np.ascontiguousarray(big[y:y + 128, x:x + 128]) for y in (0, 128) for x in (0, 128, 256)]
    put("avif_grid_alpha_10.avif", he.grid_file([avif(c[:, :, :3], 10) for c in cut], 3, 370, 250, alpha=[avif(c[:, :, 3], 10, "400") for c in cut]),
        wider(big[:250, :370] >> 6, 10))
    full = np.full((128, 128), 65535, np.uint16)
    put("avif_opaque.avif", he.grid_file([avif(c[:, :, :3], 10) for c in cut], 3, 370, 250, alpha=[avif(full, 10, "400")] * 6),
        wider(np.dstack([big[:250, :370, :3], np.full((250, 370), 65535, np.uint16)]) >> 6, 10))

    # JPEG XL.
    jxl = imagecodecs.jpegxl_encode
    put("jxl_rgba16.jxl", jxl(see16, transfer="srgb"), see16)
    put("jxl_rgba16_linear.jxl", jxl(see16, transfer="linear"), np.dstack([np.floor(srgb(c16 / 65535.0) * 65535 + 0.5).astype(np.uint16), a16]))
    put("jxl_rgba12.jxl", jxl(see16 >> 4, bitspersample=12, transfer="srgb"), wider(see16 >> 4, 12))
    put("jxl_la8.jxl", jxl(see[:, :, 2:], transfer="srgb"), rgba(see[:, :, 2:]))
    put("jxl_opaque.jxl", jxl(np.dstack([rgb, np.full_like(alpha, 255)]), transfer="srgb"), np.dstack([rgb, np.full_like(alpha, 255)]))
    put("jxl_rgba16_lossy.jxl", jxl(see16, transfer="srgb", distance=0.5))
    f = (see16 / 65535.0).astype(np.float32)
    f[20, 20, :3] = 1.5
    put("jxl_rgbaf.jxl", jxl(f, transfer="srgb", lossless=True), f)
    put("jxl_rgbaf_linear.jxl", jxl(f, transfer="linear", lossless=True), f)
    put("jxl_rgbah.jxl", jxl(f.astype(np.float16), transfer="srgb", lossless=True), f.astype(np.float16).astype(np.float32))
    whole = np.dstack([photo(np, 600, 700, 11), photo(np, 600, 700, 12)[:, :, :1]]).astype(np.uint16) * 257 ^ rng.integers(0, 256, (600, 700, 4), np.uint16)
    put("jxl_groups16.jxl", jxl(whole, transfer="srgb", effort=3), whole)

    # JPEG 2000.
    def j2k(p, **kw):
        return bytes(imagecodecs.jpeg2k_encode(np.ascontiguousarray(p), **kw))

    put("jp2_exact_rgba16.jp2", j2k(see16), see16)
    put("jp2_exact_la16.jp2", j2k(see16[:, :, 2:]), rgba(see16[:, :, 2:]))
    put("jp2_rgba12.jp2", j2k(see16 >> 4, bitspersample=12), wider(see16 >> 4, 12))
    put("jp2_rgba16_lossy.jp2", j2k(see16, level=60))
    put("jp2_opaque.jp2", j2k(np.dstack([rgb, np.full_like(alpha, 255)])), np.dstack([rgb, np.full_like(alpha, 255)]))
    pre = np.dstack([(c16.astype(np.uint64) * a16 // 65535).astype(np.uint16), a16])
    said = j2k(pre)
    at = said.index(b"cdef") + 6 + 3 * 6 + 2
    c, a = pre[:, :, :3].astype(np.uint64), a16.astype(np.uint64)
    put("jp2_rgba16_premultiplied.jp2", said[:at] + b"\0\2" + said[at + 2:], np.dstack([((c * 65535 + a // 2) // np.maximum(a, 1)).astype(np.uint16), a16]))
    index = (rgb[:, :, 1] // 16).astype(np.uint8)
    colours = rng.integers(0, 256, (16, 4), dtype=np.uint8)
    colours[:4, 3], colours[4:8, 3] = 0, 255
    boxes = (jp2_box(b"pclr", struct.pack(">HB", 16, 4) + b"\7\7\7\7" + colours.tobytes()) + jp2_box(b"cmap", b"".join(struct.pack(">HBB", 0, 1, i) for i in range(4)))
             + jp2_box(b"cdef", struct.pack(">H", 4) + b"".join(struct.pack(">HHH", i, int(i == 3), 0 if i == 3 else i + 1) for i in range(4))))
    put("jp2_palette_alpha.jp2", jp2_file(j2k(index, codecformat="j2k"), w, h, 1, colr=b"\1\0\0" + struct.pack(">I", 16), extra=boxes), colours[index])
    put("jp2_sycc_alpha.jp2", j2k(see, colorspace="sycc"))

    # GIF: some of it seen through, none of it, and a picture that leaves an edge free.
    clear = Image.fromarray(rgb).quantize(63)
    holes = np.asarray(clear).copy()
    holes[(alpha[:, :, 0] < 128)] = 63
    table = np.zeros((256, 4), np.uint8)
    colour = np.array(clear.getpalette()[:63 * 3], np.uint8).reshape(-1, 3)
    table[:len(colour), :3], table[:63, 3] = colour, 255
    p = Image.fromarray(holes, "P")
    p.putpalette(clear.getpalette()[:63 * 3] + [9, 9, 9])
    blob = io.BytesIO()
    p.save(blob, "GIF", transparency=63)
    put("gif_holes.gif", blob.getvalue(), table[holes])
    blob = io.BytesIO()
    p.save(blob, "GIF", transparency=63, interlace=True)
    put("gif_holes_lace.gif", blob.getvalue(), table[holes])
    return known


def libraries(path):
    """What another program makes of the file: (samples or None, near, by)."""
    data = open(path, "rb").read()
    name, by = os.path.basename(path), ["imagecodecs"]
    try:
        if name.endswith((".webp", ".gif")):
            image = Image.open(path)
            if image.mode == "RGB" or name.endswith(".gif") and (image.info.get("transparency") is None and image.tile and image.tile[0][1] == (0, 0, *image.size)):
                return None
            x, y, right, down = image.tile[0][1] if image.tile else (0, 0, *image.size)
            out = np.array(image.convert("RGBA"))
            if name.endswith(".gif"):
                # (Beside the first frame there is nothing; Pillow has the background's colour there.)
                beside = np.ones(out.shape[:2], bool)
                beside[y:down, x:right] = False
                out[beside | (out[:, :, 3] == 0)] = 0
            turn = 1 if name.endswith(".gif") else image.getexif().get(0x0112, 1)
            out = TURN[turn](out) if turn in TURN else None
            near, by = 0, ["Pillow"]
        elif name.endswith(".avif"):
            out = rgba(first(imagecodecs.avif_decode(data)))
            near = 2
            if out.dtype == np.uint16:
                depth = 12 if "12" in name else 10
                near, out = 3 << (16 - depth), wider(out, depth)
        elif name.endswith(".jxl"):
            out = rgba(first(imagecodecs.jpegxl_decode(data)))
            depth = next((d for d in (10, 12) if f"{d}." in name or f"{d}_" in name), 16)
            if out.dtype == np.uint16:
                out = wider(out, depth)
            if out.dtype == np.float16:
                out = out.astype(np.float32)
            # (libjxl reckons with floats and in vectors as wide as the processor's: of 65,536 levels a lossy
            # picture's are up to 2 others on ARM and Intel than on the processor these were made on, P6-L7.)
            near = int("lossy" in name) * (4 if out.dtype == np.uint16 and depth == 16 else 1)
        else:
            out = rgba(imagecodecs.jpeg2k_decode(data))
            near = int("lossy" in name)
    except Exception:
        return None
    if out is None or out.shape[2] == 3 and out.dtype == np.uint8 or out.dtype not in (np.uint8, np.uint16, np.float32):
        return None
    return out, near, by


def first(v):
    return v[0] if v.ndim == 4 else v


# What their colours are is said beside the samples, which only we go by (perceptual curves, sRGB's from light, YCC, Lab,
# a mask that isn't one, bits other than their type's); or another picture is meant, or libvips and Pillow don't agree.
ONLY_OURS = ("linear", "gamma", "sycc", "cmyk", "lab", "ycbcr", "bgr", "spot", "zero.j2k", "planar", "sub4", "premultiplied", "jp2_rgb10", "jp2_grey12",
             "jp2_grey16_signed", "jp2_grey1.", "jp2_grey4", "lossless_4", "pq", "hlg", "from_jpeg", "layer", "irot", "prem", "background", "moving_no_flag", "jp2_rgba12",
             "limited", "avif_12_", "avif_10_", "cut", "bad", "jxl_lossless_16.", "la16.jxl", "lossy_float", "lossy_p3", "editor_screen", "nobit", "noflag")


def write(out, icc):
    """Into the folder `out` (make_rich.py's)."""
    known = make_files(out, icc)
    top = os.path.dirname(out)
    names = sorted(n for n in os.listdir(out) if n.endswith(EXTENSIONS)) + sorted("../" + n for n in os.listdir(top) if n.endswith(EXTENSIONS))
    index = []
    for name in names:
        path, by = os.path.join(out, name), []
        theirs = None if any(x in name for x in ONLY_OURS) else libraries(path)
        want, near = known.get(name, (None, 0))
        if want is not None and theirs is not None:
            got, off, _ = theirs
            if got.shape != want.shape or got.dtype != want.dtype or np.abs(got.astype(np.float64) - want)[want[:, :, -1] > 0].max() > off:
                raise SystemExit(f"make_rich_codecs.py: {name}: another program reads it otherwise")
        elif want is None and theirs is not None:
            want, near, _ = theirs
        if want is None:
            index.append({"name": name, "rich": None})
            continue
        by = (["written"] if name in known else []) + (theirs[2] if theirs else [])
        index.append({"name": name, "rich": {"width": want.shape[1], "height": want.shape[0], "alpha": want.shape[2] == 4, "bits": want.dtype.itemsize * 8,
                                             "near": near, "by": by}})
        with open(os.path.join(out, name.replace("../", "") + ".rich"), "wb") as fh:
            fh.write(want.tobytes())
    with open(os.path.join(out, "codecs.json"), "w", encoding="utf-8", newline="\n") as fh:
        json.dump(index, fh, indent=1)
        fh.write("\n")
    print(f"{len(index)} files of WebP, AVIF, JPEG XL, JPEG 2000 and GIF, {sum(e['rich'] is not None for e in index)} with samples to go by")


if __name__ == "__main__":
    folder = os.path.join(make.DEFAULT_OUT, "rich")
    write(folder, Image.open(os.path.join(make.DEFAULT_OUT, "png_rgb8_ppi_icc.png")).info["icc_profile"])
