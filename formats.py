"""Image formats for Deep Field Viewer: which library reads and writes each
one, chosen by benchmark (see the README's format table).

Reading   TIFF and FITS have their own parallel loaders in imaging.py. JPEG,
          PNG, WebP, GIF, AVIF, HEIC and SVG go through libvips (streamed, with
          colour profiles). Everything else is decoded to an array here, by
          imagecodecs (JPEG XL, JPEG 2000, JPEG XR, QOI, BMP, TGA, DDS, EXR,
          HDR ...), Pillow (PSD, ICO, PPM ...) or, as a last resort, Windows'
          own codecs (camera RAW, HEIC when the Store extensions are installed).

Writing   SAVE lists every output format. "vips" formats are streamed by
          libvips; "array" formats get the finished pixels as a numpy array.
          PNG is written by write_png below, which compresses on every core.
"""

import io
import math
import os
import struct
import zlib
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass

import numpy as np


class Cancelled(Exception):
    pass


# ---------------------------------------------------------------------------
# What can be opened
# ---------------------------------------------------------------------------

TIFF_EXTS = (".tif", ".tiff", ".btf", ".tf8")
FITS_EXTS = (".fits", ".fit", ".fts")
VIPS_EXTS = (".jpg", ".jpeg", ".jpe", ".jfif", ".png", ".webp", ".gif", ".avif", ".heic", ".heif",
             ".svg")
JXL_EXTS = (".jxl",)
JP2_EXTS = (".jp2", ".j2k", ".j2c", ".jpc", ".jpf", ".jpx")
CODEC_EXTS = (".jxr", ".wdp", ".hdp", ".qoi", ".bmp", ".dib", ".tga", ".dds", ".exr", ".hdr",
              ".pcx", ".jls", ".apng")
PILLOW_EXTS = (".psd", ".ico", ".cur", ".icns", ".ppm", ".pgm", ".pbm", ".pnm", ".pfm", ".sgi",
               ".rgb", ".bw", ".xbm", ".xpm", ".ras", ".im", ".msp", ".dcx", ".blp", ".pcd")
RAW_EXTS = (".dng", ".cr2", ".cr3", ".nef", ".nrw", ".arw", ".srf", ".sr2", ".raf", ".orf",
            ".rw2", ".pef", ".srw", ".erf", ".kdc", ".dcr", ".mrw", ".3fr", ".x3f")

# Decoded here to an array, never offered to libvips first (it would fail, or
# for RAW show the small embedded thumbnail instead of the photo).
ARRAY_FIRST = JXL_EXTS + JP2_EXTS + CODEC_EXTS + PILLOW_EXTS + RAW_EXTS
READ_EXTS = TIFF_EXTS + FITS_EXTS + VIPS_EXTS + ARRAY_FIRST


def probe_size(path):
    """(width, height) from the file header when that's cheap to get, else None."""
    try:
        from PIL import Image
        with Image.open(path) as img:
            return img.size
    except Exception:
        return None


def to_rgb8(arr):
    """Any decoded array as contiguous (h, w, 3) uint8. Returns (pixels, bits per sample
    of the source). Transparency is flattened onto black; high-range data is
    brought down to 8 bits."""
    arr = np.asarray(arr)
    while arr.ndim > 3:          # animation frames, mip levels: take the first
        arr = arr[0]
    if arr.ndim == 2:
        arr = arr[:, :, None]
    elif arr.shape[2] > 4 and arr.shape[0] <= 4:
        arr = np.moveaxis(arr, 0, 2)   # planes first
    if arr.shape[2] > 4:
        arr = arr[:, :, :3]
    bits = 8
    if arr.dtype == np.bool_:
        arr = arr.astype(np.uint8) * 255
    elif arr.dtype == np.uint16:
        bits = 16
        arr = (arr >> 8).astype(np.uint8)
    elif arr.dtype.kind == "f":
        bits = arr.dtype.itemsize * 8
        # scene-linear (EXR, Radiance HDR): clip to display range, then a 2.2 gamma
        colour = np.clip(np.nan_to_num(arr[:, :, :3] if arr.shape[2] >= 3 else arr[:, :, :1]), 0, 1)
        colour = (colour ** (1 / 2.2) * 255 + 0.5).astype(np.uint8)
        arr = np.concatenate([colour, (np.clip(arr[:, :, 3:4], 0, 1) * 255).astype(np.uint8)], 2) \
            if arr.shape[2] in (2, 4) else colour
    elif arr.dtype != np.uint8:
        bits = arr.dtype.itemsize * 8
        info = np.iinfo(arr.dtype)
        arr = ((arr.astype(np.float64) - info.min) * (255.0 / (info.max - info.min))).astype(np.uint8)
    channels = arr.shape[2]
    if channels in (2, 4):       # last channel is alpha: composite onto black
        alpha = arr[:, :, -1:].astype(np.uint16)
        colour = ((arr[:, :, :-1].astype(np.uint16) * alpha + 127) // 255).astype(np.uint8)
        arr = colour
        channels -= 1
    if channels == 1:
        arr = np.repeat(arr, 3, axis=2)
    elif channels != 3:
        arr = arr[:, :, :3]
    return np.ascontiguousarray(arr), bits


_CODEC_BY_EXT = {
    ".jxr": "jpegxr", ".wdp": "jpegxr", ".hdp": "jpegxr", ".qoi": "qoi", ".bmp": "bmp",
    ".dib": "bmp", ".tga": "tga", ".dds": "dds", ".exr": "exr", ".hdr": "rgbe", ".pcx": "pcx",
    ".jls": "jpegls", ".apng": "apng",
}
# What a file really is, whatever it is called: (offset, magic bytes) -> codec.
_CODEC_BY_MAGIC = (
    (0, b"\xff\x0a", "jpegxl"), (0, b"\x00\x00\x00\x0cJXL \r\n\x87\n", "jpegxl"),
    (0, b"\x00\x00\x00\x0cjP  \r\n\x87\n", "jpeg2k"), (0, b"\xff\x4f\xff\x51", "jpeg2k"),
    (0, b"II\xbc", "jpegxr"), (0, b"qoif", "qoi"), (0, b"BM", "bmp"), (0, b"DDS ", "dds"),
    (0, b"\x76\x2f\x31\x01", "exr"), (0, b"#?RADIANCE", "rgbe"), (0, b"#?RGBE", "rgbe"),
)


_CODEC_NAMES = {"jpegxl": "JPEG XL", "jpeg2k": "JPEG 2000", "jpegxr": "JPEG XR",
                "rgbe": "Radiance HDR", "exr": "OpenEXR", "jpegls": "JPEG-LS"}


def _decode_codecs(path, ext, threads):
    import imagecodecs
    with open(path, "rb") as fh:
        data = fh.read()
    name = next((codec for at, magic, codec in _CODEC_BY_MAGIC if data[at:at + len(magic)] == magic),
                None)
    if name is None:
        name = ("jpegxl" if ext in JXL_EXTS else "jpeg2k" if ext in JP2_EXTS
                else _CODEC_BY_EXT.get(ext))
    if name is None:
        raise ValueError("not a format imagecodecs reads here")
    decoder = getattr(imagecodecs, name + "_decode")
    kind = _CODEC_NAMES.get(name, name.upper())
    if name in ("jpegxl", "jpeg2k"):
        return decoder(data, numthreads=threads), None, kind
    return decoder(data), None, kind


def _decode_pillow(path, ext, threads):
    from PIL import Image
    Image.MAX_IMAGE_PIXELS = None   # these are meant to be huge
    with Image.open(path) as img:
        icc = img.info.get("icc_profile")
        kind = img.format or ext[1:].upper()
        if 2 <= img.getexif().get(0x0112, 1) <= 8:   # stored sideways: turn it upright
            from PIL import ImageOps
            img = ImageOps.exif_transpose(img)
        if img.mode in ("I;16", "I;16L", "I;16B", "I", "F"):
            arr = np.asarray(img)
            if arr.dtype.kind == "f" or arr.dtype.itemsize > 2:
                lo, hi = float(np.nanmin(arr)), float(np.nanmax(arr))
                arr = ((arr - lo) * (65535.0 / max(hi - lo, 1e-12))).astype(np.uint16)
            return arr, None, kind
        if img.mode not in ("RGB", "RGBA", "L", "LA"):
            if img.mode not in ("P", "PA", "1"):
                icc = None          # e.g. CMYK: the profile no longer describes the pixels
            img = img.convert("RGBA" if "A" in img.mode or "transparency" in img.info else "RGB")
        return np.asarray(img), icc, kind


def _decode_wic(path, ext, threads):
    import imagecodecs
    with open(path, "rb") as fh:
        return imagecodecs.wic_decode(fh.read()), None, ext[1:].upper()


def decode(path, threads=8):
    """Decode a whole image file to (rgb8 array, info) with whichever library can.

    info: {'bits': bits per sample in the file, 'icc': profile bytes or None,
           'how': what the file is and which decoder read it}
    """
    ext = os.path.splitext(path)[1].lower()
    codecs, pillow, wic = (("imagecodecs", _decode_codecs), ("Pillow", _decode_pillow),
                           ("Windows codecs", _decode_wic))
    if ext in RAW_EXTS or ext in (".heic", ".heif"):
        order = (wic, pillow)
    elif ext in PILLOW_EXTS:
        order = (pillow, codecs, wic)
    else:
        order = (codecs, pillow, wic)
    errors = []
    for how, decoder in order:
        try:
            arr, icc, kind = decoder(path, ext, threads)
            rgb, bits = to_rgb8(arr)
            if rgb.shape[0] < 1 or rgb.shape[1] < 1:
                raise ValueError("empty image")
            return rgb, {"bits": bits, "icc": icc, "how": f"{kind} via {how}"}
        except MemoryError:
            raise
        except Exception as exc:
            errors.append(f"{how}: {str(exc).strip().splitlines()[0][:120] if str(exc).strip() else type(exc).__name__}")
    hint = ""
    if ext in RAW_EXTS:
        hint = ("\n\nCamera RAW files open through Windows' own codecs: install Microsoft's free "
                "\"Raw Image Extension\" from the Microsoft Store.")
    elif ext in (".heic", ".heif"):
        hint = ("\n\nHEIC photos open through Windows' own codecs: install \"HEIF Image Extensions\" "
                "and \"HEVC Video Extensions\" from the Microsoft Store.")
    raise ValueError("No decoder could read this file.\n" + "\n".join(errors) + hint)


# ---------------------------------------------------------------------------
# FITS (astronomy): read by imaging.py band by band through these helpers
# ---------------------------------------------------------------------------

_FITS_DTYPES = {8: "u1", 16: ">i2", 32: ">i4", 64: ">i8", -32: ">f4", -64: ">f8"}


def _fits_cards(block):
    cards, end = {}, False
    for i in range(0, len(block), 80):
        card = block[i:i + 80].decode("ascii", "replace")
        key = card[:8].strip()
        if key == "END":
            end = True
            break
        if card[8:10] != "= ":
            continue
        text = card[10:].strip()
        if text.startswith("'"):
            close = text.find("'", 1)
            value = text[1:close if close > 0 else None].strip()
        else:
            text = text.split("/")[0].strip()
            if text in ("T", "F"):
                value = text == "T"
            else:
                try:
                    value = int(text)
                except ValueError:
                    try:
                        value = float(text.replace("D", "E"))
                    except ValueError:
                        value = text
        cards[key] = value
    return cards, end


def fits_open(path):
    """Find the first image in a FITS file. Returns a dict with the memory-mapped
    pixels as `data` (planes, rows, columns; rows run bottom to top)."""
    with open(path, "rb") as fh:
        if fh.read(6) != b"SIMPLE":
            raise ValueError("not a FITS file")
        fh.seek(0)
        while True:
            cards = {}
            while True:
                block = fh.read(2880)
                if len(block) < 2880:
                    raise ValueError("no image found in this FITS file")
                part, end = _fits_cards(block)
                cards.update(part)
                if end:
                    break
            offset = fh.tell()
            bitpix = int(cards.get("BITPIX", 0))
            dims = [int(cards.get(f"NAXIS{i + 1}", 0)) for i in range(int(cards.get("NAXIS", 0)))]
            is_image = "XTENSION" not in cards or str(cards["XTENSION"]).strip() == "IMAGE"
            if is_image and len(dims) >= 2 and min(dims) > 0 and bitpix in _FITS_DTYPES:
                break
            count = math.prod(dims) if dims else 0
            size = abs(bitpix) // 8 * int(cards.get("GCOUNT", 1)) * (int(cards.get("PCOUNT", 0)) + count)
            fh.seek(offset + -(-size // 2880) * 2880)
    width, height = dims[0], dims[1]
    planes = math.prod(dims[2:]) if len(dims) > 2 else 1
    data = np.memmap(path, _FITS_DTYPES[bitpix], "r", offset, (planes, height, width))
    return {"width": width, "height": height, "planes": 3 if planes >= 3 else 1,
            "bitpix": bitpix, "data": data}


def _mtf(m, x):
    """Midtones transfer function: 0 -> 0, m -> 0.5, 1 -> 1."""
    return (m - 1) * x / ((2 * m - 1) * x - m)


def fits_stretch(info):
    """A function turning raw FITS values into display bytes.

    8-bit files are shown as they are. Otherwise the range is found from a
    sample of the image; data that is still linear (a dark background with a
    few bright stars) gets the usual astronomy auto-stretch, the midtones
    transfer function with the background placed at 25% grey.
    """
    data, planes = info["data"], info["planes"]
    if info["bitpix"] == 8:
        return lambda raw: raw
    h, w = info["height"], info["width"]
    step = max(1, int(math.sqrt(h * w * planes / 2_000_000)))
    sample = np.asarray(data[:planes, ::step, ::step], np.float64).ravel()
    sample = sample[np.isfinite(sample)]
    if sample.size == 0:
        lo, hi, c0, m = 0.0, 1.0, 0.0, 0.5
    else:
        lo, hi = float(sample.min()), float(np.percentile(sample, 99.995))
        if hi <= lo:
            hi = lo + 1.0
        x = np.clip((sample - lo) / (hi - lo), 0, 1)
        median = float(np.median(x))
        if median >= 0.1:           # already stretched for display: leave the tones alone
            c0, m = 0.0, 0.5
        else:
            madn = 1.4826 * float(np.median(np.abs(x - median)))
            c0 = min(max(median - 2.8 * madn, 0.0), 0.999)
            m = _mtf(0.25, max(median - c0, 1e-6))

    def stretch(values):
        x = (values.astype(np.float32) - lo) / (hi - lo)
        x = np.clip((np.nan_to_num(x) - c0) / (1 - c0), 0, 1)
        if m != 0.5:
            x = _mtf(np.float32(m), x)
        return (x * 255 + 0.5).astype(np.uint8)

    if info["bitpix"] == 16:        # only 65,536 possible values: look them up
        lut = stretch(np.arange(-32768, 32768, dtype=np.int32))
        return lambda raw: lut[raw.astype(np.int32) + 32768]
    return stretch


def write_fits(path, arr, cancel=None, on_progress=None):
    """8-bit RGB as a FITS cube (3 planes), rows bottom to top as FITS expects."""
    h, w = arr.shape[:2]

    def card(key, value, comment=""):
        text = f"{key:<8}= {value:>20}"
        if comment:
            text += f" / {comment}"
        return f"{text:<80}"[:80]

    header = "".join([card("SIMPLE", "T", "conforms to the FITS standard"), card("BITPIX", 8, "8-bit unsigned"),
                      card("NAXIS", 3), card("NAXIS1", w), card("NAXIS2", h),
                      card("NAXIS3", 3, "red, green, blue"), f"{'END':<80}"])
    header += " " * (-len(header) % 2880)
    with open(path, "wb") as fh:
        fh.write(header.encode("ascii"))
        rows = max(1, (8 << 20) // max(1, w))
        for plane in range(3):
            for top in range(h, 0, -rows):
                if cancel is not None and cancel.is_set():
                    raise Cancelled()
                fh.write(np.ascontiguousarray(arr[max(0, top - rows):top, :, plane][::-1]).data)
                if on_progress is not None:
                    on_progress(100 * (plane + 1 - top / h + rows / h) / 3)
        fh.write(b"\0" * (-(3 * h * w) % 2880))


# ---------------------------------------------------------------------------
# PNG, compressed on every core
# ---------------------------------------------------------------------------

def _adler32_combine(a1, a2, len2):
    """Adler-32 of two byte strings joined, from each one's Adler-32."""
    mod = 65521
    rem = len2 % mod
    s1, s2 = a1 & 0xFFFF, (a1 >> 16) & 0xFFFF
    t1, t2 = a2 & 0xFFFF, (a2 >> 16) & 0xFFFF
    return (((s2 + t2 + rem * s1 - rem) % mod) << 16) | ((s1 + t1 - 1) % mod)


PNG_SLAB_CHUNK = b"dfSL"   # private, ancillary, not copied by editors that change the pixels


def write_png(path, arr, icc=None, ppi=None, threads=8, level=6, cancel=None, on_progress=None):
    """Write 8-bit RGB as PNG about eight times faster than libpng does.

    The image is cut into slabs of rows. Each slab is filtered (PNG's "Sub"
    filter) and deflated on its own thread, ending on a byte boundary, so the
    pieces simply join into one valid zlib stream that any PNG reader opens.
    Each slab gets its own IDAT chunk and a small private chunk records the
    slab height, which lets read_png_slabs load the file back in parallel.
    """
    h, w = arr.shape[:2]
    stride = w * 3
    rows_per = 128 * max(1, min(32, (4 << 20) // (stride * 128)))
    starts = range(0, h, rows_per)

    def slab(y0):
        if cancel is not None and cancel.is_set():
            raise Cancelled()
        y1 = min(h, y0 + rows_per)
        flat = arr[y0:y1].reshape(y1 - y0, stride)
        filtered = np.empty((y1 - y0, 1 + stride), np.uint8)
        filtered[:, 0] = 1                                   # filter type: Sub
        filtered[:, 1:4] = flat[:, :3]
        np.subtract(flat[:, 3:], flat[:, :-3], out=filtered[:, 4:])
        deflate = zlib.compressobj(level, zlib.DEFLATED, -15)
        data = deflate.compress(filtered)
        data += deflate.flush(zlib.Z_FINISH if y1 == h else zlib.Z_FULL_FLUSH)
        return data, zlib.adler32(filtered), filtered.size

    def chunk(fh, tag, data):
        fh.write(struct.pack(">I", len(data)))
        fh.write(tag)
        fh.write(data)
        fh.write(struct.pack(">I", zlib.crc32(data, zlib.crc32(tag))))

    pool = ThreadPoolExecutor(max(1, threads))
    try:
        with open(path, "wb") as fh:
            fh.write(b"\x89PNG\r\n\x1a\n")
            chunk(fh, b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0))
            if icc:
                chunk(fh, b"iCCP", b"ICC Profile\0\0" + zlib.compress(bytes(icc), 9))
            else:
                chunk(fh, b"sRGB", b"\0")
            if ppi:
                per_metre = round(ppi / 0.0254)
                chunk(fh, b"pHYs", struct.pack(">IIB", per_metre, per_metre, 1))
            chunk(fh, PNG_SLAB_CHUNK, struct.pack(">BI", 1, rows_per))
            adler, prefix = 1, b"\x78\x9c"                   # zlib header
            # At most a few slabs wait in memory for their turn to be written.
            pending, todo = [], iter(starts)
            written = 0
            while True:
                while len(pending) < 2 * max(1, threads):
                    y0 = next(todo, None)
                    if y0 is None:
                        break
                    pending.append(pool.submit(slab, y0))
                if not pending:
                    break
                data, slab_adler, size = pending.pop(0).result()
                adler = _adler32_combine(adler, slab_adler, size)
                chunk(fh, b"IDAT", prefix + data)
                prefix = b""
                written += 1
                if on_progress is not None:
                    on_progress(100 * written / len(starts))
            chunk(fh, b"IDAT", struct.pack(">I", adler))
            chunk(fh, b"IEND", b"")
    finally:
        pool.shutdown(wait=True, cancel_futures=True)


def read_png_slabs(path):
    """If a PNG was written by write_png, where its slabs are; otherwise None.

    Returns {'width', 'height', 'rows_per', 'icc', 'ppi', 'slabs': [(offset, length), ...]}.
    """
    with open(path, "rb") as fh:
        if fh.read(8) != b"\x89PNG\r\n\x1a\n":
            return None
        rows_per = icc = ppi = None
        width = height = 0
        slabs = []
        while True:
            head = fh.read(8)
            if len(head) < 8:
                return None
            size, tag = struct.unpack(">I4s", head)
            if tag == b"IHDR":
                width, height, depth, kind, _, _, interlace = struct.unpack(">IIBBBBB", fh.read(13))
                if (depth, kind, interlace) != (8, 2, 0):
                    return None
                fh.seek(4, 1)
            elif tag == PNG_SLAB_CHUNK:
                version, rows_per = struct.unpack(">BI", fh.read(5))
                if version != 1 or rows_per < 1:
                    return None
                fh.seek(size - 5 + 4, 1)
            elif tag == b"iCCP":
                data = fh.read(size)
                try:
                    icc = zlib.decompress(data[data.index(b"\0") + 2:])
                except (ValueError, zlib.error):
                    icc = None
                fh.seek(4, 1)
            elif tag == b"pHYs":
                x, _, unit = struct.unpack(">IIB", fh.read(9))
                ppi = x * 0.0254 if unit == 1 else None
                fh.seek(size - 9 + 4, 1)
            elif tag == b"IDAT":
                if rows_per is None:
                    return None          # an ordinary PNG: stop at once
                slabs.append((fh.tell(), size))
                fh.seek(size + 4, 1)
            elif tag == b"IEND":
                break
            else:
                fh.seek(size + 4, 1)
    count = -(-height // rows_per) if rows_per else 0
    if not width or len(slabs) != count + 1 or slabs[-1][1] != 4:
        return None
    return {"width": width, "height": height, "rows_per": rows_per, "icc": icc, "ppi": ppi,
            "slabs": slabs[:-1]}


def read_png_slab(data, first, rows, width, out):
    """Inflate one slab and undo the Sub filter into out (rows, width, 3)."""
    raw = zlib.decompressobj(-15).decompress(data[2:] if first else data)
    lines = np.frombuffer(raw, np.uint8).reshape(rows, 1 + width * 3)
    if (lines[:, 0] != 1).any():
        raise ValueError("unexpected PNG filter in a slab")
    # Sub stored each byte minus the one a pixel to its left; a running sum
    # along the row (wrapping at 256) brings the pixels back.
    np.cumsum(lines[:, 1:].reshape(rows, width, 3), axis=1, dtype=np.uint8, out=out)


# ---------------------------------------------------------------------------
# What can be saved
# ---------------------------------------------------------------------------

@dataclass(frozen=True)
class SaveFormat:
    key: str
    label: str               # shown in the format list
    ext: str                 # file extension written
    saver: str               # "vips": streamed by libvips; "array": handed the pixels
    quality: int = 0         # default quality (1-100) when the format is lossy, else 0
    lossless: bool = False   # a lossy format that can also be saved without loss
    icc: bool = False        # can carry a colour profile (others are converted to sRGB)
    max_side: int = 0        # the format's own size limit in pixels a side, 0 = none that matters
    note: str = ""           # shown under the format list


SAVE = {f.key: f for f in (
    SaveFormat("jpeg", "JPEG", ".jpg", "vips", quality=100, icc=True, max_side=65535,
               note="Opens everywhere. What print labs expect."),
    SaveFormat("png", "PNG (lossless)", ".png", "array", icc=True,
               note="Lossless. Written on all CPU cores."),
    SaveFormat("tiff", "TIFF (lossless, LZW)", ".tif", "array", icc=True,
               note="Lossless. The safest choice for very large images."),
    SaveFormat("webp", "WebP", ".webp", "vips", quality=90, lossless=True, icc=True, max_side=16383,
               note="Small files for the web. At most 16,383 px a side."),
    SaveFormat("jxl", "JPEG XL", ".jxl", "array", quality=90, lossless=True,
               note="Smaller than JPEG at the same quality, or lossless. Newer apps only."),
    SaveFormat("avif", "AVIF", ".avif", "vips", quality=80, lossless=True, icc=True, max_side=16384,
               note="Very small files. Slow to write."),
    SaveFormat("jp2", "JPEG 2000", ".jp2", "array", quality=90, lossless=True,
               note="Used in archives, cinema and medical imaging."),
    SaveFormat("jxr", "JPEG XR", ".jxr", "array", quality=90, max_side=65535),
    SaveFormat("gif", "GIF (256 colours)", ".gif", "array", max_side=65535,
               note="Only 256 colours: photos will show banding."),
    SaveFormat("bmp", "BMP (uncompressed)", ".bmp", "array", max_side=32767),
    SaveFormat("tga", "TGA (uncompressed)", ".tga", "array", max_side=65535),
    SaveFormat("qoi", "QOI (lossless, fast)", ".qoi", "array"),
    SaveFormat("ppm", "PPM (uncompressed)", ".ppm", "array"),
    SaveFormat("fits", "FITS (astronomy)", ".fits", "array",
               note="8-bit RGB cube for astronomy software."),
    SaveFormat("pdf", "PDF (one page)", ".pdf", "array", quality=95, max_side=65535,
               note="A single page at the size and PPI chosen."),
    SaveFormat("ico", "ICO (Windows icon)", ".ico", "array",
               note="Shrunk onto a square 256 px icon."),
)}
EXT_TO_KEY = {f.ext: f.key for f in SAVE.values()}
EXT_TO_KEY.update({".jpeg": "jpeg", ".jpe": "jpeg", ".jfif": "jpeg", ".tiff": "tiff", ".fit": "fits",
                   ".fts": "fits", ".j2k": "jp2", ".wdp": "jxr", ".hdp": "jxr"})


def format_for_path(path):
    """The SaveFormat a file name's extension asks for, or None."""
    return SAVE.get(EXT_TO_KEY.get(os.path.splitext(path)[1].lower()))


def jxl_distance(quality):
    """libjxl's own quality -> distance mapping (90 -> 1.0, visually lossless)."""
    if quality >= 100:
        return 0.0
    if quality >= 30:
        return 0.1 + (100 - quality) * 0.09
    return 53 / 3000 * quality * quality - 23 / 20 * quality + 25


def save_vips(fmt, image, path, quality=90, lossless=False):
    """Save a libvips image; libvips pulls the pixels through as it writes."""
    q = int(min(100, max(1, quality)))
    if fmt.key == "jpeg":
        # 4:4:4 keeps full colour detail; optimised Huffman tables cost time
        # and only pay off (about 10% smaller) near the top of the range.
        image.jpegsave(path, Q=q, subsample_mode="off", optimize_coding=q >= 98)
    elif fmt.key == "webp":
        image.webpsave(path, Q=q, lossless=bool(lossless), effort=2)
    elif fmt.key == "avif":
        image.heifsave(path, compression="av1", Q=q, lossless=bool(lossless), effort=3,
                       subsample_mode="off" if q >= 90 or lossless else "auto")
    elif fmt.key == "png":
        image.pngsave(path, compression=6)
    elif fmt.key == "tiff":
        image.tiffsave(path, compression="lzw", predictor="horizontal", resunit="inch",
                       xres=image.xres, yres=image.yres, bigtiff=True)
    else:
        raise ValueError(f"{fmt.label} can't be streamed")


def save_array(fmt, arr, path, icc=None, ppi=96.0, quality=90, lossless=False, threads=8,
               cancel=None, on_progress=None):
    """Save (h, w, 3) uint8 pixels. `arr` may be a view into a bigger image."""
    q = int(min(100, max(1, quality)))
    h, w = arr.shape[:2]
    key = fmt.key
    if key == "png":
        write_png(path, arr, icc=icc, ppi=ppi, threads=threads, cancel=cancel,
                  on_progress=on_progress)
        return
    if key == "tiff":
        import tifffile
        raw = h * w * 3
        # About 4 MB a strip, in a height the loader's 128-row bands divide evenly.
        rows = (4 << 20) // (w * 3)
        rows = min(512, rows // 128 * 128) if rows >= 128 else max(16, 1 << (max(rows, 1).bit_length() - 1))
        if on_progress is not None:
            on_progress(-1)
        tifffile.imwrite(path, arr, photometric="rgb", compression="lzw", predictor=True,
                         rowsperstrip=rows, maxworkers=threads, iccprofile=bytes(icc) if icc else None,
                         resolution=(ppi, ppi), resolutionunit="INCH", metadata=None,
                         bigtiff=raw > 3_500_000_000)
        return
    if key == "fits":
        write_fits(path, arr, cancel=cancel, on_progress=on_progress)
        return
    if on_progress is not None:
        on_progress(-1)             # these encoders report nothing until they finish
    arr = np.ascontiguousarray(arr)
    if key in ("jxl", "jp2", "jxr", "qoi"):
        import imagecodecs
        if key == "jxl":
            if lossless or q >= 100:
                data = imagecodecs.jpegxl_encode(arr, lossless=True, effort=3, numthreads=threads)
            else:
                data = imagecodecs.jpegxl_encode(arr, distance=jxl_distance(q), effort=3,
                                                 numthreads=threads)
        elif key == "jp2":
            if lossless or q >= 100:
                data = imagecodecs.jpeg2k_encode(arr, codecformat="jp2", reversible=True,
                                                 numthreads=threads)
            else:   # level is the target signal-to-noise ratio in dB
                data = imagecodecs.jpeg2k_encode(arr, level=26 + q * 0.24, codecformat="jp2",
                                                 numthreads=threads)
        elif key == "jxr":
            data = imagecodecs.jpegxr_encode(arr, level=q / 100, resolution=(ppi, ppi))
        else:
            data = imagecodecs.qoi_encode(arr)
        with open(path, "wb") as fh:
            fh.write(data)
        return
    from PIL import Image
    image = Image.frombuffer("RGB", (w, h), arr, "raw", "RGB", 0, 1)
    if key == "bmp":
        image.save(path, "BMP", dpi=(ppi, ppi))
    elif key == "tga":
        image.save(path, "TGA")
    elif key == "ppm":
        image.save(path, "PPM")
    elif key == "gif":
        image.save(path, "GIF")
    elif key == "pdf":
        image.save(path, "PDF", resolution=float(ppi), quality=q)
    elif key == "ico":
        # Icons are square: centre the picture on a transparent 256 px tile.
        image.thumbnail((256, 256), Image.Resampling.LANCZOS)
        tile = Image.new("RGBA", (256, 256), (0, 0, 0, 0))
        tile.paste(image, ((256 - image.width) // 2, (256 - image.height) // 2))
        tile.save(path, "ICO", sizes=[(n, n) for n in (16, 24, 32, 48, 64, 128, 256)])
    else:
        raise ValueError(f"no saver for {fmt.label}")
