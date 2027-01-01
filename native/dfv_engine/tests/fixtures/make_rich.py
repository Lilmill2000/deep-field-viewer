"""Write the rich readers' fixtures: PNG and TIFF with opacity, 16 bits and floats (PHASE6_DESIGN 6.3).

make_export.py runs it. By itself, with the repository's own environment and
after make.py (which empties the folder):

    .venv\\Scripts\\python.exe native\\dfv_engine\\tests\\fixtures\\make_rich.py [--out DIR]

The files go into native/target/fixtures/rich/ (or DIR/rich/): pictures of
every kind that native/dfv_engine/src/rich/read.rs reads, in every layout, and

  index.json   for each of them, and for each PNG and TIFF make.py wrote (its
               name begins with ../): null when it has no more than 8-bit RGB
               carries, or what comes of it: width, height, alpha, bits (8, 16,
               32 a float), `by`, the libraries whose samples these are, and
               `hidden`: pixels that can't be seen would have given it another
               scale than those that can
  <name>.rich  those samples, rows packed, little-endian

What comes of a file is worked out here from the arrays that tifffile and
imagecodecs read (a TIFF) or libvips (a PNG), by the rules at the top of
tiff/rich.rs and png/rich.rs written a second time in numpy; a second library
(OpenCV, libvips, Pillow) reads the file too where one keeps all its bits.
"""
import argparse
import json
import logging
import os
import struct
import sys
import zlib

import numpy as np

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.abspath(os.path.join(HERE, "..", "..", "..", ".."))
sys.path[:0] = [HERE, REPO]
os.environ["OPENCV_LOG_LEVEL"] = "SILENT"       # what it doesn't read is no news

import cv2  # noqa: E402
import imagecodecs  # noqa: E402
import pyvips  # noqa: E402
import tifffile  # noqa: E402
from PIL import Image  # noqa: E402

import formats  # noqa: E402
import make_rich_codecs  # noqa: E402
from make import DEFAULT_OUT, photo, png_chunk, png_file, png_iccp  # noqa: E402

TURN = {1: lambda a: a, 2: lambda a: a[:, ::-1], 3: lambda a: a[::-1, ::-1], 4: lambda a: a[::-1],
        5: lambda a: a.swapaxes(0, 1), 6: lambda a: a.swapaxes(0, 1)[:, ::-1],
        7: lambda a: a[::-1, ::-1].swapaxes(0, 1), 8: lambda a: a.swapaxes(0, 1)[::-1]}


# --------------------------------------------------------------------------------------
# What comes of a file
# --------------------------------------------------------------------------------------

HIDDEN = set()      # the files of which index.json says so


class Log(logging.Handler):
    """What tifffile says of damage while it reads."""

    def __init__(self):
        super().__init__()
        self.said = []

    def emit(self, record):
        self.said.append(record.getMessage())


def tiff_rich(path):
    """(the samples, upright, or None; the libraries that read them)."""
    log = Log()
    logging.getLogger("tifffile").addHandler(log)
    try:
        with tifffile.TiffFile(path) as tf:
            page = tf.pages[0]
            spp, photometric, bits = page.samplesperpixel, int(page.photometric), page.bitspersample
            if photometric not in (0, 1, 2, 3) or int(page.compression) in (6, 7, 34887, 50001) or page.dtype is None:
                return None, []
            raw = page.asarray()
            colormap = page.tags.get(320)
            extra = [int(e) for e in page.extrasamples]
            turn = page.tags[274].value if 274 in page.tags else 1
            planar = int(page.planarconfig) == 2 and spp > 1
            missing = page.databytecounts.count(0)
            if missing < len(page.databytecounts) and any(c == 0 and o != 0 for o, c in zip(page.dataoffsets, page.databytecounts)):
                return None, []     # not left out, but damaged
    except Exception:
        return None, []
    finally:
        logging.getLogger("tifffile").removeHandler(log)
    if log.said:
        return None, []
    size = os.path.getsize(path)
    if any(o + c > size for o, c in zip(page.dataoffsets, page.databytecounts)):
        return None, []
    raw = np.moveaxis(raw, 0, 2) if planar else raw.reshape(raw.shape[0], raw.shape[1], -1)
    colours = 3 if photometric == 2 else 1
    alpha = next((colours + i for i, e in enumerate(extra) if e in (1, 2)), None)
    dt = raw.dtype
    out = None
    if photometric == 3:
        table = np.array(colormap.value, np.uint32)
        if ((table > 255) & (table & 255 != 0) & (table % 257 != 0)).any():
            out = table.reshape(3, -1).T[raw[:, :, 0]].astype(np.uint16)
    elif dt.kind in "bu" and dt.itemsize <= 2:
        most = (1 << bits) - 1
        ink = raw[:, :, :colours].astype(np.uint32)
        ink = most - ink if photometric == 0 else ink
        full = 255 if dt.itemsize == 1 else 65535
        near = 0 if dt.itemsize == 1 else most // 2       # (8 bits: cut, as the plain road)
        if full == 65535 or alpha is not None:
            out = ((ink * full + near) // most).astype(np.uint8 if full == 255 else np.uint16)
            if alpha is not None:
                cover = ((raw[:, :, alpha:alpha + 1].astype(np.uint32) * full + near) // most).astype(out.dtype)
    elif photometric != 0:
        scale = straight(raw[:, :, :colours], dt)
        if alpha is not None and not (dt.kind == "f" and scale == (0.0, 1.0)):
            all_, some = scale, seen(raw, colours, alpha, extra[alpha - colours] == 1)
            scale = straight(some, dt) if len(some) else scale
            if scale != all_:
                HIDDEN.add(path)
        if scale:
            lo, hi = scale
            wide = np.float32 if dt.kind == "f" and dt.itemsize <= 4 else np.float64
            ink = (raw[:, :, :colours].astype(wide) - wide(lo)) / wide(hi - lo)
            if dt.kind == "f":
                out = ink.astype(np.float32)
                cover = raw[:, :, alpha:alpha + 1].astype(np.float32) if alpha is not None else None
            else:
                full = 255 if dt.itemsize == 1 or hi == 255 else 65535
                kind = np.uint8 if full == 255 else np.uint16
                if full == 65535 or alpha is not None:
                    out = np.clip(ink * full + 0.5, 0, full).astype(kind)
                if alpha is not None:
                    cover = np.clip(raw[:, :, alpha:alpha + 1] / float(np.iinfo(dt).max) * full + 0.5, 0, full).astype(kind)
    if out is None:
        return None, []
    if out.shape[2] == 1:
        out = np.repeat(out, 3, axis=2)
    if alpha is not None:
        if extra[alpha - colours] == 1:
            out = undone(out, cover)
        out = np.dstack([out, cover])
    by = ["tifffile"] + ([] if missing else tiff_others(path, raw, photometric, bits))
    return np.ascontiguousarray(TURN[turn if 2 <= turn <= 8 else 1](out)), by


def seen(raw, colours, alpha, premultiplied):
    """The colours of the pixels whose opacity isn't 0 in 8 bits, as they were before they were multiplied by it."""
    cover = raw[:, :, alpha].astype(np.float64) / (1.0 if raw.dtype.kind == "f" else float(np.iinfo(raw.dtype).max))
    on = cover >= 0.5 / 255
    ink = raw[:, :, :colours][on].astype(np.float64)
    return ink / cover[on][:, None] if premultiplied else ink


def straight(ink, dt):
    """The scale formats.tiff_stretch shows these samples on, when that is all it does and it isn't brightening."""
    seen = {}
    was = formats._curve
    formats._curve = lambda lo, hi, c0, m, *_a, **_k: seen.update(lo=lo, hi=hi, plain=(c0, m) == (0.0, 0.5))
    try:
        formats.tiff_stretch(ink, dt)
    finally:
        formats._curve = was
    lo, hi = seen["lo"], seen["hi"]
    if not seen["plain"]:
        return None
    if dt.kind != "f":
        info = np.iinfo(dt)
        known = [(0.0, float(w)) for w in (255, 65535, 2**32 - 1, 2**64 - 1, info.max)] + [(float(info.min), float(info.max))]
        if (lo, hi) not in known:
            return None
    return lo, hi


def undone(ink, cover):
    """The colours before they were multiplied by the opacity."""
    if ink.dtype == np.float32:
        with np.errstate(all="ignore"):
            return np.where(cover > 0, ink / cover, np.float32(0)).astype(np.float32)
    full = np.iinfo(ink.dtype).max
    c, a = np.minimum(ink, cover).astype(np.uint64), cover.astype(np.uint64)
    return ((c * full + a // 2) // np.maximum(a, 1)).astype(ink.dtype)


def tiff_others(path, raw, photometric, bits):
    """The libraries besides tifffile that read the very same samples."""
    by = []
    if bits in (8, 16, 32, 64) and photometric in (1, 2):
        try:
            if np.array_equal(pyvips.Image.new_from_file(path).numpy().reshape(raw.shape), raw, equal_nan=raw.dtype.kind == "f"):
                by.append("libvips")
        except Exception:
            pass
        try:
            got = cv2.imread(path, cv2.IMREAD_UNCHANGED | cv2.IMREAD_IGNORE_ORIENTATION)
            got = got.reshape(got.shape[0], got.shape[1], -1)
            if got.shape[2] >= 3:
                got = got[:, :, [2, 1, 0] + list(range(3, got.shape[2]))]
            if np.array_equal(got, raw, equal_nan=raw.dtype.kind == "f"):
                by.append("OpenCV")
        except Exception:
            pass
    if bits in (8, 16, 32) and not by:
        try:
            if np.array_equal(np.asarray(Image.open(path)).reshape(raw.shape), raw):
                by.append("Pillow")
        except Exception:
            pass
    return by


def png_rich(path):
    blob = open(path, "rb").read()
    if blob[12:16] != b"IHDR":
        return None, []
    w, h, depth, kind = struct.unpack(">IIBB", blob[16:26])
    trns, animated, data, at = None, False, False, 8
    while at + 12 <= len(blob):
        n, tag = struct.unpack(">I4s", blob[at:at + 8])
        if tag == b"tRNS":
            trns = blob[at + 8:at + 8 + n]
        if tag == b"fcTL" and data and animated:
            break                   # (what is wrong with a later frame is not the still picture's)
        data |= tag == b"IDAT"
        if zlib.crc32(blob[at + 4:at + 8 + n]) != int.from_bytes(blob[at + 8 + n:at + 12 + n], "big") or at + 12 + n > len(blob):
            return None, []     # damaged: the plain road shows it
        animated |= tag == b"acTL"
        at += 12 + n
        if tag == b"IEND":
            break
    else:
        return None, []
    clear = kind in (4, 6) or (trns is not None and (kind != 3 or min(trns, default=255) < 255))
    if not clear and depth != 16:
        return None, []
    if animated:
        blob = still(blob)
    try:
        image = pyvips.Image.new_from_buffer(blob, "", fail_on="warning")
        turn = image.get("orientation") if image.get_typeof("orientation") else 1
        raw = image.numpy().reshape(h, w, -1)
    except Exception:
        return None, []
    by = ["libvips"]
    full = 65535 if depth == 16 else 255
    if raw.dtype != (np.uint16 if depth == 16 else np.uint8):
        raise SystemExit(f"make_rich.py: {path}: libvips gives {raw.dtype}")
    out = np.dstack([raw[:, :, :1]] * 3 + [raw[:, :, 1:]]) if raw.shape[2] < 3 else raw
    if not clear:
        out = out[:, :, :3]
    elif out.shape[2] == 3:
        out = np.dstack([out, np.full((h, w), full, out.dtype)])
    for name, read in (("OpenCV", opencv_png), ("imagecodecs", imagecodecs_png)):
        got = read(blob, clear)
        if got is not None and np.array_equal(got, out):
            by.append(name)
    return np.ascontiguousarray(TURN[turn if 2 <= turn <= 8 else 1](out)), by


def opencv_png(blob, clear):
    got = cv2.imdecode(np.frombuffer(blob, np.uint8), cv2.IMREAD_UNCHANGED | cv2.IMREAD_IGNORE_ORIENTATION)
    if got is None:
        return None
    if got.ndim == 2:
        got = np.dstack([got] * 3)
    return got[:, :, [2, 1, 0, 3] if got.shape[2] == 4 else [2, 1, 0]]


def imagecodecs_png(blob, clear):
    try:
        got = imagecodecs.png_decode(blob)
    except Exception:
        return None
    if got.ndim == 2:
        return np.dstack([got] * 3)
    return np.dstack([got[:, :, :1]] * 3 + [got[:, :, 1:]]) if got.shape[2] == 2 else got


def still(blob):
    """An animated PNG without its animation: the picture that is its IDAT."""
    out, at = [blob[:8]], 8
    while at < len(blob):
        n, tag = struct.unpack(">I4s", blob[at:at + 8])
        if tag not in (b"acTL", b"fcTL", b"fdAT"):
            out.append(blob[at:at + 12 + n])
        at += 12 + n
    end = b"\0\0\0\0IEND\xaeB`\x82"
    return b"".join(out + [end] * (out[-1] != end))          # (a cut file has none)


# --------------------------------------------------------------------------------------
# The files
# --------------------------------------------------------------------------------------

def noise(rng, like):
    """Low bits for 16-bit samples made of 8-bit ones."""
    return (like.astype(np.uint16) * 257) ^ rng.integers(0, 256, like.shape, np.uint16)


def make_tiffs(out, icc):
    h, w = 57, 75
    rng = np.random.default_rng(6)
    rgb = np.maximum(photo(np, h, w, 3), 30)
    alpha = photo(np, h, w, 4)[:, :, :1]
    alpha[:9, :9], alpha[-9:, -9:] = 0, 255
    c8, a8 = rgb, alpha
    c16, a16 = noise(rng, rgb), noise(rng, alpha)
    a16[:9, :9], a16[-9:, -9:] = 0, 65535
    cf, af = c16 / np.float32(65535), a16 / np.float32(65535)
    hdr = cf.copy()
    hdr[20, 20] = 1.5                   # brighter than white
    c32, a32 = c16.astype(np.uint32) * 65537, a16.astype(np.uint32) * 65537

    # Cut out of its background: nothing is there, and black.
    y, x = np.mgrid[:h, :w]
    ac = np.clip(4.6 - 4 * (((x - w / 2) / (w * 0.3)) ** 2 + ((y - h / 2) / (h * 0.25)) ** 2), 0, 1).astype(np.float32)[:, :, None]
    cc = cf * (ac > 0)
    cc32, ac32 = c32 * (ac > 0), (ac.astype(np.float64) * (2**32 - 1)).astype(np.uint32)

    half = (ac * 0.5).astype(np.float32)

    def over(c, hidden):
        return np.where(ac > 0, c, np.asarray(hidden, np.float64 if hidden > 1e39 else c.dtype))

    def times(c, a, full):
        return (c.astype(np.uint64) * a // full).astype(c.dtype)

    un, pre, odd = "unassalpha", "assocalpha", "unspecified"
    kinds = {
        "rgba8": (np.dstack([c8, a8]), un), "rgba8_pre": (np.dstack([times(c8, a8, 255), a8]), pre),
        "greya8": (np.dstack([c8[:, :, 1:2], a8]), un), "greya8_pre": (np.dstack([times(c8[:, :, 1:2], a8, 255), a8]), pre),
        "rgb8": (c8, None), "rgbx8": (np.dstack([c8, a8]), odd), "grey8": (c8[:, :, 1], None),
        "rgb16": (c16, None), "rgbx16": (np.dstack([c16, a16]), odd), "grey16": (c16[:, :, 1], None),
        "rgba16": (np.dstack([c16, a16]), un), "rgba16_pre": (np.dstack([times(c16, a16, 65535), a16]), pre),
        "greya16": (np.dstack([c16[:, :, 1:2], a16]), un), "greya16_pre": (np.dstack([times(c16[:, :, 1:2], a16, 65535), a16]), pre),
        "rgbf": (cf, None), "rgbf_hdr": (hdr, None), "greyf": (cf[:, :, 1], None), "rgbaf": (np.dstack([cf, af]), un),
        "rgbaf_pre": (np.dstack([cf * af, af]).astype(np.float32), pre), "greyaf": (np.dstack([cf[:, :, 1:2], af]), un),
        "rgbf_65535": (c16.astype(np.float32), None), "rgbf_bright": (cf * 3, None), "rgbf_dim": (cf / 40, None),
        "rgbh": (cf.astype(np.float16), None), "rgbah": (np.dstack([cf, af]).astype(np.float16), un),
        "greyh": (cf[:, :, 1].astype(np.float16), None),
        "rgbd": (c16 / 65535.0, None), "rgbad": (np.dstack([c16 / 65535.0, a16 / 65535.0]), un),
        "rgb32": (c32, None), "rgba32": (np.dstack([c32, a32]), un), "grey32": (c32[:, :, 1], None),
        "rgb32_in16": (c16.astype(np.uint32), None), "rgb32_in8": (c8.astype(np.uint32), None), "rgb32_odd": (c8.astype(np.uint32) * 11, None),
        "rgb64": (c16.astype(np.uint64) * 0x0001000100010001, None),
        "rgbi16": ((c16.astype(np.int32) - 32768).astype(np.int16), None), "rgbai16": (np.dstack([c16, a16]).astype(np.int16) & 0x7fff, un),
        "greyai8": (np.dstack([c8[:, :, 1:2], a8]).astype(np.int8) & 0x7f, un), "rgbi32": ((c32.astype(np.int64) - 2**31).astype(np.int32), None),
        "cutf": (np.dstack([cc, ac]), un), "cutf_pre": (np.dstack([cc * ac, ac]), pre), "cuth_pre": (np.dstack([cc * ac, ac]).astype(np.float16), pre),
        "cut_greyh": (np.dstack([cc[:, :, 1:2], ac]).astype(np.float16), un), "cutd_pre": (np.dstack([cc.astype(np.float64) * ac, ac]), pre),
        "cut32": (np.dstack([cc32, ac32]), un), "cut32_pre": (np.dstack([times(cc32, ac32, 2**32 - 1), ac32]), pre),
        "cutf_bright": (np.dstack([cc * 3, ac]), un), "cutf_dim": (np.dstack([cc / 40, ac]), un),
        # Where nothing is to be seen a number brighter than any of the picture's: no data. (`half`: nowhere more than half opaque.)
        "cutf_nodata": (np.dstack([over(cf, 1e6), ac]), un), "cutf_nodata_pre": (np.dstack([over(cf * ac, np.finfo(np.float32).max), ac]), pre),
        "cuth_nodata": (np.dstack([over(cf, 65504), ac]).astype(np.float16), un), "cutd_nodata": (np.dstack([over(cf, 1e300), ac]).astype(np.float64), un),
        "cut_heights": (np.dstack([over(cf[:, :, 1:2] * 3000, 65535), ac]), un),
        "cut_heights_pre": (np.dstack([over(cf[:, :, 1:2] * 3000 * half, 1e6), half]), pre),
        "cut32_nodata": (np.dstack([over(c16.astype(np.uint32), 2**32 - 1), ac32]), un),
    }
    layouts = {
        "raw": {}, "raw_be_planar": dict(byteorder=">", planarconfig="separate"), "raw_tile": dict(tile=(16, 32)),
        "strip_lzw": dict(compression="lzw", rowsperstrip=7), "strip_lzw_p": dict(compression="lzw", rowsperstrip=16, predictor=True),
        "strip_zlib_be_p": dict(compression="zlib", rowsperstrip=10, predictor=True, byteorder=">"),
        "tile_zlib_p": dict(compression="zlib", tile=(32, 16), predictor=True), "one_zlib": dict(compression="zlib", rowsperstrip=h),
        "tile_zstd": dict(compression="zstd", tile=(16, 16)), "planar_lzw_p": dict(compression="lzw", rowsperstrip=9, predictor=True, planarconfig="separate"),
        "planar_tile_zlib_be": dict(compression="zlib", tile=(16, 32), planarconfig="separate", byteorder=">"),
        "strip_packbits": dict(compression="packbits", rowsperstrip=5),
    }
    turn = 0
    for name, (data, extra) in kinds.items():
        rgb_like = data.ndim == 3 and data.shape[2] >= 3
        for layout, kw in layouts.items():
            kw = dict(kw)
            if data.dtype.kind in "ui" and data.dtype.itemsize == 8:
                kw.pop("predictor", None)     # (tifffile has none for them)
            if kw.get("planarconfig"):
                if data.ndim == 2:
                    continue
                data_out = np.moveaxis(data, 2, 0)
            else:
                data_out = data
                if data.ndim == 3:
                    kw["planarconfig"] = "contig"
            turn = turn % 8 + 1
            tags = [(274, "H", 1, turn if layout not in ("raw", "strip_lzw", "strip_lzw_p") else 1, True)]
            if name == "rgba16":
                tags.append((34675, "B", len(icc), icc, True))
            if kw.pop("byteorder", "<") == ">":
                data_out, kw["byteorder"] = data_out.astype(data.dtype.newbyteorder(">")), ">"
            tifffile.imwrite(os.path.join(out, f"{name}_{layout}.tif"), data_out, photometric="rgb" if rgb_like else "minisblack",
                             extrasamples=[extra] if extra else None, metadata=None, software=False, extratags=tags, **kw)
    # MinIsWhite, palettes with colours of 16 bits, packed samples, and what other programs write.
    for name, data, extra in (("white_greya8", np.dstack([255 - c8[:, :, 1:2], a8]), un), ("white_grey16", 65535 - c16[:, :, 1], None),
                              ("white_greya16_pre", np.dstack([65535 - times(c16[:, :, 1:2], a16, 65535), a16]), pre)):
        for layout in ("raw", "strip_lzw_p", "tile_zlib_p"):
            tifffile.imwrite(os.path.join(out, f"{name}_{layout}.tif"), data, photometric="miniswhite", extrasamples=[extra] if extra else None,
                             metadata=None, software=False, **({"planarconfig": "contig"} if data.ndim == 3 else {}), **layouts[layout])
    deep = rng.integers(0, 65536, (3, 256), np.uint16)
    index = c8[:, :, 1]
    for name, table in (("palette_deep", deep), ("palette_257", (deep >> 8) * 257), ("palette_256", (deep >> 8) * 256)):
        tifffile.imwrite(os.path.join(out, f"{name}.tif"), index, photometric="palette", colormap=table, compression="lzw", metadata=None, software=False)
    tifffile.imwrite(os.path.join(out, "palette_deep_index16.tif"), c16[:, :, 1], photometric="palette", colormap=rng.integers(0, 65536, (3, 65536), np.uint16),
                     compression="zlib", metadata=None, software=False, extratags=[(274, "H", 1, 5, True)])
    for bits in (4, 10, 12, 14):
        data = np.dstack([c16, a16]) >> (16 - bits)
        for name, planes, extra in ((f"rgba_{bits}bits", data, 2), (f"rgb_{bits}bits", data[:, :, :3], None), (f"greya_{bits}bits", data[:, :, 2:], 1)):
            write_packed(os.path.join(out, f"{name}.tif"), planes, bits, extra)
    write_packed(os.path.join(out, "greya_1bit.tif"), np.dstack([c8[:, :, 1:2], a8]).astype(np.uint16) >> 7, 1, 2)
    # Opacity beside "white is zero", in kinds that the plain road opens; and bytes with their bits the other way round, in one run.
    for bits in (4, 10, 12):
        write_packed(os.path.join(out, f"white_greya_{bits}bits.tif"), np.dstack([65535 - c16[:, :, 1:2], a16]) >> (16 - bits), bits, 2, white=0)
    tifffile.imwrite(os.path.join(out, "white_greya16_planar_zstd.tif"), np.stack([65535 - c16[:, :, 1], a16[:, :, 0]]), photometric="miniswhite", planarconfig="separate",
                     extrasamples=[un], compression="zstd", tile=(16, 16), metadata=None, software=False)
    for name, data, extra in (("rgb16", c16, None), ("rgba16", np.dstack([c16, a16]), 2), ("rgba8", np.dstack([c8, a8]), 2), ("greya16", np.dstack([c16[:, :, 1:2], a16]), 1)):
        write_packed(os.path.join(out, f"{name}_fill2.tif"), data, data.dtype.itemsize * 8, extra, turned=True)

    vips = {"uchar": np.dstack([c8, a8]), "ushort": np.dstack([c16, a16]), "float": np.dstack([cf, af]).astype(np.float32), "grey": np.dstack([c16[:, :, 1:2], a16])}
    for name, data in vips.items():
        image = pyvips.Image.new_from_array(data).copy(interpretation={"uchar": "srgb", "ushort": "rgb16", "float": "scrgb", "grey": "grey16"}[name])
        for label, kw in {"none": {}, "lzw": dict(compression="lzw", predictor="horizontal"), "deflate": dict(compression="deflate", tile=True, tile_width=32, tile_height=32),
                          "big": dict(compression="lzw", bigtiff=True), "pre": dict(premultiply=True)}.items():
            if name == "float" and label == "lzw":
                kw = dict(compression="lzw", predictor="float")
            image.tiffsave(os.path.join(out, f"vips_{name}_{label}.tif"), **kw)
    Image.fromarray(np.dstack([c8, a8])).save(os.path.join(out, "pillow_rgba.tif"))
    Image.fromarray(np.dstack([c8, a8])).save(os.path.join(out, "pillow_rgba_lzw.tif"), compression="tiff_lzw")
    Image.fromarray(np.dstack([c8[:, :, 1:2], a8]), "LA").save(os.path.join(out, "pillow_la.tif"), compression="tiff_adobe_deflate")
    Image.fromarray(c16[:, :, 1]).save(os.path.join(out, "pillow_i16.tif"))
    Image.fromarray(cf[:, :, 1]).save(os.path.join(out, "pillow_f.tif"), compression="tiff_lzw")
    cv2.imwrite(os.path.join(out, "opencv_rgb16.tif"), c16[:, :, ::-1])
    cv2.imwrite(os.path.join(out, "opencv_rgba16.tif"), np.dstack([c16[:, :, ::-1], a16]))
    cv2.imwrite(os.path.join(out, "opencv_rgbf.tif"), hdr[:, :, ::-1])


def write_packed(path, data, bits, extra, white=1, turned=False):
    """Samples of `bits` bits, most significant bit first, rows starting on a byte (as tifffile and libtiff read them)."""
    h, w, spp = data.shape
    if bits == data.dtype.itemsize * 8:
        body = data.tobytes()
    else:
        rows = data.reshape(h, -1)
        flat = ((rows[:, :, None] >> np.arange(bits - 1, -1, -1)) & 1).astype(np.uint8).reshape(h, -1)
        body = np.packbits(flat, axis=1).tobytes()
    if turned:
        body = np.packbits(np.unpackbits(np.frombuffer(body, np.uint8)), bitorder="little").tobytes()
    tags = [(256, 3, [w]), (257, 3, [h]), (258, 3, [bits] * spp), (259, 3, [1]), (262, 3, [2 if spp >= 3 else white])] + ([(266, 3, [2])] if turned else []) + [
            (273, 4, [0]), (277, 3, [spp]), (278, 3, [h]), (279, 4, [len(body)])] + ([(338, 3, [extra])] if extra else [])
    size = 8 + 2 + 12 * len(tags) + 4
    extra_data, entries = b"", b""
    offset = size + (2 * spp if spp > 2 else 0)
    for tag, typ, values in tags:
        if tag == 273:
            values = [offset]
        packed = struct.pack("<" + ("H" if typ == 3 else "I") * len(values), *values)
        if len(packed) > 4:
            extra_data, packed = packed, struct.pack("<I", size)
        entries += struct.pack("<HHI", tag, typ, len(values)) + packed.ljust(4, b"\0")
    with open(path, "wb") as fh:
        fh.write(b"II*\0" + struct.pack("<I", 8) + struct.pack("<H", len(tags)) + entries + b"\0" * 4 + extra_data + body)


def make_pngs(out, icc):
    h, w = 45, 67
    rng = np.random.default_rng(7)
    rgb, alpha = photo(np, h, w, 5), photo(np, h, w, 6)[:, :, :1]
    alpha[:9, :9], alpha[-9:, -9:] = 0, 255
    c16, a16 = noise(rng, rgb), noise(rng, alpha)
    key8, key16 = rgb.copy(), c16.copy()
    key8[10:20, 10:30], key16[10:20, 10:30] = (7, 80, 200), (0x1234, 0x5678, 0x9abc)
    key16[20:25, 10:30] = (0x12ff, 0x56ff, 0x9aff)    # the same in its top bytes only
    half = bytes(range(0, 255, 5))
    pack = lambda *v: struct.pack(f">{len(v)}H", *v)    # noqa: E731
    kinds = {
        "rgba8": (np.dstack([rgb, alpha]), 8, 6, None), "rgba16": (np.dstack([c16, a16]), 16, 6, None),
        "greya8": (np.dstack([rgb[:, :, 1:2], alpha]), 8, 4, None), "greya16": (np.dstack([c16[:, :, 1:2], a16]), 16, 4, None),
        "rgb16": (c16, 16, 2, None), "grey16": (c16[:, :, 1], 16, 0, None), "rgb8": (rgb, 8, 2, None), "grey8": (rgb[:, :, 1], 8, 0, None),
        "rgb8_key": (key8, 8, 2, pack(7, 80, 200)), "rgb16_key": (key16, 16, 2, pack(0x1234, 0x5678, 0x9abc)),
        "grey8_key": (key8[:, :, 1], 8, 0, pack(80)), "grey16_key": (key16[:, :, 1], 16, 0, pack(0x5678)),
        "grey1_key": (rgb[:, :, 1] >> 7, 1, 0, pack(1)), "grey2_key": (rgb[:, :, 1] >> 6, 2, 0, pack(2)), "grey4_key": (rgb[:, :, 1] >> 4, 4, 0, pack(9)),
    }
    table = rng.integers(0, 256, (256, 3), np.uint8)
    for depth in (1, 2, 4, 8):
        n = 1 << depth
        for name, trns in (("clear", half[:n]), ("opaque", b"\xff" * n), ("plain", None)):
            kinds[f"palette{depth}_{name}"] = (rgb[:, :, 1] >> (8 - depth), depth, 3, trns)
    gama, srgb = png_chunk(b"gAMA", struct.pack(">I", 45455)), png_chunk(b"sRGB", b"\0")
    linear = png_chunk(b"gAMA", struct.pack(">I", 100000))
    for name, (data, depth, kind, trns) in kinds.items():
        late = ([png_chunk(b"PLTE", table[:1 << depth].tobytes())] if kind == 3 else []) + ([png_chunk(b"tRNS", trns)] if trns is not None else [])
        for label, first, lace in (("", [], False), ("_adam7", [], True), ("_srgb", [srgb, gama], False), ("_linear", [linear], False), ("_icc", [png_iccp(icc)], True)):
            if label in ("_srgb", "_linear", "_icc") and name not in ("rgba8", "rgba16", "greya16", "rgb16", "palette8_clear", "rgb8_key"):
                continue
            with open(os.path.join(out, f"{name}{label}.png"), "wb") as fh:
                fh.write(png_file(np, data, depth, kind, first + late, lace))
    for turn in range(2, 9):
        exif = png_chunk(b"eXIf", b"MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0" + bytes([turn]) + b"\0\0\0\0\0\0")
        for name in ("rgba8", "rgba16", "grey16"):
            data, depth, kind, _ = kinds[name]
            with open(os.path.join(out, f"{name}_turn{turn}.png"), "wb") as fh:
                fh.write(png_file(np, data, depth, kind, [exif], turn % 2 == 0))
    # As other programs write them, with every filter.
    Image.fromarray(np.dstack([rgb, alpha])).save(os.path.join(out, "pillow_rgba.png"))
    Image.fromarray(np.dstack([rgb[:, :, 1:2], alpha]), "LA").save(os.path.join(out, "pillow_la.png"))
    Image.fromarray(c16[:, :, 1]).save(os.path.join(out, "pillow_i16.png"))
    Image.fromarray(rgb).quantize(64).save(os.path.join(out, "pillow_p.png"), transparency=bytes(range(0, 256, 4)))
    cv2.imwrite(os.path.join(out, "opencv_rgba16.png"), np.dstack([c16[:, :, ::-1], a16]))
    cv2.imwrite(os.path.join(out, "opencv_rgb16.png"), c16[:, :, ::-1])
    for name, data, space in (("rgba8", np.dstack([rgb, alpha]), "srgb"), ("rgba16", np.dstack([c16, a16]), "rgb16"), ("greya16", np.dstack([c16[:, :, 1:2], a16]), "grey16")):
        for label, kw in (("", {}), ("_lace", dict(interlace=True, filter="all"))):
            pyvips.Image.new_from_array(data).copy(interpretation=space).pngsave(os.path.join(out, f"vips_{name}{label}.png"), **kw)


def main(argv=None):
    parser = argparse.ArgumentParser()
    parser.add_argument("--out", default=DEFAULT_OUT)
    top = os.path.abspath(parser.parse_args(argv).out)
    out = os.path.join(top, "rich")
    os.makedirs(out, exist_ok=True)
    for old in os.listdir(out):
        os.remove(os.path.join(out, old))
    icc = Image.open(os.path.join(top, "png_rgb8_ppi_icc.png")).info["icc_profile"]
    make_tiffs(out, icc)
    make_pngs(out, icc)
    names = sorted(os.listdir(out)) + sorted("../" + n for n in os.listdir(top) if n.endswith((".tif", ".png", ".apng")))
    index, twice = [], 0
    for name in names:
        got, by = (tiff_rich if name.endswith(".tif") else png_rich)(os.path.join(out, name))
        rich = None
        if got is not None:
            twice += len(by) > 1
            rich = {"width": got.shape[1], "height": got.shape[0], "alpha": got.shape[2] == 4, "bits": got.dtype.itemsize * 8, "by": by,
                    "hidden": os.path.join(out, name) in HIDDEN}
            with open(os.path.join(out, name.replace("../", "") + ".rich"), "wb") as fh:
                fh.write(got.tobytes())
        index.append({"name": name, "rich": rich})
    with open(os.path.join(out, "index.json"), "w", encoding="utf-8", newline="\n") as fh:
        json.dump(index, fh, indent=1)
        fh.write("\n")
    rich = [e for e in index if e["rich"]]
    print(f"{len(index)} files, {len(rich)} of them rich, {twice} of those read alike by two libraries or more")
    make_rich_codecs.write(out, icc)


if __name__ == "__main__":
    main()
