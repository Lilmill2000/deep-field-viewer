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
import re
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


class TooBig(ValueError):
    """The picture needs more memory than can be spared for it."""


class Damaged(ValueError):
    """The file can't be what its header says it is; no other reader need try."""


# The only Pillow readers a file may reach. Pillow picks the reader from the
# file's first bytes, not its name, and some readers do far more than decode:
# EPS hands the file to Ghostscript (a program looked up on PATH and in the
# current folder), WMF and EMF are played back by Windows GDI.
PILLOW_FORMATS = ("PSD", "ICO", "CUR", "ICNS", "PPM", "SGI", "XBM", "XPM", "SUN", "IM", "MSP",
                  "DCX", "BLP", "PCD", "PCX", "BMP", "DIB", "TGA", "DDS", "QOI", "GIF", "PNG",
                  "JPEG", "JPEG2000", "TIFF", "WEBP", "AVIF")


def _pillow_open(path):
    """Image.open, limited to PILLOW_FORMATS and tried in Pillow's own order."""
    from PIL import Image, UnidentifiedImageError
    Image.MAX_IMAGE_PIXELS = None   # the size is judged here, against the memory that is free
    Image.preinit()                 # the common readers; the rest load only when these all decline
    common = [name for name in Image.ID if name in PILLOW_FORMATS]
    try:
        return Image.open(path, formats=common)
    except UnidentifiedImageError:
        Image.init()
        return Image.open(path, formats=[name for name in Image.ID
                                         if name in PILLOW_FORMATS and name not in common])


def probe_size(path):
    """(width, height) from the file header when that's cheap to get, else None."""
    try:
        with _pillow_open(path) as img:
            return img.size
    except Exception:
        return None


def _check_room(width, height, native, budget, kind):
    """Raise TooBig when decoding width x height pixels would take more than `budget` bytes.

    native: bytes per pixel the decoder itself needs; 3 more hold the 8-bit RGB
    picture unless the decoder hands exactly that back (native == 3).
    """
    if budget is None:
        return
    need = width * height * (native if native == 3 else native + 3)
    if need > budget:
        def size(count):
            return f"{count / 1024**3:.1f} GB" if count >= 1024**3 else f"{max(1, round(count / 1024**2)):,} MB"
        raise TooBig(f"This {kind} picture is {width:,} x {height:,} px and needs about {size(need)} "
                     f"of memory to open, but only {size(max(budget, 0))} can be spared, and this "
                     "format can't be read piece by piece. Close other programs to free memory, "
                     "or convert the picture to TIFF and open that.")


# The colour seen through transparent pixels, everywhere a picture is opened or
# saved (most transparent files are dark artwork drawn for a light page). A
# grey value here keeps grey pictures grey.
PAGE = (255, 255, 255)


def to_rgb8(arr, depth=None, premultiplied=False):
    """Any decoded array as contiguous (h, w, 3) uint8. Returns (pixels, bits per sample
    of the source). Transparency is flattened onto PAGE; high-range data is
    brought down to 8 bits. `depth` is how many bits of each whole-number sample
    the file really uses, when that is fewer than the array's type holds (12-bit
    JPEG 2000 arrives in uint16 as 0..4095, a 4-bit TIFF in uint8 as 0..15).
    `premultiplied`: the colour is already multiplied by the alpha beside it
    (TIFF's "associated" alpha), so only the page behind it is still to add."""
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
    elif arr.dtype == np.uint8 and depth and depth < 8:
        bits = depth
        most = (1 << depth) - 1
        arr = (np.minimum(np.arange(256), most) * 255 // most).astype(np.uint8)[arr]
    elif arr.dtype == np.uint16:
        bits = depth if depth and 8 < depth < 16 else 16
        arr = arr >> (bits - 8)
        if bits < 16:
            np.minimum(arr, 255, out=arr)   # a stray value above the range the file declares
        arr = arr.astype(np.uint8)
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
    if channels in (2, 4):       # last channel is alpha: lay the picture on the page
        alpha, arr = arr[:, :, -1:], arr[:, :, :-1]
        channels -= 1
        if alpha.size and alpha.min() < 255:    # (fully opaque is the usual case, and needs nothing)
            alpha = alpha.astype(np.uint16)
            # Colour brighter than its alpha isn't premultiplied at all; held to it, the sum fits 16 bits.
            ink = np.minimum(arr, alpha) * np.uint16(255) if premultiplied else arr * alpha
            arr = ((ink + np.array(PAGE, np.uint16) * (255 - alpha) + 127) // 255).astype(np.uint8)
            channels = 3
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


def _codec_header(imagecodecs, name, data, budget, kind):
    """What the file's header says about the picture (a dict; empty when this
    imagecodecs has no header reader for the format). Reading it costs well under
    a millisecond, and it is the moment to refuse a picture there is no room for:
    a file of a kilobyte can ask for gigabytes."""
    reader = getattr(imagecodecs, name + "_info", None)
    if reader is None:
        return {}
    head = reader(data)
    shape = tuple(head.get("shape") or ())
    if name == "jpegxl" and (head.get("frames") or 1) > 1:
        shape = shape[1:]            # an animation: only its first frame is decoded
    if len(shape) >= 2:
        channels = shape[2] if len(shape) > 2 else 1
        native = channels * np.dtype(head.get("dtype") or np.uint8).itemsize
        if name == "jpeg2k":
            native += channels * 4   # OpenJPEG decodes into 32-bit numbers before handing over
        _check_room(shape[1], shape[0], native, budget, kind)
    return head


def _jxl_profile(imagecodecs, head, arr):
    """The profile that describes decoded JPEG XL pixels, or None when they are plain sRGB.

    libjxl hands pixels back in the file's own colour space (Display P3, Rec. 2020,
    linear, an embedded ICC ...) and describes any of them as an ICC profile."""
    if arr.dtype.kind == "f":
        return None              # to_rgb8 gamma-encodes floats: no profile describes the result
    try:
        jxl = imagecodecs.JPEGXL
        if (head.get("primaries"), head.get("transfer"), head.get("whitepoint")) == (
                jxl.PRIMARIES.SRGB, jxl.TRANSFER_FUNCTION.SRGB, jxl.WHITE_POINT.D65):
            return None
        icc = bytes(head.get("iccprofile") or b"")
        # A grey profile can't be attached to the RGB pixels the picture becomes.
        return icc if icc[16:20] == b"RGB " else None
    except Exception:
        return None


def _decode_codecs(path, ext, threads, budget):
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
    head = _codec_header(imagecodecs, name, data, budget, kind)
    # 10- and 12-bit samples arrive unscaled in 16-bit numbers from these three
    # (PNG's decoder, for one, stretches low depths to the full range itself).
    depth = head.get("bitspersample") if name in ("jpegxl", "jpeg2k", "jpegls") else None
    if name == "jpegxl":             # index=0: the first frame only, never a (frames, h, w) stack
        arr = decoder(data, index=0, numthreads=threads)
        return arr, _jxl_profile(imagecodecs, head, arr), kind, depth
    if name == "jpeg2k":             # this decoder applies an embedded profile itself
        return decoder(data, numthreads=threads), None, kind, depth
    if name in ("apng", "pcx"):
        return decoder(data, index=0), None, kind, depth
    return decoder(data), None, kind, depth


# Bytes per pixel Pillow itself holds for a picture of each mode (the rest take 4).
_PILLOW_BYTES = {"1": 1, "L": 1, "P": 1, "I;16": 2, "I;16L": 2, "I;16B": 2, "I;16N": 2}


def _decode_pillow(path, ext, threads, budget):
    with _pillow_open(path) as img:
        icc = img.info.get("icc_profile")
        kind = img.format or ext[1:].upper()
        _check_room(img.width, img.height, _PILLOW_BYTES.get(img.mode, 4), budget, kind)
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


def _decode_wic(path, ext, threads, budget):
    import imagecodecs
    with open(path, "rb") as fh:
        data = fh.read()
    kind = ext[1:].upper()
    _codec_header(imagecodecs, "wic", data, budget, kind)
    return imagecodecs.wic_decode(data), None, kind


def decode(path, threads=8, budget=None):
    """Decode a whole image file to (rgb8 array, info) with whichever library can.

    budget: the most memory, in bytes, the decoding may take (None: no limit).
            A picture whose header asks for more raises TooBig before any
            pixel is decoded.
    info: {'bits': bits per sample in the file, 'icc': profile bytes or None,
           'how': what the file is and which decoder read it,
           'grey': the file has one colour channel}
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
            arr, icc, kind, *depth = decoder(path, ext, threads, budget)
            grey = np.ndim(arr) == 2 or (np.ndim(arr) == 3 and np.shape(arr)[2] <= 2)
            rgb, bits = to_rgb8(arr, *depth)
            if rgb.shape[0] < 1 or rgb.shape[1] < 1:
                raise ValueError("empty image")
            return rgb, {"bits": bits, "icc": icc, "how": f"{kind} via {how}", "grey": grey}
        except (MemoryError, TooBig):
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


def incomplete(kind, have, need):
    """The error for a file shorter than its own header says it must be."""
    return Damaged(f"This {kind} file is incomplete: it holds {have:,} of the {need:,} bytes its header "
                   "describes, so it was cut short while being saved, copied or downloaded. If another "
                   "program is still writing it, wait for that to finish and open it again; otherwise "
                   "get a fresh copy of the file.")


_FITS_BAD_HEADER = ("This FITS file's header is damaged (what it says about the picture makes no "
                    "sense), so it can't be opened. Get a fresh copy of the file.")


def fits_open(path, budget=None, threads=8):
    """Find the first image in a FITS file. Returns a dict with the pixels as
    `data` (planes, rows, columns): memory-mapped, or unpacked into memory when
    the file holds them as compressed tiles. Also in the dict:
    top_down  the first row stored is the top one (ROWORDER = 'TOP-DOWN');
              the FITS convention, and the default, is bottom first
    blank     the stored whole number that means "no value here", or None
    invert    bigger stored numbers mean darker (a negative BSCALE)
    Every refusal is a Damaged error in plain words.
    """
    with open(path, "rb") as fh:
        if fh.read(6) != b"SIMPLE":
            raise ValueError("not a FITS file")
        size = os.fstat(fh.fileno()).st_size
        fh.seek(0)
        packed = None
        while True:
            cards = {}
            while True:
                block = fh.read(2880)
                if len(block) < 2880:
                    raise Damaged("There is no picture in this FITS file: it holds only tables or "
                                  "notes, or it was cut short before the picture began.")
                part, end = _fits_cards(block)
                cards.update(part)
                if end:
                    break
            offset = fh.tell()
            try:
                bitpix = int(cards.get("BITPIX", 0))
                naxis = int(cards.get("NAXIS", 0))
                if not 0 <= naxis <= 999:       # the FITS standard's own limit; it is a loop count here
                    raise ValueError
                dims = [int(cards.get(f"NAXIS{i + 1}", 0)) for i in range(naxis)]
                kind = str(cards.get("XTENSION", "IMAGE")).strip()
                if kind == "BINTABLE" and cards.get("ZIMAGE") is True:
                    bitpix, dims, packed = _fits_tiles(fh, cards, offset, size, budget, threads)
                    break
                if kind == "IMAGE" and len(dims) >= 2 and min(dims) > 0 and bitpix in _FITS_DTYPES:
                    break
                count = math.prod(dims) if dims else 0
                skip = abs(bitpix) // 8 * int(cards.get("GCOUNT", 1)) * (int(cards.get("PCOUNT", 0)) + count)
                if skip < 0:                    # would step backwards and read this header again, for ever
                    raise ValueError
            except (TooBig, Damaged):
                raise
            except (ValueError, TypeError, OverflowError):   # e.g. a word where a number belongs
                raise Damaged(_FITS_BAD_HEADER) from None
            fh.seek(offset + -(-skip // 2880) * 2880)
    width, height = dims[0], dims[1]
    planes = math.prod(dims[2:]) if len(dims) > 2 else 1
    if packed is None:
        need = offset + planes * height * width * (abs(bitpix) // 8)
        if need > size:     # (mapping more than the file holds fails with Windows' "not enough memory")
            raise incomplete("FITS", size, need)
        data = np.memmap(path, _FITS_DTYPES[bitpix], "r", offset, (planes, height, width))
    else:
        data = packed.reshape(planes, height, width)
    blank, scale = cards.get("BLANK"), cards.get("BSCALE", 1)
    return {"width": width, "height": height,
            # Three planes are red, green and blue (and so are the first three of
            # four). Any other count is a stack of separate frames: show the first.
            "planes": 3 if planes in (3, 4) else 1,
            "bitpix": bitpix, "data": data,
            "top_down": str(cards.get("ROWORDER", "")).strip().upper() == "TOP-DOWN",
            "blank": blank if bitpix > 0 and type(blank) is int else None,
            "invert": type(scale) in (int, float) and scale < 0}


# How each kind of table column is stored (TFORM's letter), for tile-compressed images.
_FITS_COLUMN = {"L": "u1", "X": "u1", "B": "u1", "A": "S1", "I": ">i2", "J": ">i4", "K": ">i8",
                "E": ">f4", "D": ">f8", "C": ">c8", "M": ">c16"}


def _fits_tiles(fh, cards, start, size, budget, threads):
    """The picture in a tile-compressed image (fpack's .fits.fz, the download
    format of the big archives): a table in which each row holds one packed
    tile. Rice and gzip tiles are unpacked here, on every core, into memory.
    Returns (BITPIX, axis lengths, pixels).

    Lossy float tiles come back without their dither: each value is off by up
    to half a quantisation step, a fraction of the noise, which no screen shows.
    """
    import imagecodecs
    method = str(cards.get("ZCMPTYPE", "")).strip().upper()
    bitpix = int(cards.get("ZBITPIX", 0))
    naxis = int(cards.get("ZNAXIS", 0))
    dims = [int(cards.get(f"ZNAXIS{i + 1}", 0)) for i in range(naxis if 0 <= naxis <= 999 else 0)]
    tile = [int(cards.get(f"ZTILE{i + 1}", dims[0] if i == 0 else 1)) for i in range(len(dims))]
    row_bytes, rows = int(cards.get("NAXIS1", 0)), int(cards.get("NAXIS2", 0))
    heap_at, heap_size = int(cards.get("THEAP", row_bytes * rows)), int(cards.get("PCOUNT", 0))
    if (bitpix not in _FITS_DTYPES or len(dims) < 2 or min(dims) < 1 or min(tile) < 1 or row_bytes < 1
            or rows != math.prod(-(-d // t) for d, t in zip(dims, tile))
            or heap_at < row_bytes * rows or heap_size < 0):
        raise Damaged(_FITS_BAD_HEADER)
    if method not in ("RICE_1", "RICE_ONE", "GZIP_1", "GZIP_2"):
        raise Damaged("The picture in this FITS file is packed in a way this app can't unpack "
                      f"({method or 'the method is not named'}). Unpack the file with funpack, one of "
                      "the free CFITSIO tools, and open the result.")
    if start + heap_at + heap_size > size:
        raise incomplete("FITS", size, start + heap_at + heap_size)
    _check_room(dims[0], dims[1], math.prod(dims[2:]) * (abs(bitpix) // 8), budget, "packed FITS")

    columns, at = {}, 0
    for i in range(1, int(cards.get("TFIELDS", 0)) + 1):
        form = re.match(r"(\d*)([PQ]?)([A-Z])", str(cards.get(f"TFORM{i}", "")).strip())
        if not form or form[3] not in _FITS_COLUMN:
            raise Damaged(_FITS_BAD_HEADER)
        columns[str(cards.get(f"TTYPE{i}", "")).strip().upper()] = (at, form[2], np.dtype(_FITS_COLUMN[form[3]]))
        at += int(form[1] or 1) * ({"P": 8, "Q": 16}.get(form[2]) or np.dtype(_FITS_COLUMN[form[3]]).itemsize)
    fh.seek(start)
    table = fh.read(row_bytes * rows)
    fh.seek(start + heap_at)
    heap = memoryview(fh.read(heap_size))
    options = {str(cards.get(f"ZNAME{i}", "")).strip().upper(): cards.get(f"ZVAL{i}") for i in range(1, 9)}
    block, bytepix = int(options.get("BLOCKSIZE", 32)), int(options.get("BYTEPIX", 4))
    quantiser = str(cards.get("ZQUANTIZ", "")).strip().upper()
    # Floats are usually stored as scaled whole numbers, each tile with its own scale and zero.
    quantised = bitpix < 0 and quantiser != "NONE" and ("ZSCALE" in columns or "ZSCALE" in cards)
    stored = np.dtype(">i4" if quantised else _FITS_DTYPES[bitpix])
    out = np.empty(dims[::-1], np.dtype(_FITS_DTYPES[bitpix]).newbyteorder("="))

    def cell(row, name):
        """A table cell: the number in a plain column, the bytes a pointer column leads to."""
        if name not in columns:
            return None
        at, pointer, kind = columns[name]
        at += row * row_bytes
        if not pointer:
            return np.frombuffer(table, kind, 1, at)[0]
        count, where = struct.unpack_from(">ii" if pointer == "P" else ">qq", table, at)
        count *= kind.itemsize
        if count < 0 or where < 0 or where + count > len(heap):
            raise ValueError("a tile lies outside the file")
        return heap[where:where + count]

    def inflate(data, size):
        """A gzipped tile, unpacked no further than the tile's own size (a few
        kilobytes of zeros can claim to be gigabytes)."""
        unpacker = zlib.decompressobj(47)
        raw = unpacker.decompress(data, size)
        if len(raw) != size or unpacker.decompress(unpacker.unconsumed_tail, 1):
            raise ValueError("a tile is not the size of its place in the picture")
        return raw

    def unpack(row):
        region, rest = [], row
        for d, t in zip(dims, tile):                     # tiles are numbered along the first axis first
            across = -(-d // t)
            region.insert(0, slice(rest % across * t, min(d, (rest % across + 1) * t)))
            rest //= across
        shape = out[tuple(region)].shape
        count = math.prod(shape)
        data = cell(row, "COMPRESSED_DATA")
        if data:
            if method.startswith("RICE"):
                values = imagecodecs.rcomp_decode(data, shape=count, dtype=f"i{bytepix}", nblock=block)
            else:
                raw = np.frombuffer(inflate(data, count * stored.itemsize), np.uint8)
                if method == "GZIP_2":                   # stored as every first byte, then every second ...
                    raw = np.ascontiguousarray(raw.reshape(stored.itemsize, count).T)
                values = raw.view(stored).ravel()
            if quantised:
                scale, zero, blank = (cards.get(name) if cell(row, name) is None else cell(row, name)
                                      for name in ("ZSCALE", "ZZERO", "ZBLANK"))
                real = values * float(1.0 if scale is None else scale) + float(zero or 0.0)
                if blank is not None:
                    real[values == blank] = np.nan
                if quantiser == "SUBTRACTIVE_DITHER_2":
                    real[values == -2147483646] = 0.0    # this method's own mark for "exactly zero"
                values = real
        else:   # a tile that would not pack: gzipped as it was, or stored plain
            data = cell(row, "GZIP_COMPRESSED_DATA")
            if data:
                values = np.frombuffer(inflate(data, count * (abs(bitpix) // 8)), _FITS_DTYPES[bitpix])
            else:
                values = np.frombuffer(cell(row, "UNCOMPRESSED_DATA"), columns["UNCOMPRESSED_DATA"][2], count)
        out[tuple(region)] = values.reshape(shape)

    try:
        with ThreadPoolExecutor(max(1, threads)) as pool:
            list(pool.map(unpack, range(rows)))
    except MemoryError:
        raise
    except Exception:
        raise Damaged("Part of the packed picture in this FITS file is damaged, so it can't be "
                      "unpacked. Get a fresh copy of the file.") from None
    return bitpix, dims, out


def _mtf(m, x):
    """Midtones transfer function: 0 -> 0, m -> 0.5, 1 -> 1."""
    return (m - 1) * x / ((2 * m - 1) * x - m)


def _black_white(sample):
    """Black and white points of a sample (finite numbers, at least one) that a
    few stray pixels can't move. White is the 99.995th percentile. Black is the
    lowest value, unless that is a stray pixel (a dead or over-corrected one can
    sit thousands of counts under the sky, and the whole sky would then pass
    for mid-grey): then it is the 0.1th percentile."""
    low = float(sample.min())
    dark, middle, bright = (float(v) for v in np.percentile(sample, (0.1, 50, 99.995)))
    if dark - low > 0.01 * (bright - dark):
        # Well below nearly every pixel: the black edge of a finished picture,
        # or a stray? A stray that matters lies hundreds of times further under
        # the median than the pixels around the median spread (linear frames
        # are that quiet); a finished picture's black is much nearer its sky.
        spread = 1.4826 * float(np.median(np.abs(sample - middle)))
        if middle - low > 100 * spread:
            low = dark
    return low, bright


def _tone(sample, lo, hi):
    """(c0, m) of the midtones curve for a sample shown over lo..hi. Data still
    linear (a dark background with a few bright stars: the median sits in the
    darkest tenth) gets the usual astronomy auto-stretch, the background placed
    at 25% grey. Anything brighter is already made for display: (0, 0.5) leaves
    its tones alone."""
    x = np.clip((sample - lo) / (hi - lo), 0, 1)
    median = float(np.median(x))
    if median >= 0.1:
        return 0.0, 0.5
    madn = 1.4826 * float(np.median(np.abs(x - median)))
    c0 = min(max(median - 2.8 * madn, 0.0), 0.999)
    return c0, _mtf(0.25, max(median - c0, 1e-6))


def _curve(lo, hi, c0, m, wide, invert=False):
    """The function taking raw values to display bytes: lo..hi onto black..white,
    then the midtones curve. `wide` is the float type that can still tell the
    raw values apart (float32 merges whole numbers above 2**24)."""
    def stretch(values):
        x = values.astype(wide)
        if invert:
            np.negative(x, out=x)
        x = ((x - lo) / (hi - lo)).astype(np.float32, copy=False)
        x = np.clip((np.nan_to_num(x) - c0) / (1 - c0), 0, 1)
        if m != 0.5:
            x = _mtf(np.float32(m), x)
        return (x * 255 + 0.5).astype(np.uint8)
    return stretch


def fits_stretch(info):
    """A function turning raw FITS values into display bytes.

    8-bit files are shown as they are. Otherwise the range is found from a
    sample of the image (see _black_white), and data that is still linear gets
    the astronomy auto-stretch (see _tone). Pixels holding the file's BLANK
    value are left out of the sample and shown black. A negative BSCALE turns
    the scale over, so bright stays bright.
    """
    data, planes, bitpix = info["data"], info["planes"], info["bitpix"]
    blank, invert = info.get("blank"), bool(info.get("invert"))
    if bitpix == 8:
        return (lambda raw: 255 - raw) if invert else (lambda raw: raw)
    h, w = info["height"], info["width"]
    step = max(1, int(math.sqrt(h * w * planes / 2_000_000)))
    sample = data[:planes, ::step, ::step]
    if blank is not None:
        sample = sample[sample != blank]
    base = np.int64(0)
    if bitpix == 64:
        # Unsigned 64-bit files hold their values near -2**63, where even float64
        # merges neighbours: take the smallest value off as whole numbers first.
        sample = np.asarray(sample, np.int64)
        base = sample.min() if sample.size else base
        sample = (sample - base).view(np.uint64)
    sample = np.asarray(sample, np.float64).ravel()
    sample = sample[np.isfinite(sample)]
    lo, hi, c0, m = 0.0, 1.0, 0.0, 0.5
    if sample.size:
        if invert:
            sample = -sample
        lo, hi = _black_white(sample)
        if hi <= lo:
            hi = lo + 1.0
        c0, m = _tone(sample, lo, hi)
    # float32 can't tell neighbours apart above 2**24 (unsigned 32-bit files sit
    # near -2**31), so anything wider than 16-bit whole numbers or 32-bit floats
    # has `lo` taken off in float64.
    curve = _curve(lo, hi, c0, m, np.float32 if bitpix in (16, -32) else np.float64, invert)

    def stretch(values):
        shown = values
        if bitpix == 64:            # whole-number offset first, as for the sample above
            shown = (np.maximum(values, base).astype(np.int64) - base).view(np.uint64)
        shown = curve(shown)
        if blank is not None:
            shown[values == blank] = 0
        return shown

    if bitpix == 16:                # only 65,536 possible values: look them up
        lut = stretch(np.arange(-32768, 32768, dtype=np.int32))
        return lambda raw: lut[raw.astype(np.int32) + 32768]
    return stretch


# The numbers that mean white in whole-number pictures of 8, 16, 32 and 64 bits.
_WHITES = (255.0, 65535.0, 2.0**32 - 1, 2.0**64 - 1)


def tiff_stretch(sample, dtype):
    """A function turning the samples of a floating-point or wide whole-number
    TIFF (anything but unsigned 8- and 16-bit) into display bytes.

    Such a file doesn't say which number is white, so that is read from a
    sample of its pixels (black and white points as in _black_white):
      - floats that all lie within 0..1 are shown with 0 as black and 1 as white;
      - otherwise white is 255, 65,535, 2**32-1 or 2**64-1 (or a signed type's
        own highest number) when the brightest pixels come within a factor of
        two of one of them (the range the numbers were plainly written for),
        and else the brightest pixels themselves;
      - black is 0, or the darkest pixels when some are negative; signed whole
        numbers that reach far below zero are using their type's whole range.
    Over that range, a picture already made for display (its median at least a
    tenth of the way up) is shown exactly as stored: no stretch, no gamma. One
    that is still linear gets the same auto-stretch as FITS (see _tone).
    """
    dtype = np.dtype(dtype)
    sample = np.asarray(sample, np.float64).ravel()
    sample = sample[np.isfinite(sample)]
    lo, hi, c0, m = 0.0, 1.0, 0.0, 0.5
    if sample.size:
        dark, bright = _black_white(sample)
        if dtype.kind == "i" and dark < np.iinfo(dtype).min / 16:
            lo, hi = float(np.iinfo(dtype).min), float(np.iinfo(dtype).max)
        elif dtype.kind == "f" and bright <= 1.0:
            lo, hi = min(dark, 0.0), 1.0
        else:
            lo = min(dark, 0.0)
            whites = sorted(_WHITES + ((float(np.iinfo(dtype).max),) if dtype.kind == "i" else ()))
            hi = next((white for white in whites if white / 2 < bright <= white), bright)
        if hi <= lo:
            hi = lo + 1.0
        c0, m = _tone(sample, lo, hi)
    # float32 keeps apart every value of the narrow types; the wide ones need float64.
    return _curve(lo, hi, c0, m, np.float32 if dtype.itemsize <= 2 or dtype == np.float32 else np.float64)


def write_fits(path, arr, cancel=None, on_progress=None):
    """8-bit RGB as a FITS cube (3 planes), rows bottom to top as FITS expects."""
    h, w = arr.shape[:2]

    def card(key, value, comment=""):
        text = f"{key:<8}= {value:<20}" if value.startswith("'") else f"{key:<8}= {value:>20}"
        if comment:
            text += f" / {comment}"
        return f"{text:<80}"[:80]

    header = "".join([card("SIMPLE", "T", "conforms to the FITS standard"), card("BITPIX", "8", "8-bit unsigned"),
                      card("NAXIS", "3"), card("NAXIS1", str(w)), card("NAXIS2", str(h)),
                      card("NAXIS3", "3", "red, green, blue"),
                      # Said outright, for the readers that otherwise have to guess which way up.
                      card("ROWORDER", "'BOTTOM-UP'", "the first row stored is the bottom one"),
                      f"{'END':<80}"])
    header += " " * (-len(header) % 2880)
    with open(path, "wb") as fh:
        fh.write(header.encode("ascii"))
        rows = max(1, (8 << 20) // max(1, w))
        for plane in range(3):
            for top in range(h, 0, -rows):
                if cancel is not None and cancel.is_set():
                    raise Cancelled()
                first = max(0, top - rows)
                fh.write(np.ascontiguousarray(arr[first:top, :, plane][::-1]).data)
                if on_progress is not None:
                    on_progress(100 * (plane + (h - first) / h) / 3)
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
PNG_ICC_MAX = 16 << 20     # no real colour profile comes near this; more is a decompression bomb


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


def png_size_impossible(path):
    """(width, height) when a PNG's header claims more pixels than the file could
    hold however well they compressed (deflate never does better than 1,032 to
    1); None for any other file. A few damaged bytes in the header can claim
    millions of rows, which would then be read, one empty row after another,
    for most of a minute."""
    with open(path, "rb") as fh:
        head = fh.read(26)
        size = os.fstat(fh.fileno()).st_size
    if len(head) < 26 or head[:8] != b"\x89PNG\r\n\x1a\n" or head[12:16] != b"IHDR":
        return None
    width, height, depth, colour = struct.unpack(">IIBB", head[16:26])
    samples = {0: 1, 2: 3, 3: 1, 4: 2, 6: 4}.get(colour, 1)
    return (width, height) if height * max(1, width * samples * depth // 8) > size * 1032 else None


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
                data = fh.read(min(size, PNG_ICC_MAX))
                try:
                    inflate = zlib.decompressobj()
                    icc = inflate.decompress(data[data.index(b"\0") + 2:], PNG_ICC_MAX)
                    if not inflate.eof:
                        icc = None       # cut short, or bigger than any real profile
                except (ValueError, zlib.error):
                    icc = None
                fh.seek(max(0, size - PNG_ICC_MAX) + 4, 1)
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
    want = rows * (1 + width * 3)
    # Never inflate more than the slab should hold (the one spare byte shows it is too long).
    raw = zlib.decompressobj(-15).decompress(data[2:] if first else data, want + 1)
    if len(raw) != want:
        raise ValueError("a slab of this PNG is not the size its header says")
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
