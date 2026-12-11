"""Image formats for Deep Field Viewer: which library reads and writes each
one, chosen by benchmark (see the README's format table).

Reading   TIFF and FITS have their own parallel loaders in imaging.py. JPEG,
          PNG, WebP, GIF and SVG go through libvips (streamed, with colour
          profiles). Everything else is decoded to an array here: sniff()
          says what a file is from its first bytes and READERS lists who
          reads that, in order: imagecodecs (JPEG XL, JPEG 2000, JPEG XR,
          AVIF, QOI, BMP, TGA, DDS, EXR, HDR ...), Pillow (ICO, PPM, SGI ...),
          small readers of this module's own (Photoshop, PFM, PAM) or
          Windows' own codecs (camera RAW and HEIC, through the Store
          extensions).

Writing   SAVE lists every output format. "vips" formats are streamed by
          libvips; "array" formats get the finished pixels as a numpy array.
          PNG is written by write_png below, which compresses on every core;
          JPEG by jpeg_parallel, likewise, when dfv_core.dll is there (see
          saver()); BMP, TGA and PPM by write_raw, a band of rows at a time. Each
          encoder's settings are in one place: the *_settings functions.
"""

import io
import math
import os
import re
import struct
import zlib
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass

# numpy's OpenBLAS commits a buffer per CPU thread (about 740 MB on 32 threads)
# when numpy is imported; nothing here does linear algebra. (Also in imaging.py,
# which is imported first; this is for when formats.py is used on its own.)
os.environ.setdefault("OPENBLAS_NUM_THREADS", "1")
import numpy as np  # noqa: E402


class Cancelled(Exception):
    pass


# Windows refuses paths of MAX_PATH (260) characters or more in a program that
# isn't marked long-path aware, or on a PC where long paths are not switched on
# (the default): every library here, libvips included, would fail on them.
# A "\\?\" prefix lifts the limit for all of them.
LONG_PATH_FROM = 200    # paths this long get the prefix: room for the ".part" and temp names put after them


def long_path(path):
    """The name to hand a library (or Windows) for a file: the absolute path,
    with the \\\\?\\ prefix (\\\\?\\UNC\\ for a network path) once it is long
    enough to need it. Never shown to the user: store.path and the names in
    messages stay as the user knows them."""
    path = os.path.abspath(os.fsdecode(path))   # (also turns / into \\: a prefixed path is taken literally)
    if os.name != "nt" or len(path) < LONG_PATH_FROM or path.startswith(("\\\\?\\", "\\\\.\\")):
        return path
    return "\\\\?\\UNC\\" + path[2:] if path.startswith("\\\\") else "\\\\?\\" + path


def short_path(path):
    """A path as the user knows it: long_path's prefix taken off again."""
    path = os.fsdecode(path)
    if path.startswith("\\\\?\\UNC\\"):
        return "\\\\" + path[8:]
    return path[4:] if path.startswith("\\\\?\\") else path


# The app's own native routines (dfv_core.dll). Everything that uses them looks
# at native.available first and has a slower road for when the DLL is missing.
# (Imported down here because native.py takes Cancelled from this module.)
import native   # noqa: E402


# ---------------------------------------------------------------------------
# What can be opened
# ---------------------------------------------------------------------------

TIFF_EXTS = (".tif", ".tiff", ".btf", ".tf8")
FITS_EXTS = (".fits", ".fit", ".fts")
VIPS_EXTS = (".jpg", ".jpeg", ".jpe", ".jfif", ".png", ".webp", ".gif", ".svg")
HEIF_EXTS = (".avif", ".heic", ".heif")
JXL_EXTS = (".jxl",)
JP2_EXTS = (".jp2", ".j2k", ".j2c", ".jpc", ".jpf", ".jpx")
CODEC_EXTS = (".jxr", ".wdp", ".hdp", ".qoi", ".bmp", ".dib", ".tga", ".dds", ".exr", ".hdr",
              ".pcx", ".jls", ".apng")
PILLOW_EXTS = (".psd", ".psb", ".ico", ".cur", ".icns", ".ppm", ".pgm", ".pbm", ".pnm", ".pfm", ".pam",
               ".sgi", ".rgb", ".bw", ".xbm", ".xpm", ".ras", ".im", ".msp", ".dcx", ".blp", ".pcd")
RAW_EXTS = (".dng", ".cr2", ".cr3", ".nef", ".nrw", ".arw", ".srf", ".sr2", ".raf", ".orf",
            ".rw2", ".pef", ".srw", ".erf", ".kdc", ".dcr", ".mrw", ".3fr", ".x3f")

# Decoded here to an array, never offered to libvips first (it would fail, be
# several times slower (AVIF), or for RAW show the small embedded thumbnail
# instead of the photo).
ARRAY_FIRST = HEIF_EXTS + JXL_EXTS + JP2_EXTS + CODEC_EXTS + PILLOW_EXTS + RAW_EXTS
READ_EXTS = TIFF_EXTS + FITS_EXTS + VIPS_EXTS + ARRAY_FIRST


class TooBig(ValueError):
    """The picture needs more memory than can be spared for it."""


class Damaged(ValueError):
    """The file can't be what its header says it is; no other reader need try."""


class Unreadable(ValueError):
    """No reader could open the file. The text is what the user is shown: the
    plain reason first, then each reader's own words.

    final: no reader elsewhere should try either (a camera RAW Windows can't
           decode would only give up the thumbnail inside it).
    """

    def __init__(self, reason, said=(), final=False):
        self.reason, self.said, self.final = reason, list(said), final
        detail = "\n\nWhat the readers said:\n" + "\n".join(f"  {line}" for line in self.said) if self.said else ""
        super().__init__(reason + detail)


INCOMPLETE = ("This file is incomplete: its end is missing, so part of the picture is blank or "
              "wrong. Get a fresh copy of the file if you can.")

# ---------------------------------------------------------------------------
# What a file is, whatever it is called
# ---------------------------------------------------------------------------

HEAD_BYTES = 4096           # enough of a file to tell what it is
TIFF_MAGIC = (b"II*\0", b"MM\0*", b"II+\0", b"MM\0+")   # classic and BigTIFF, either byte order
_SIGNATURES = (             # (offset, bytes found there, kind)
    (0, b"\x89PNG\r\n\x1a\n", "png"), (0, b"\xff\xd8\xff\xf7", "jpegls"), (0, b"\xff\xd8\xff", "jpeg"),
    (0, b"GIF87a", "gif"), (0, b"GIF89a", "gif"),
    (0, b"\xff\x0a", "jpegxl"), (0, b"\x00\x00\x00\x0cJXL \r\n\x87\n", "jpegxl"),
    (0, b"\x00\x00\x00\x0cjP  \r\n\x87\n", "jpeg2k"), (0, b"\xff\x4f\xff\x51", "jpeg2k"),
    (0, b"II\xbc", "jpegxr"), (0, b"qoif", "qoi"), (0, b"DDS ", "dds"),
    (0, b"\x76\x2f\x31\x01", "exr"), (0, b"#?RADIANCE", "rgbe"), (0, b"#?RGBE", "rgbe"),
    (0, b"8BPS", "psd"), (0, b"SIMPLE  =", "fits"),
    # Camera RAW files that are not TIFFs underneath: Fuji, Sigma, Minolta, Olympus, Panasonic.
    (0, b"FUJIFILMCCD-RAW", "raw"), (0, b"FOVb", "raw"), (0, b"\0MRM", "raw"), (0, b"IIRO", "raw"),
    (0, b"IIRS", "raw"), (0, b"MMOR", "raw"), (0, b"IIU\0", "raw"),
)
_AVIF_BRANDS = (b"avif", b"avis")
_HEVC_BRANDS = (b"heic", b"heix", b"hevc", b"hevx", b"heim", b"heis", b"hevm", b"hevs", b"mif1", b"msf1")
# What each kind is called in messages and in the status line.
_NAMES = {"png": "PNG", "apng": "APNG", "jpeg": "JPEG", "jpegls": "JPEG-LS", "gif": "GIF", "webp": "WebP",
          "tiff": "TIFF", "jpegxl": "JPEG XL", "jpeg2k": "JPEG 2000", "jpegxr": "JPEG XR", "qoi": "QOI",
          "bmp": "BMP", "dib": "BMP", "dds": "DDS", "exr": "OpenEXR", "rgbe": "Radiance HDR", "tga": "TGA",
          "pcx": "PCX", "psd": "Photoshop", "pfm": "PFM", "pam": "PAM", "pnm": "PPM", "ico": "ICO",
          "cur": "CUR", "avif": "AVIF", "heif": "HEIC", "raw": "camera RAW", "fits": "FITS", "svg": "SVG"}


def sniff(head, ext=""):
    """What kind of picture a file is, going by its first bytes (HEAD_BYTES of
    them are plenty): a key of READERS, or None when they carry no signature
    known here. The name's extension decides only where the bytes can't:
    a camera RAW is a TIFF underneath, a TGA has no signature at all."""
    kind = next((kind for at, magic, kind in _SIGNATURES if head[at:at + len(magic)] == magic), None)
    if kind == "png" and ext == ".apng":
        return "apng"
    if kind == "jpeg" and ext == ".jls":
        return "jpegls"         # a JPEG-LS file that begins with an application marker
    if kind:
        return kind
    if head[:4] in TIFF_MAGIC:
        return "raw" if ext in RAW_EXTS else "tiff"
    if head[:4] == b"RIFF" and head[8:12] == b"WEBP":
        return "webp"
    if head[4:8] == b"ftyp":    # the ISO container: AVIF, HEIC, Canon's CR3 (and video, which is none of these)
        size = min(len(head), max(16, struct.unpack_from(">I", head)[0]))
        brands = [head[8:12]] + [head[at:at + 4] for at in range(16, size - 3, 4)]
        if any(brand in _AVIF_BRANDS for brand in brands):
            return "avif"
        if any(brand in _HEVC_BRANDS for brand in brands):
            return "heif"
        return "raw" if head[8:12] == b"crx " else None
    if head[:2] == b"BM" and len(head) >= 18 and struct.unpack_from("<I", head, 14)[0] in (12, 16, 40, 52, 56, 64, 108, 124):
        return "bmp"
    if head[:2] in (b"PF", b"Pf") and head[2:3].isspace():
        return "pfm"
    if head[:2] == b"P7" and head[2:3].isspace():
        return "pam"
    if head[:1] == b"P" and head[1:2] in b"123456" and head[2:3].isspace():
        return "pnm"
    if len(head) >= 22 and head[:2] == b"\0\0" and head[2:4] in (b"\1\0", b"\2\0") and ext != ".tga":
        # An icon or cursor: a count of pictures, then a list saying where each one is.
        count, where = struct.unpack_from("<H", head, 4)[0], struct.unpack_from("<I", head, 18)[0]
        if count and where >= 6 + 16 * count:
            return "ico" if head[2] == 1 else "cur"
    if len(head) >= 128 and head[0] == 0x0A and head[1] in (0, 2, 3, 4, 5) and head[2] in (0, 1) and head[3] in (1, 2, 4, 8):
        return "pcx"
    if ext == ".hdr" and (head[:2] == b"#?" or b"FORMAT=32-bit_rle_" in head[:1024]):
        return "rgbe"           # written by a program that put its own name in the first line, or left it out
    start = head.lstrip(b"\xef\xbb\xbf \t\r\n")
    if b"<svg" in head or (ext in (".svg", ".svgz") and (start[:1] == b"<" or head[:2] == b"\x1f\x8b")):
        return "svg"
    if ext == ".tga" and len(head) >= 18 and head[1] in (0, 1) and head[2] in (1, 2, 3, 9, 10, 11) \
            and head[16] in (8, 15, 16, 24, 32) and head[12:14] != b"\0\0" and head[14:16] != b"\0\0":
        return "tga"
    return None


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
        with _pillow_open(long_path(path)) as img:
            return img.size
    except Exception:
        return None


def _check_room(width, height, native, budget, kind):
    """Raise TooBig when decoding width x height pixels would take more than `budget` bytes.

    native: bytes per pixel the decoder itself needs; 3 more hold the 8-bit RGB
    picture unless the decoder hands exactly that back (native == 3).
    """
    _check_need(width, height, native if native == 3 else native + 3, budget, kind)


def _check_need(width, height, per_pixel, budget, kind, per_row=0):
    """Raise TooBig when width x height pixels at `per_pixel` bytes each, and
    `per_row` bytes for each row, are more than `budget` bytes."""
    if budget is None:
        return
    need = width * height * per_pixel + height * per_row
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


def srgb_curve(x):
    """The sRGB display curve: linear light 0..1 to the 0..1 a screen is sent."""
    x = np.asarray(x, np.float64)
    return np.where(x <= 0.0031308, x * 12.92, 1.055 * np.maximum(x, 0.0031308) ** (1 / 2.4) - 0.055)


def upright(a, turn):
    """Pixels stored sideways or mirrored (EXIF orientation 2-8), turned the right way up."""
    if turn == 2:
        return a[:, ::-1]
    if turn == 3:
        return a[::-1, ::-1]
    if turn == 4:
        return a[::-1]
    t = a.transpose(1, 0, 2) if a.ndim == 3 else a.transpose(1, 0)
    return {5: t, 6: t[:, ::-1], 7: t[::-1, ::-1], 8: t[::-1]}.get(turn, a)


_tables = {}


def _table(key, build):
    """A lookup table, worked out the first time it is asked for."""
    if key not in _tables:
        _tables[key] = build()
    return _tables[key]


def _bytes_of(x):
    """Display values 0..1 as bytes, rounded to the nearest."""
    return np.floor(np.asarray(x, np.float64) * 255 + 0.5).astype(np.uint8)


def _half_table(linear):
    """A display byte for each of the 65,536 half-floats there are, so that a
    picture of them is converted by looking each one up. Not-a-number and
    anything below zero are black, anything above one is white."""
    with np.errstate(all="ignore"):
        values = np.arange(65536, dtype=np.uint16).view(np.float16).astype(np.float64)
        values = np.clip(np.nan_to_num(values, nan=0.0, posinf=1.0, neginf=0.0), 0, 1)
    return _bytes_of(srgb_curve(values) if linear else values)


def _to8(dtype, depth, linear):
    """How samples of one type become display bytes: (a function taking an array
    of them to uint8, or None when they are display bytes as they stand; the
    bits per sample to report).

    linear: the numbers count light itself, so they go through the sRGB curve
            (floats: the range 0..1 is shown, more is white).
    """
    kind, size = dtype.kind, dtype.itemsize
    if kind == "b":     # (any byte but zero is "true": some decoders write 255 where numpy writes 1)
        return (lambda a: np.where(a.view(np.uint8) != 0, np.uint8(255), np.uint8(0))), 1
    if kind == "f":
        if size == 2:
            table = _table(("half", linear), lambda: _half_table(linear))
            return (lambda a: table[a.view(np.uint16)]), 16
        if not linear:      # fmax and fmin, unlike clip, turn not-a-number into the limit
            return (lambda a: (np.fmin(np.fmax(a, 0), 1) * 255 + 0.5).astype(np.uint8)), size * 8
        # 65,536 steps from black to white: each is under a tenth of a display level, even in the shadows.
        table = _table("unit", lambda: _bytes_of(srgb_curve(np.arange(65536) / 65535.0)))
        return (lambda a: table[(np.fmin(np.fmax(a, 0), 1) * 65535 + 0.5).astype(np.uint16)]), size * 8
    full = size * 8
    if kind == "u" and size <= 2:
        # Only a depth this type was needed for counts (9 to 15 bits in 16, 1 to 7 in 8);
        # any other number says nothing, and the type's full range is used.
        bits = depth if depth and full - 8 < depth < full else full
        most = (1 << bits) - 1
        if linear:
            table = _table(("linear", full, bits), lambda: _bytes_of(srgb_curve(
                np.minimum(np.arange(1 << full), most) / most)))
            return (lambda a: table[a]), bits
        if bits == 8:
            return None, 8
        if bits < 8:        # 1 to 7 bits: spread over the full range
            table = _table(("low", full, bits), lambda: (
                np.minimum(np.arange(1 << full), most) * 255 // most).astype(np.uint8))
            return (lambda a: table[a]), bits
        if bits == 16:
            return (lambda a: (a >> 8).astype(np.uint8)), 16
        # 9 to 15 bits; a stray value above the range the file declares is white, not wrapped round
        return (lambda a: np.minimum(a >> (bits - 8), 255).astype(np.uint8)), bits
    if kind == "u" and depth and depth < full:         # e.g. 22 bits in a 32-bit number
        if depth > 8:
            return (lambda a: np.minimum(a >> (depth - 8), 255).astype(np.uint8)), depth
        most = (1 << depth) - 1
        return (lambda a: (np.minimum(a, most) * 255 // most).astype(np.uint8)), depth
    info = np.iinfo(dtype)      # signed, or using the whole of a wide type: the type's range is black to white
    return (lambda a: ((a.astype(np.float64) - info.min) * (255.0 / (info.max - info.min))).astype(np.uint8)), full


def _in_bands(height, row_bytes, threads, work):
    """Run work(y0, y1) over a picture's rows about a megabyte at a time, on
    `threads` threads when the picture is big enough to be worth it. numpy
    lets go of the interpreter lock inside each band, and a band's workings
    stay in the processor's cache instead of being whole-picture copies."""
    rows = max(1, min(height, (1 << 20) // max(1, row_bytes)))
    starts = range(0, height, rows)
    if threads > 1 and len(starts) > 3:
        with ThreadPoolExecutor(min(threads, len(starts))) as pool:
            list(pool.map(lambda y: work(y, min(height, y + rows)), starts))
    else:
        for y in starts:
            work(y, min(height, y + rows))


def to_rgb8(arr, depth=None, premultiplied=False, linear=None, threads=1):
    """A decoded picture as contiguous (h, w, 3) uint8. Returns (pixels, bits
    per sample of the source).

    arr     (rows, columns) or (rows, columns, 1 to 4 channels). One channel is
            grey, three are red, green and blue; a second or fourth is
            transparency, laid on PAGE. (What a fourth channel really is has
            to be settled by whoever read the file: here it is always alpha.)
    depth   how many bits of each whole-number sample the file really uses,
            when that is fewer than the array's type holds (12-bit JPEG 2000
            arrives in uint16 as 0..4095, a 4-bit TIFF in uint8 as 0..15)
    premultiplied  the colour is already multiplied by the alpha beside it
            (TIFF's "associated" alpha), so only the page behind is still to add
    linear  the numbers count light (EXR, Radiance HDR, linear JPEG XL) and are
            shown through the sRGB curve; None: floats do, whole numbers don't
    threads how many threads may share the work on a big picture
    """
    arr = np.asarray(arr)
    if arr.ndim == 2:
        arr = arr[:, :, None]
    if arr.ndim != 3 or not 1 <= arr.shape[2] <= 4:
        raise ValueError(f"pixels of shape {arr.shape} are not rows x columns x (1 to 4 channels)")
    height, width, channels = arr.shape
    if linear is None:
        linear = arr.dtype.kind == "f"
    colour, bits = _to8(arr.dtype, depth, bool(linear))
    if colour is None and channels == 3:
        return np.ascontiguousarray(arr), bits      # 8-bit RGB already: no copy
    alpha = channels in (2, 4)
    cover = _to8(arr.dtype, depth, False)[0] if alpha else None   # transparency is never on a curve
    page = np.array(PAGE, np.uint16)
    out = np.empty((height, width, 3), np.uint8)
    # Premultiplied floats that count light (OpenEXR): the page is added in light,
    # before the curve, as light from the page would pass through the pixel. Not
    # held to the alpha: a glow (colour with no coverage) is legal there.
    in_light = alpha and premultiplied and linear and arr.dtype.kind == "f"
    if in_light:
        light = _to8(np.dtype(np.float32), None, True)[0]
        page_light = np.array([(c / 255) / 12.92 if c / 255 <= 0.04045 else ((c / 255 + 0.055) / 1.055) ** 2.4
                               for c in PAGE], np.float32)     # (one grey channel spreads over three with it)

    def band(y0, y1):
        rows = arr[y0:y1]
        if not alpha:
            out[y0:y1] = rows if colour is None else colour(rows)      # (one grey channel spreads over three)
            return
        if in_light:
            a = np.clip(np.nan_to_num(rows[:, :, -1:].astype(np.float32)), 0, 1)
            ink = np.nan_to_num(rows[:, :, :-1].astype(np.float32)) + (1 - a) * page_light
            out[y0:y1] = light(ink)
            return
        ink, a = rows[:, :, :-1], rows[:, :, -1:]
        ink = ink if colour is None else colour(ink)
        a = a if cover is None else cover(a)
        if a.size and a.min() < 255:    # (fully opaque is the usual case, and needs nothing)
            a = a.astype(np.uint16)
            # Colour brighter than its alpha isn't premultiplied at all; held to it, the sum fits 16 bits.
            ink = np.minimum(ink, a) * np.uint16(255) if premultiplied else ink * a
            ink = (ink + page * (255 - a) + 127) // 255
        out[y0:y1] = ink

    _in_bands(height, width * channels * arr.dtype.itemsize, threads, band)
    return out, bits


def _inks_to_rgb8(arr, depth, inverted, threads):
    """Cyan, magenta, yellow and black as 8-bit RGB, the plain way (no profile):
    each colour is the paper left bare by its own ink and by the black.
    depth: 8 or 16 bits a sample. inverted: the file stores paper, not ink
    (Photoshop's way: 255 is no ink at all)."""
    most = (1 << depth) - 1
    wide = np.uint16 if depth <= 8 else np.uint32
    out = np.empty(arr.shape[:2] + (3,), np.uint8)

    def band(y0, y1):
        paper = arr[y0:y1, :, :4].astype(wide)
        if not inverted:
            paper = most - paper
        rgb = (paper[:, :, :3] * paper[:, :, 3:] + most // 2) // most
        out[y0:y1] = rgb if depth <= 8 else rgb >> (depth - 8)

    _in_bands(arr.shape[0], arr.shape[1] * 4 * arr.dtype.itemsize, threads, band)
    return out


class Declined(Exception):
    """Raised by a reader for a file that is not its to read: nothing to tell the user."""


@dataclass
class Decoded:
    """What a reader hands back: `pixels` as (rows, columns) or (rows, columns,
    1 to 4 channels) in whatever number type the file holds. A second or
    fourth channel is transparency: the reader has asked the file's own
    header what its channels are, and has dropped any that are something else."""
    pixels: np.ndarray
    kind: str = ""              # what the file is, for the status line ("JPEG XL")
    icc: bytes = None           # the colour profile that describes the pixels, when they aren't plain sRGB
    depth: int = None           # bits of each whole-number sample really in use (see to_rgb8)
    premultiplied: bool = False
    linear: bool = None         # the numbers count light (None: floats do, whole numbers don't)
    warning: str = None         # something the user should know about the file, in plain words
    bits: int = None            # bits per sample of the file, when the pixels here no longer show it
    via: str = None             # who really decoded it, when that is not the reader's usual library


def _slurp(path, budget=None, kind="picture"):
    """The whole file, for the decoders that take one from memory; refused when
    a big file is, on its own, more than the memory that can be spared. (Of a
    small one the header, read next, says how much the picture needs.)"""
    with open(path, "rb") as fh:
        size = os.fstat(fh.fileno()).st_size
        if budget is not None and size > max(budget, 1 << 28):
            raise TooBig(f"This {kind} file is {size / 1024**3:.1f} GB, which is more memory than can be spared "
                         "to open it, and this format can't be read piece by piece. Close other programs to "
                         "free memory, or convert the picture to TIFF and open that.")
        return fh.read()


def _channels(arr, pick):
    """arr[:, :, pick], as a view (no copy of a big picture) when the channels picked are evenly spaced."""
    if len(pick) == 1:
        return arr[:, :, pick[0]:pick[0] + 1]
    step = pick[1] - pick[0]
    if step and all(b - a == step for a, b in zip(pick, pick[1:])):
        stop = pick[-1] + step
        return arr[:, :, pick[0]:(stop if stop >= 0 else None):step]
    return arr[:, :, pick]


# Codecs whose header counts the frames of an animation in the picture's shape.
_FRAMES_IN_SHAPE = ("jpegxl", "avif", "pcx")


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
    if name in _FRAMES_IN_SHAPE and (head.get("frames") or 1) > 1:
        shape = shape[1:]            # an animation: only its first frame is decoded
    if head.get("planar") and len(shape) == 3:
        shape = shape[1:] + shape[:1]
    if len(shape) >= 2:
        channels = shape[2] if len(shape) > 2 else 1
        native = channels * np.dtype(head.get("dtype") or np.uint8).itemsize
        if name == "jpeg2k":
            native += channels * 4   # OpenJPEG decodes into 32-bit numbers before handing over
        _check_room(shape[1], shape[0], native, budget, kind)
    return head


def _codec_plain(codecs, name, data, head, threads):
    return Decoded(getattr(codecs, name + "_decode")(data))


def _codec_first(codecs, name, data, head, threads):
    """APNG: the first frame only, never a (frames, rows, columns) stack."""
    return Decoded(getattr(codecs, name + "_decode")(data, index=0))


def _codec_jxl(codecs, name, data, head, threads):
    jxl = codecs.JPEGXL
    grey = head.get("colorspace") == jxl.COLOR_SPACE.GRAY
    transfer = head.get("transfer")
    plain = transfer == jxl.TRANSFER_FUNCTION.SRGB and (grey or (
        head.get("primaries") == jxl.PRIMARIES.SRGB and head.get("whitepoint") == jxl.WHITE_POINT.D65))
    arr = None
    if head.get("xyb") and not plain:
        # A lossy file keeps its pixels in the format's own colour space, and
        # libjxl hands them back in any other: ask for sRGB, whatever the file
        # was made from (Display P3, linear light, HDR video curves ...).
        wanted = {"transfer": jxl.TRANSFER_FUNCTION.SRGB}
        if not grey:
            wanted.update(primaries=jxl.PRIMARIES.SRGB, whitepoint=jxl.WHITE_POINT.D65)
        try:
            arr = codecs.jpegxl_decode(data, index=0, numthreads=threads, **wanted)
            plain = True
        except Exception:
            arr = None              # this libjxl won't: take the pixels as the file describes them
    if arr is None:                 # index=0: the first frame only, never a (frames, h, w) stack
        arr = codecs.jpegxl_decode(data, index=0, numthreads=threads)
    if head.get("planar") and arr.ndim == 3:
        arr = arr[0]                # grey, then extra channels that are not transparency, as planes
    icc, linear = None, False
    if not plain:
        if transfer == jxl.TRANSFER_FUNCTION.LINEAR:
            linear = True           # shown through the display curve (its primaries taken for sRGB's)
        else:                       # lossless, in another space: the profile travels with the pixels
            icc = bytes(head.get("iccprofile") or b"")
            icc = icc if icc[16:20] == (b"GRAY" if grey else b"RGB ") else None
    return Decoded(arr, icc=icc, depth=head.get("bitspersample"), linear=linear)


def _jp2_alpha(data):
    """Which channel of a JP2 file is transparency, by its channel-definition
    box: (index, premultiplied?), with index -1 when it defines none. None for
    a bare codestream, which has no such box."""
    if data[4:8] != b"jP  ":
        return None
    at, end, inside = 0, len(data), False
    while at + 8 <= end:
        size, tag = struct.unpack_from(">I4s", data, at)
        body = at + 8
        if size == 1 and at + 16 <= end:
            (size,), body = struct.unpack_from(">Q", data, at + 8), at + 16
        elif size == 0:
            size = end - at
        if size < body - at or tag == b"jp2c":
            break
        if tag == b"jp2h" and not inside:
            at, end, inside = body, min(end, at + size), True       # look inside the header box
            continue
        if tag == b"cdef" and inside and body + 2 <= end:
            (count,) = struct.unpack_from(">H", data, body)
            for i in range(min(count, (end - body - 2) // 6)):
                channel, what, whole = struct.unpack_from(">HHH", data, body + 2 + 6 * i)
                if what in (1, 2) and whole == 0:       # opacity of the whole picture (2: premultiplied)
                    return channel, what == 2
            break
        at += size
    return -1, False


def _codec_jp2(codecs, name, data, head, threads):
    arr = codecs.jpeg2k_decode(data, numthreads=threads)     # (this decoder applies an embedded profile itself)
    depth, premultiplied = head.get("bitspersample"), False
    if arr.ndim == 3:
        count, space = arr.shape[2], head.get("colorspace")
        if space == codecs.JPEG2K.CLRSPC.CMYK and count >= 4 and arr.dtype in (np.uint8, np.uint16):
            depth = depth or arr.dtype.itemsize * 8
            return Decoded(_inks_to_rgb8(arr, depth, False, threads), bits=depth)
        colours = 1 if space == codecs.JPEG2K.CLRSPC.GRAY or count < 3 else 3
        where = _jp2_alpha(data)
        if where is None:
            # A bare codestream can't say what a channel past the colours is. Writers
            # that add one mean transparency; a plane of nothing but zeros is not that.
            alpha = colours if count == colours + 1 and arr[:, :, colours].any() else None
        else:
            alpha, premultiplied = where
            alpha = alpha if colours <= alpha < count else None
        arr = _channels(arr, list(range(colours)) + ([] if alpha is None else [alpha]))
    return Decoded(arr, depth=depth, premultiplied=premultiplied and arr.ndim == 3 and arr.shape[2] in (2, 4))


def _jxr_cut_short(data):
    """Whether a JPEG XR file ends before the picture data its own directory lists."""
    try:
        (at,) = struct.unpack_from("<I", data, 4)
        (count,) = struct.unpack_from("<H", data, at)
        tags = {}
        for i in range(count):
            tag, _, _, value = struct.unpack_from("<HHII", data, at + 2 + 12 * i)
            tags[tag] = value
    except struct.error:
        return True
    # 0xBCC0 and 0xBCC1: where the picture starts and how long it is; 0xBCC2: where its alpha plane starts.
    return tags.get(0xBCC0, 0) + tags.get(0xBCC1, 0) > len(data) or tags.get(0xBCC2, 0) >= len(data)


def _codec_jxr(codecs, name, data, head, threads):
    layout = getattr(head.get("pixelformat"), "name", "")
    cut = _jxr_cut_short(data)
    arr = via = None
    if layout == "Format24bppRGB" and not cut:
        # Windows' own JPEG XR codec gives the very same 8-bit RGB pixels as jxrlib, about a fifth sooner.
        try:
            arr, via = codecs.wic_decode(data), "Windows codecs"
            if arr.dtype != np.uint8 or arr.shape != tuple(head.get("shape") or ()):
                arr = via = None
        except Exception:
            arr = via = None
    if arr is None:
        arr = codecs.jpegxr_decode(data)
    warning = INCOMPLETE if cut else None
    if arr.ndim == 3:
        count = arr.shape[2]
        if head.get("photometric") == codecs.JPEGXR.PI.CMYK and count >= 4 and arr.dtype in (np.uint8, np.uint16):
            depth = arr.dtype.itemsize * 8
            return Decoded(_inks_to_rgb8(arr, depth, False, threads), bits=depth, warning=warning)
        colours = 3 if count >= 3 else 1
        arr = _channels(arr, list(range(colours)) + ([count - 1] if head.get("hasalpha") and count > colours else []))
    return Decoded(arr, premultiplied="PRGBA" in layout, warning=warning, via=via)


def _codec_tga(codecs, name, data, head, threads):
    arr = codecs.tga_decode(data)
    if arr.ndim == 3 and arr.shape[2] in (2, 4) and (not head.get("alpha_bits") or not arr[:, :, -1].any()):
        # The header says those bits are unused: they are not transparency. Nor
        # are they when every one is clear, which many writers leave them while the
        # header claims them (one bit in a 16-bit file, eight in a 32-bit one): a
        # wholly transparent picture is never what was meant.
        arr = arr[:, :, :-1]
    return Decoded(arr)


def _codec_exr(codecs, name, data, head, threads):
    arr = codecs.exr_decode(data)
    names = [str(n) for n in head.get("channels") or ()]
    if arr.ndim == 3 and len(names) == arr.shape[2] and sorted(names) not in (["B", "G", "R"], ["A", "B", "G", "R"]):
        # Channels come in the file's (alphabetical) order under any names:
        # "diffuse.R", "ViewLayer.Combined.B", depth as "Z". The decoder only
        # puts plain R, G, B(, A) in order. Take red, green and blue (and A)
        # of the first layer that has all three, else a luminance Y, and leave
        # depth, object numbers and the rest alone.
        layers = {}
        for i, full in enumerate(names):
            layer, _, base = full.rpartition(".")
            layers.setdefault(layer, {})[base.upper()] = i
        pick = [0]                  # neither colour nor luminance (depth alone, say): the first channel, in grey
        for wanted in (("R", "G", "B"), ("Y",)):
            layer = next((found for found in layers.values() if all(c in found for c in wanted)), None)
            if layer is not None:
                pick = [layer[c] for c in wanted] + ([layer["A"]] if "A" in layer else [])
                break
        arr = _channels(arr, pick)
    elif arr.ndim == 3 and arr.shape[2] > 4:
        arr = arr[:, :, :3]
    # OpenEXR's colour is premultiplied by its alpha ("associated"), always.
    return Decoded(arr, premultiplied=arr.ndim == 3 and arr.shape[2] in (2, 4))


def _codec_rgbe(codecs, name, data, head, threads):
    arr = codecs.rgbe_decode(data)
    # The file's resolution line says which way its rows run ("-Y h +X w" is top
    # to bottom, left to right); the decoder hands them over as stored.
    turn = int(head.get("orientation") or 0)
    if turn & 4:                    # stored column by column
        arr = arr.transpose(1, 0, 2)
    if turn & 2:                    # bottom row first
        arr = arr[::-1]
    if turn & 1:                    # right-hand column first
        arr = arr[:, ::-1]
    return Decoded(arr)


def _codec_qoi(codecs, name, data, head, threads):
    arr = codecs.qoi_decode(data)
    # Every QOI file ends with seven zero bytes and a one.
    whole = data.rfind(b"\0\0\0\0\0\0\0\1", max(0, len(data) - 4096)) >= 0
    return Decoded(arr, warning=None if whole else INCOMPLETE)


def _codec_dds(codecs, name, data, head, threads):
    arr = codecs.dds_decode(data)
    while arr.ndim > 3:             # smaller copies, the faces of a cube, layers: the first
        arr = arr[0]
    return Decoded(arr)


def _codec_pcx(codecs, name, data, head, threads):
    if not head.get("dcx") and len(data) >= 128:
        # PCX packs runs of up to 63 equal bytes into two, and no tighter: a
        # file smaller than that for its size holds no picture at all, and
        # the decoder would hand back a black one.
        left, top, right, bottom = struct.unpack_from("<HHHH", data, 4)
        planes, per_line = data[65], struct.unpack_from("<H", data, 66)[0]
        if len(data) < 128 + -(-(bottom - top + 1) * planes * per_line // 63) * 2:
            raise Damaged(f"This PCX file is incomplete: it is far too small to hold the {right - left + 1:,} x "
                          f"{bottom - top + 1:,} px picture its header describes, so it was cut short while "
                          "being saved, copied or downloaded. Get a fresh copy of the file.")
    return Decoded(codecs.pcx_decode(data, index=0))


def _codec_jls(codecs, name, data, head, threads):
    arr = codecs.jpegls_decode(data)
    if arr.ndim == 3 and arr.shape[2] in (2, 4):
        arr = arr[:, :, :-1]        # JPEG-LS has no way to say a channel is transparency: it is not taken for it
    return Decoded(arr, depth=head.get("bitspersample"))


def _codec_jpeg(codecs, name, data, head, threads):
    """A JPEG with 12 bits a sample, which libvips and Pillow turn down. Any
    other is left to them: they say when a file is damaged, and this decoder
    fills what is missing with grey and says nothing."""
    depth, at = None, 2
    while at + 9 < len(data) and data[at] == 0xFF:     # find the frame header: it gives the bits per sample
        if 0xC0 <= data[at + 1] <= 0xCF and data[at + 1] not in (0xC4, 0xC8, 0xCC):
            depth = data[at + 4]
            break
        at += 2 + int.from_bytes(data[at + 2:at + 4], "big")
    if depth is None or depth <= 8:
        raise Declined()
    arr = codecs.jpeg_decode(data)
    if arr.ndim == 3 and arr.shape[2] not in (1, 3):
        raise ValueError("only grey and RGB JPEGs of this depth are read")
    # The picture's data ends with an end-of-image mark, which can't occur inside it
    # (only before it, in an embedded preview): none after the frame header, and
    # the file was cut short. The decoder itself would not say.
    return Decoded(arr, depth=depth, warning=None if data.find(b"\xff\xd9", at) >= 0 else INCOMPLETE)


_CODEC_READERS = {"jpeg": _codec_jpeg, "jpegxl": _codec_jxl, "jpeg2k": _codec_jp2, "jpegxr": _codec_jxr,
                  "tga": _codec_tga, "exr": _codec_exr, "rgbe": _codec_rgbe, "qoi": _codec_qoi, "dds": _codec_dds,
                  "pcx": _codec_pcx, "apng": _codec_first, "jpegls": _codec_jls}


def _read_codec(name, path, ext, threads, budget):
    """Decode with one of imagecodecs' codecs. These take the whole file in
    memory, so sniff() must have named the format before one is asked."""
    import imagecodecs
    if name == "tga":
        # A TGA has no signature, only a plausible header. Before reading all of
        # a file on the strength of that: it can't be much bigger than its pixels.
        with open(path, "rb") as fh:
            start = fh.read(18)
            size = os.fstat(fh.fileno()).st_size
        if len(start) < 18:
            raise ValueError("the file is too short to be a TGA picture")
        width, height = struct.unpack_from("<HH", start, 12)
        if size > 2 * width * height * ((start[16] + 7) // 8) + (1 << 20):
            raise ValueError("the file is far bigger than a TGA picture of the size its header gives")
    kind = _NAMES.get(name, name.upper())
    data = _slurp(path, budget, kind)
    head = _codec_header(imagecodecs, name, data, budget, kind)
    got = _CODEC_READERS.get(name, _codec_plain)(imagecodecs, name, data, head, threads)
    got.kind = got.kind or kind
    return got


def _read_avif(path, ext, threads, budget):
    """AVIF by libavif and dav1d on every core: several times sooner than
    libvips' reader, which decodes on one thread."""
    import imagecodecs
    data = _slurp(path, budget, "AVIF")
    head = _codec_header(imagecodecs, "avif", data, budget, "AVIF")
    # This decoder doesn't apply the turns and mirrorings an AVIF can ask for
    # (its irot and imir boxes). Pillow reads them, from the header alone, as
    # an EXIF orientation; when it can't, another reader has to take the file.
    with _pillow_open(path) as img:
        turn = img.getexif().get(0x0112, 1)
        icc = img.info.get("icc_profile")
    arr = imagecodecs.avif_decode(data, index=0, numthreads=threads)
    if isinstance(turn, int) and 2 <= turn <= 8:
        arr = upright(arr, turn)
    icc = head.get("iccprofile") or icc
    return Decoded(arr, "AVIF", icc=bytes(icc) if icc else None, depth=head.get("bitspersample"))


# The colour modes of a Photoshop file read here: (what to call it, colour channels).
_PSD_MODES = {1: ("grey", 1), 8: ("duotone", 1), 3: ("RGB", 3), 4: ("CMYK", 4), 9: ("Lab", 3)}


def _psd_profile(resources):
    """The colour profile among a Photoshop file's "image resources" (it is number 1039), or None."""
    at = 0
    while at + 12 <= len(resources) and resources[at:at + 4] == b"8BIM":
        (number,) = struct.unpack_from(">H", resources, at + 4)
        at += 6 + (resources[at + 6] + 2) // 2 * 2      # the resource's name, padded to an even length
        if at + 4 > len(resources):
            break
        (size,) = struct.unpack_from(">I", resources, at)
        at += 4
        if number == 1039:
            return bytes(resources[at:at + size]) or None
        at += size + (size & 1)
    return None


def _read_psd(path, ext, threads, budget):
    """The finished ("merged") picture of a Photoshop file, PSD or PSB, read
    straight from the file: 8, 16 or 32 bits a channel, in grey, duotone, RGB,
    CMYK or Lab (shown as its lightness, in grey). Pillow reads only 8 bits;
    indexed, bitmap and multichannel files are left to it.
    """
    import imagecodecs
    with open(path, "rb") as fh:
        size = os.fstat(fh.fileno()).st_size
        head = fh.read(26)
        if len(head) < 26 or head[:4] != b"8BPS":
            raise ValueError("not a Photoshop file")
        version, channels, height, width, depth, mode = struct.unpack(">H6xHIIHH", head[4:])
        if version not in (1, 2) or mode not in _PSD_MODES or depth not in (8, 16, 32) or (mode == 4 and depth == 32):
            raise ValueError(f"version {version}, colour mode {mode} at {depth} bits is not read here")
        label, used = _PSD_MODES[mode]
        wide = 4 if version == 1 else 8             # a PSB counts in 64 bits where a PSD has 32

        def length(count_bytes=4):
            raw = fh.read(count_bytes)
            if len(raw) < count_bytes:
                raise incomplete("Photoshop", size, fh.tell() + count_bytes)
            number = int.from_bytes(raw, "big")
            if fh.tell() + number > size:
                raise incomplete("Photoshop", size, fh.tell() + number)
            return number

        fh.seek(length(), 1)                        # colour mode data (a palette, duotone curves)
        resources = fh.read(length())
        layers = length(wide)
        after = fh.tell() + layers
        # A negative layer count says the first channel past the colours is the
        # merged picture's transparency. Otherwise such channels are saved
        # selections and spot colours, which are no part of the picture.
        transparent = False
        if layers >= wide + 2:
            fh.seek(wide, 1)
            transparent = int.from_bytes(fh.read(2), "big", signed=True) < 0
        fh.seek(after)
        compression = int.from_bytes(fh.read(2), "big")
        if compression not in (0, 1) or channels < used:
            raise ValueError(f"compression {compression} with {channels} channels is not read here")
        keep = used + (1 if transparent and mode in (1, 3) and channels > used else 0)
        _check_room(width, height, keep * depth // 8, budget, "Photoshop")
        dtype = np.dtype({8: "u1", 16: ">u2", 32: ">f4"}[depth])
        plane = height * width * dtype.itemsize
        if compression == 0:
            if fh.tell() + keep * plane > size:
                raise incomplete("Photoshop", size, fh.tell() + keep * plane)
            planes = np.fromfile(fh, dtype, keep * height * width).reshape(keep, height, width)
        else:
            # Each row is PackBits-packed and the file lists how long each came out.
            counts = np.frombuffer(fh.read(channels * height * wide // 2), ">u2" if version == 1 else ">u4")
            if counts.size < channels * height:
                raise incomplete("Photoshop", size, fh.tell() + channels * height * wide // 2)
            packed = counts.reshape(channels, height).sum(1, dtype=np.int64)[:keep]
            if fh.tell() + int(packed.sum()) > size:
                raise incomplete("Photoshop", size, fh.tell() + int(packed.sum()))
            blobs = [fh.read(int(count)) for count in packed]
            planes = np.empty((keep, height, width), dtype)

            def unpack(i):
                # Rows simply follow one another, so a whole plane unpacks in one go (in C, off the interpreter lock).
                raw = imagecodecs.packbits_decode(blobs[i], out=plane)
                if len(raw) != plane:
                    raise Damaged("Part of this Photoshop file is damaged: its packed rows don't add up to the "
                                  "picture its header describes. Get a fresh copy of the file.")
                planes[i] = np.frombuffer(raw, dtype).reshape(height, width)
                blobs[i] = None

            with ThreadPoolExecutor(max(1, min(threads, keep))) as pool:
                list(pool.map(unpack, range(keep)))
    if dtype.itemsize > 1:                          # stored high byte first: turned round in place
        planes = planes.byteswap(inplace=True).view(dtype.newbyteorder("<"))
    kind = f"Photoshop ({label})" if mode != 3 else "Photoshop"
    if mode == 4:   # stored as paper showing, not ink laid down: 255 is no ink
        return Decoded(_inks_to_rgb8(np.moveaxis(planes, 0, 2), depth, True, threads), kind, bits=depth)
    if mode == 9:
        planes = planes[:1]
    if keep > used and depth in (8, 16) and PAGE == (255, 255, 255):
        # Photoshop stores a transparent merged picture already laid on white
        # (colour x alpha + white x (1 - alpha)), as ImageMagick and psd-tools
        # know. On this app's white page that is the picture to show, so the
        # alpha only has to clear what lies under none of it: a writer that
        # stores colour as it is (straight alpha) can leave anything there.
        # max(stored, white x (1 - alpha)) does both: Photoshop's values are
        # never below it, and colour under alpha 0 becomes white. (32-bit
        # files are left as they are: which light the matte is in is unknown.)
        top = (1 << depth) - 1
        planes = np.maximum(planes[:used], (top - planes[used])[None])
    icc = _psd_profile(resources) if mode == 3 else None
    return Decoded(np.moveaxis(planes, 0, 2), kind, icc=icc)


def _read_pfm(path, ext, threads, budget):
    """A PFM: three words of text (PF for colour or Pf for grey, the size, a
    scale whose sign gives the byte order), then rows of 32-bit floats, the
    bottom row first. Shown like the other float formats: 0..1 is black to
    white, in linear light."""
    with open(path, "rb") as fh:
        size = os.fstat(fh.fileno()).st_size
        start = re.match(rb"(P[Ff])\s+(\d+)\s+(\d+)\s+([-+]?[0-9.]+(?:[eE][-+]?\d+)?)\s", fh.read(512))
        if not start:
            raise ValueError("not a PFM file")
        width, height, channels = int(start[2]), int(start[3]), 3 if start[1] == b"PF" else 1
        if width < 1 or height < 1:
            raise ValueError("the picture has no pixels")
        _check_room(width, height, channels * 4, budget, "PFM")
        need = start.end() + width * height * channels * 4
        if need > size:
            raise incomplete("PFM", size, need)
        fh.seek(start.end())
        data = np.fromfile(fh, "<f4" if float(start[4]) < 0 else ">f4", width * height * channels)
    if data.dtype.byteorder == ">":
        data = data.byteswap(inplace=True).view("<f4")
    data = data.reshape(height, width, channels)[::-1]
    return Decoded(data if channels == 3 else data[:, :, 0], "PFM")


def _read_pam(path, ext, threads, budget):
    """A PAM (Netpbm's P7): a header of named values ending in ENDHDR, then the
    samples. TUPLTYPE says what the channels are; one that ends in _ALPHA has
    transparency last."""
    with open(path, "rb") as fh:
        size = os.fstat(fh.fileno()).st_size
        head = fh.read(HEAD_BYTES)
        end = head.find(b"ENDHDR")
        start = head.find(b"\n", end) + 1
        if head[:2] != b"P7" or end < 0 or not start:
            raise ValueError("not a PAM file")
        fields = {}
        for line in head[:end].splitlines()[1:]:
            words = line.split(None, 1)
            if len(words) == 2 and not line.startswith(b"#"):
                fields[words[0].upper()] = fields.get(words[0].upper(), b"") + words[1].strip().upper()
        try:
            width, height, count, most = (int(fields[key]) for key in (b"WIDTH", b"HEIGHT", b"DEPTH", b"MAXVAL"))
        except (KeyError, ValueError):
            raise ValueError("the PAM header lacks a size") from None
        if width < 1 or height < 1 or not 1 <= count <= 64 or not 1 <= most <= 65535:
            raise ValueError("the PAM header makes no sense")
        dtype = np.dtype(">u2" if most > 255 else "u1")
        _check_room(width, height, count * dtype.itemsize, budget, "PAM")
        need = start + width * height * count * dtype.itemsize
        if need > size:
            raise incomplete("PAM", size, need)
        fh.seek(start)
        data = np.fromfile(fh, dtype, width * height * count).reshape(height, width, count)
    if dtype.itemsize > 1:
        data = data.byteswap(inplace=True).view("<u2")
    what = fields.get(b"TUPLTYPE", b"")
    colours = 3 if what.startswith(b"RGB") or (not what and count >= 3) else 1
    alpha = what.endswith(b"_ALPHA") and count > colours
    if count < colours:
        raise ValueError("the PAM file has fewer channels than its TUPLTYPE names")
    data = data[:, :, :colours + alpha]
    depth = most.bit_length()
    if most != (1 << depth) - 1:    # an odd top value (1000, say): spread to the type's full range
        full = 65535 if most > 255 else 255
        data, depth = (np.minimum(data, most).astype(np.uint32) * full // most).astype(data.dtype), None
    return Decoded(data, "PAM", depth=depth)


ICON_MAX_SIDE = 4096    # px: no real icon comes near it (Windows' largest is 256, macOS' 1024)


def _stream_size(blob):
    """(width, height) a PNG, JPEG 2000 or BMP-style picture inside an icon says
    it is, from its own header, or None when that can't be told."""
    if blob[:8] == b"\x89PNG\r\n\x1a\n" and len(blob) >= 24:
        return struct.unpack_from(">II", blob, 16)
    if blob[:4] == b"\xff\x4f\xff\x51" and len(blob) >= 24:     # a JPEG 2000 codestream: its SIZ marker
        width, height, left, top = struct.unpack_from(">IIII", blob, 8)
        return max(0, width - left), max(0, height - top)
    if blob[4:8] == b"jP  ":                                    # a JP2 file: its image header box
        at = blob.find(b"ihdr", 0, 4096)
        if at >= 0 and len(blob) >= at + 12:
            height, width = struct.unpack_from(">II", blob, at + 4)
            return width, height
        return None
    if len(blob) >= 12:
        (header,) = struct.unpack_from("<I", blob)
        if header == 12:                                         # an OS/2 bitmap header
            width, height = struct.unpack_from("<HH", blob, 4)
            return width, height // 2
        if 40 <= header <= 124 and len(blob) >= 12:
            width, height = struct.unpack_from("<ii", blob, 4)
            return abs(width), abs(height) // 2                  # (the height counts the mask below the colours)
    return None


def _icon_pictures(data):
    """The sizes of the pictures an icon file (ICO, CUR or Apple's ICNS) holds,
    as each one's own header gives them. The list an icon starts with says at
    most 256 px, and Pillow goes by it; the picture really decoded can claim
    any size at all (a 190 kB file can hold a 40,000 x 40,000 px PNG)."""
    sizes = []
    if data[:4] == b"icns":
        at, end = 8, min(len(data), struct.unpack_from(">I", data, 4)[0] if len(data) >= 8 else 0)
        while at + 8 <= end and len(sizes) < 1000:
            (length,) = struct.unpack_from(">I", data, at + 4)
            if length < 8:
                break
            size = _stream_size(bytes(data[at + 8:at + min(length, 4096)]))
            if size:
                sizes.append(size)
            at += length
        return sizes
    if len(data) >= 6:
        (count,) = struct.unpack_from("<H", data, 4)
        for i in range(min(count, (len(data) - 6) // 16)):
            (where,) = struct.unpack_from("<I", data, 6 + 16 * i + 12)
            size = _stream_size(bytes(data[where:where + 4096])) if where < len(data) else None
            if size:
                sizes.append(size)
    return sizes


def _check_icon(data, kind, budget):
    """Refuse an icon file before any of its pictures is decoded when one of them
    is far bigger than an icon is (Damaged: no other reader is to try it), or
    when the biggest needs more memory than `budget`."""
    sizes = _icon_pictures(data)
    if not sizes:
        return
    width, height = max(sizes, key=lambda s: s[0] * s[1])
    if max(width, height) > ICON_MAX_SIDE:
        raise Damaged(f"This {kind} file is damaged: a picture inside it says it is {width:,} x {height:,} px, "
                      f"far bigger than any icon (the largest are {ICON_MAX_SIDE:,} px), so it isn't opened. "
                      "Get a fresh copy of the file.")
    # Held at once: the decoded picture, Pillow's RGBA copy of it and the array made from that.
    _check_room(width, height, 9, budget, kind)


def _read_icon(path, ext, threads, budget):
    """A Windows icon or cursor holds one picture at several sizes and colour
    depths. The biggest is shown and, at that size, the one with the most
    colours (left to itself Pillow shows the 16-colour copy of a classic
    icon). A cursor is an icon with its hotspot where an icon keeps two
    numbers nobody needs; read as an icon, it keeps its transparency."""
    from PIL import IcoImagePlugin
    data = bytearray(_slurp(path, budget, "icon"))
    (count,) = struct.unpack_from("<H", data, 4)
    cursor = data[2] == 2
    _check_icon(data, "CUR" if cursor else "ICO", budget)
    data[2] = 1
    for i in range(min(count, (len(data) - 6) // 16)):
        # Each entry of the list has two numbers for planes and bits per pixel. A
        # cursor keeps its hotspot there and many icons leave them zero, but
        # Pillow goes by them to decide whether the picture has smooth
        # transparency of its own: put in what the picture itself says.
        at = 6 + 16 * i
        (where,) = struct.unpack_from("<I", data, at + 12)
        start = bytes(data[where:where + 16])
        depth = 32 if start[:8] == b"\x89PNG\r\n\x1a\n" else struct.unpack_from("<H", start, 14)[0] \
            if len(start) == 16 else 0
        struct.pack_into("<HH", data, at + 4, 1, depth)
    icons = IcoImagePlugin.IcoFile(io.BytesIO(bytes(data)))
    best = max(range(len(icons.entry)), key=lambda i: (icons.entry[i].square, icons.entry[i].bpp))
    _check_room(icons.entry[best].width, icons.entry[best].height, 9, budget, "icon")
    return Decoded(np.asarray(icons.frame(best).convert("RGBA")), "CUR" if cursor else "ICO")


# Bytes per pixel Pillow itself holds for a picture of each mode (the rest take 4:
# Pillow keeps RGB in 32 bits too).
_PILLOW_BYTES = {"1": 1, "L": 1, "P": 1, "I;16": 2, "I;16L": 2, "I;16B": 2, "I;16N": 2}
_PILLOW_ROW = 16            # bytes Pillow holds for each row of a picture besides its pixels (a pointer, padding)
_PILLOW_BAND = 8 << 20      # bytes of Pillow's pixels converted at a time


def _pillow_pixels(img, mode):
    """Pillow's picture as an array, `mode` being what it is brought to first
    (None: as it is). Band by band into one array made up front: Pillow's own
    whole-picture conversion would hold a second picture (at 4 bytes a pixel
    for RGB) and np.asarray a third, and doubles that while it joins the bytes."""
    width, height = img.size
    rows = max(1, _PILLOW_BAND // max(1, width * 4))
    same = mode is None or mode == img.mode
    # Pillow's own raw encoder writes each band (converted first if need be)
    # straight into the array: np.asarray of a band would join its bytes first.
    first = img.crop((0, 0, width, 1))
    first = np.asarray(first if same else first.convert(mode))
    out = np.empty((height,) + first.shape[1:], first.dtype)
    flat = memoryview(out.reshape(-1).view(np.uint8))
    try:
        from PIL import Image
        at = 0
        for y0 in range(0, height, rows):
            y1 = min(height, y0 + rows)
            if same:
                source, box = img, (0, y0, width, y1)
            else:
                source = img.crop((0, y0, width, y1)).convert(mode)
                box = (0, 0, width, y1 - y0)
            encoder = Image._getencoder(source.mode, "raw", (source.mode, 0, 1))
            encoder.setimage(source.im, box)
            while True:
                _, status, data = encoder.encode(max(65536, width * 4))
                flat[at:at + len(data)] = data
                at += len(data)
                if status:
                    break
            source = None
        if at == len(flat):
            return out
    except Exception:
        pass        # (a Pillow without these: the plain way below)
    finally:
        flat.release()
    out = None
    for y0 in range(0, height, rows):
        y1 = min(height, y0 + rows)
        band = img.crop((0, y0, width, y1))
        if mode is not None and band.mode != mode:
            band = band.convert(mode)
        pixels = np.asarray(band)
        if out is None:
            out = np.empty((height,) + pixels.shape[1:], pixels.dtype)
        out[y0:y1] = pixels
    return out


def _read_pillow(path, ext, threads, budget):
    with _pillow_open(path) as img:
        icc = img.info.get("icc_profile")
        kind = img.format or ext[1:].upper()
        if img.format in ("ICO", "CUR", "ICNS"):
            # The size Pillow gives is the one the icon's list says; check what is inside.
            _check_icon(_slurp(path, budget, "icon"), kind, budget)
        mode = img.mode
        if mode in ("I;16", "I;16L", "I;16B", "I;16N", "I", "F", "RGB", "RGBA", "L", "LA"):
            target = None
        elif mode == "LAB":
            target = "L"
        else:
            target = "RGBA" if "A" in mode or "transparency" in img.info else "RGB"
        # Held at once: Pillow's picture, the array it is copied into band by band
        # and (unless that is 8-bit RGB the right way up) to_rgb8's result; for 32-bit
        # numbers, their workings too. And a pointer or so a row: a picture a few
        # pixels wide and millions high costs far more than its pixels.
        turn = img.getexif().get(0x0112, 1)
        turn = turn if 2 <= turn <= 8 else 1
        held = {"RGB": 3, "RGBA": 4, "L": 1, "LA": 2, None: _PILLOW_BYTES.get(mode, 4)}[target]
        per_pixel = (_PILLOW_BYTES.get(mode, 4) + held + (0 if (target or mode) == "RGB" and turn == 1 else 3)
                     + (6 if mode in ("I", "F") else 0))
        _check_need(img.width, img.height, per_pixel, budget, kind, per_row=_PILLOW_ROW)
        img.load()
        if mode == "LAB":           # shown as its lightness, in grey
            img = img.getchannel(0)
        arr = _pillow_pixels(img, target)
        img.close()
        img = None
        if turn != 1:   # stored sideways: turn it upright
            arr = upright(arr, turn)
        if mode in ("I;16", "I;16L", "I;16B", "I;16N", "I", "F"):
            if arr.dtype.kind == "f" or arr.dtype.itemsize > 2:
                lo, hi = float(np.nanmin(arr)), float(np.nanmax(arr))
                if arr.dtype.kind != "f" and 0 <= lo and hi <= 65535:
                    # 16-bit samples that Pillow keeps in 32: as they are. (Stretched from
                    # darkest to brightest, a dim picture would come out a bright one.)
                    arr = arr.astype(np.uint16)
                else:
                    arr = ((arr - lo) * (65535.0 / max(hi - lo, 1e-12))).astype(np.uint16)
            return Decoded(arr, kind)
        if mode == "LAB" or (target is not None and mode not in ("P", "PA", "1")):
            icc = None          # Lab, CMYK ...: the profile no longer describes the pixels
        return Decoded(arr, kind, icc=icc)


def _read_pcx(path, ext, threads, budget):
    """PCX has no way to say how long its data should be. Pillow's reader says
    when a file ends early, so it goes first; imagecodecs' reader fills what is
    missing with black, and then shows what there is of such a file."""
    try:
        return _read_pillow(path, ext, threads, budget)
    except (MemoryError, TooBig):
        raise
    except Exception as exc:
        cut = "truncated" in str(exc)
    got = _read_codec("pcx", path, ext, threads, budget)
    got.via, got.warning = "imagecodecs", INCOMPLETE if cut else None
    return got


def _file_profile(path):
    """The colour profile inside a file, read from its header by libvips, or None."""
    try:
        import pyvips
        image = pyvips.Image.new_from_file(path)
        return bytes(image.get("icc-profile-data")) if image.get_typeof("icc-profile-data") else None
    except Exception:
        return None


def _read_wic(path, ext, threads, budget):
    """Windows' own codecs: camera RAW and HEIC, when the Store extensions for them are installed."""
    import imagecodecs
    kind = "camera RAW" if ext in RAW_EXTS else ext[1:].upper() if ext in (".heic", ".heif") else None
    data = _slurp(path, budget, kind or "picture")
    head = _codec_header(imagecodecs, "wic", data, budget, kind or "picture")
    arr = imagecodecs.wic_decode(data)
    while arr.ndim > 3:
        arr = arr[0]
    layout = str(head.get("pixelformat") or "")     # Windows' name for it: "32bpp BGRA", "32bpp CMYK"
    if arr.ndim == 3 and arr.shape[2] >= 4:
        if "CMYK" in layout and arr.dtype in (np.uint8, np.uint16):
            depth = arr.dtype.itemsize * 8
            return Decoded(_inks_to_rgb8(arr, depth, False, threads), kind or "CMYK", bits=depth)
        if layout and not layout.endswith("A"):
            arr = arr[:, :, :3]     # a fourth channel Windows doesn't call alpha is padding
    family = str(head.get("format") or "").lower()
    # The codec knows the profile but doesn't pass it on; for HEIC the file's own header gives it.
    icc = _file_profile(path) if family == "heif" else None
    return Decoded(arr, kind or {"heif": "HEIC", "wmp": "JPEG XR"}.get(family, family.upper() or "picture"),
                   icc=icc, premultiplied=layout.endswith(("PBGRA", "PRGBA")))


_READ = {"codec": ("imagecodecs", None), "pillow": ("Pillow", _read_pillow), "wic": ("Windows codecs", _read_wic),
         "avif": ("imagecodecs", _read_avif), "psd": ("this viewer's Photoshop reader", _read_psd),
         "pfm": ("this viewer's PFM reader", _read_pfm), "pam": ("this viewer's PAM reader", _read_pam),
         "icon": ("this viewer's icon reader", _read_icon), "pcx": ("Pillow", _read_pcx)}
# Who reads each kind of file sniff() can name, in the order they are tried.
# Windows' codecs are asked only for what they alone read (camera RAW, HEIC)
# and, last, for the two formats that are Windows' own.
READERS = {
    "jpegxl": ("codec",), "jpeg2k": ("codec", "pillow"), "jpegxr": ("codec", "wic"), "jpegls": ("codec",),
    "qoi": ("codec", "pillow"), "bmp": ("codec", "pillow"), "dds": ("codec", "pillow"), "tga": ("codec", "pillow"),
    "exr": ("codec",), "rgbe": ("codec",), "apng": ("codec", "pillow"), "pcx": ("pcx",),
    "psd": ("psd", "pillow"), "pfm": ("pfm", "pillow"), "pam": ("pam",), "pnm": ("pillow",),
    "ico": ("icon", "pillow", "wic"), "cur": ("icon", "pillow", "wic"),
    "avif": ("avif", "pillow"), "heif": ("wic",), "raw": ("wic",), "raw?": ("wic",),
    # These have loaders of their own in imaging.py; here is where they come when those fail.
    "png": ("pillow",), "jpeg": ("pillow", "codec"), "gif": ("pillow",), "webp": ("pillow",), "tiff": ("pillow",),
    "pillow": ("pillow",),      # something only Pillow recognised
}
RAW_MAX = 1 << 30           # no camera's RAW file is anywhere near this


def _plain_tiff(path):
    """Whether a TIFF is one ordinary picture: not a camera RAW, whose first
    page is only a small preview of the sensor data kept elsewhere in the file."""
    try:
        import tifffile
        with tifffile.TiffFile(path) as tif:
            page = tif.pages[0]
            return (len(tif.pages) == 1 and not page.subifds and not int(page.subfiletype or 0) & 1
                    and "DNGVersion" not in page.tags and page.photometric not in (32803, 34892))
    except Exception:
        return False


def looks_svg(path, head=None):
    """Whether the file is an SVG drawing. Its "<svg" tag can come after any
    amount of preamble (a licence, a DOCTYPE with entities), so when the head
    is text of that sort and has no tag yet, the first 64 kB are searched."""
    path = long_path(path)
    ext = os.path.splitext(path)[1].lower()
    if head is None:
        with open(path, "rb") as fh:
            head = fh.read(HEAD_BYTES)
    kind = sniff(head, ext)
    if kind is None and len(head) == HEAD_BYTES and head.lstrip(b"\xef\xbb\xbf \t\r\n")[:1] == b"<":
        with open(path, "rb") as fh:
            return b"<svg" in fh.read(65536)
    return kind == "svg"


def svg_has_size(path):
    """Whether an SVG drawing says how big it is: a viewBox, or a width and a
    height in real units, on its <svg> tag. One that doesn't is as big as
    what is drawn in it, and can't be drawn at another scale."""
    with open(long_path(path), "rb") as fh:
        text = fh.read(65536)
    if text[:2] == b"\x1f\x8b":         # an .svgz, or gzip under the plain name
        try:
            text = zlib.decompressobj(31).decompress(text, 65536)
        except zlib.error:
            return False
    tag = re.search(rb"<svg\b[^>]*>", text, re.S)
    if not tag:
        return False

    def given(name):
        value = re.search(rb"(?<![\w-])" + name + rb"\s*=\s*[\"']\s*([^\"']*)", tag[0])
        return value is not None and value[1].strip() != b"" and not value[1].strip().endswith(b"%")

    return given(b"viewBox") or (given(b"width") and given(b"height"))


def identify(path):
    """What kind of picture the file at `path` is: a key of READERS, "fits" or
    "svg", or None when nothing here recognises it. Only the head of the file
    is read, however big it is."""
    path = long_path(path)
    ext = os.path.splitext(path)[1].lower()
    with open(path, "rb") as fh:
        head = fh.read(HEAD_BYTES)
        size = os.fstat(fh.fileno()).st_size
    kind = sniff(head, ext)
    if kind == "raw" and head[:4] in TIFF_MAGIC and _plain_tiff(path):
        return "tiff"               # an ordinary TIFF under a camera's extension
    if kind is None:
        if looks_svg(path, head):
            return "svg"
        try:
            with _pillow_open(path):
                return "pillow"
        except Exception:
            pass
        if ext in RAW_EXTS and 0 < size <= RAW_MAX:
            # A camera format not listed here, which Windows may still know. The
            # name alone says so: when Windows doesn't, the file is no picture.
            return "raw?"
    return kind


# Windows' error numbers, as its codecs give them, in words.
_HRESULTS = {
    0x88982F50: "Windows has no codec installed for this kind of file",
    0x88982F07: "Windows has no codec installed for this kind of file",
    0x88982F60: "Windows' codec says the picture data is damaged or of a kind it doesn't know",
    0x88982F61: "Windows' codec says the file's header is damaged",
    0x88982F48: "Windows' codec stopped part-way through the file, which looks damaged or incomplete",
    0x88982F62: "Windows' codec found no picture in the file",
    0x88982F70: "Windows' codec says the file's data is damaged",
    0x88982F72: "Windows' codec could not read all of the file, which looks incomplete",
    0x88982F80: "Windows' codec doesn't support the way this file stores its pixels",
    0x88982F81: "Windows' codec doesn't support this kind of file",
    0x88982F51: "Windows' codec says the picture is too large for it",
    0x80070057: "Windows' codec rejected the file as not valid",
    0x8007000E: "Windows' codec ran out of memory",
    0xC00D5212: "the HEVC video decoder this file needs isn't installed",
    0xC00D36BE: "Windows' video decoder says the file's data is damaged or incomplete",
    0xC00D36B4: "Windows' video decoder doesn't support this file's video format",
}


def plain(exc, path=None):
    """What a library said when it failed, as one line fit to show: without the
    file's path (which the user knows, and which pushes the reason off the
    end), with Windows' error numbers put into words."""
    text = str(exc).strip() or type(exc).__name__
    names = {path, path and long_path(path), path and short_path(path)} - {None}
    names |= {name.replace("\\", "/") for name in names} | {name.replace("/", "\\") for name in names}
    for name in sorted(names, key=len, reverse=True):    # (the prefixed name before the plain one inside it)
        text = text.replace(f'"{name}"', "the file").replace(f"'{name}'", "the file").replace(name, "the file")
    lines = [line.strip() for line in text.splitlines() if line.strip()]
    text = lines[0] if lines else type(exc).__name__
    if isinstance(exc, MemoryError) or text == "MemoryError":
        return "not enough memory"

    def words(match):
        code = int(match[1], 16)
        who = "video decoder" if code >> 16 == 0xC00D else "codec"
        return _HRESULTS.get(code) or f"Windows' {who} could not decode the file (Windows error {match[1]})"

    text = re.sub(r"\w*\s*failed \(HRESULT (0x[0-9A-Fa-f]{8})\)", words, text)
    text = re.sub(r"HRESULT (0x[0-9A-Fa-f]{8})", words, text)
    if len(text) > 300:             # a library that quotes the file's contents back
        text = text[:300].rsplit(" ", 1)[0] + " ..."
    return text


def _store_package(prefix):
    """Whether a Microsoft Store package whose name starts with `prefix` is
    installed for this user; None when that can't be found out."""
    try:
        import winreg
        with winreg.OpenKey(winreg.HKEY_CURRENT_USER, r"Software\Classes\Local Settings\Software\Microsoft"
                            r"\Windows\CurrentVersion\AppModel\Repository\Packages") as key:
            count = winreg.QueryInfoKey(key)[0]
            return any(winreg.EnumKey(key, i).lower().startswith(prefix.lower()) for i in range(count))
    except Exception:
        return None


NOT_A_PICTURE = ("This file isn't a picture this viewer can read: its contents don't match any picture "
                 "format it knows, whatever the file's name says.")


def _unreadable(kind, said):
    """The error for a file no reader could open: why, in plain words, and what to do."""
    if kind == "raw":
        if _store_package("Microsoft.RawImageExtension"):
            reason = ("Windows' Raw Image Extension is installed but can't read this camera RAW file: the camera "
                      "may be newer than the extension, or the file is damaged. Update the extension in the "
                      "Microsoft Store, or convert the file to DNG or TIFF with the camera maker's software.")
        else:
            reason = ("This is a camera RAW file, which opens through Windows' own codecs. Install Microsoft's "
                      "free \"Raw Image Extension\" from the Microsoft Store, then open the file again.")
        # final: any other reader would show the small preview inside the file as if it were the photo
        return Unreadable(reason, said, final=True)
    if kind == "heif":
        need = (("Microsoft.HEIFImageExtension", "HEIF Image Extensions"),
                ("Microsoft.HEVCVideoExtension", "HEVC Video Extensions"))
        have = [_store_package(package) for package, _ in need]
        if all(have):
            reason = ("Windows' HEIF and HEVC extensions are installed but can't read this HEIC file: it is "
                      "damaged, or of a kind they don't support. Get a fresh copy of the file, or convert it "
                      "to JPEG on the phone or computer it came from.")
        else:
            missing = [name for (_, name), found in zip(need, have) if not found]
            reason = ("This is a HEIC photo, which opens through Windows' own codecs. Install "
                      + " and ".join(f'"{name}"' for name in missing)
                      + " from the Microsoft Store, then open the file again.")
        return Unreadable(reason, said)
    if kind in (None, "raw?"):
        return Unreadable(NOT_A_PICTURE)
    name = _NAMES.get(kind)
    return Unreadable(f"This {name + ' file' if name else 'file'} can't be opened: it is damaged, or of a "
                      "variety this viewer doesn't read. Try opening it in the program that made it and "
                      "saving it again, or as a TIFF or PNG.", said)


def decode(path, threads=8, budget=None, kind=None):
    """Decode a whole image file to (rgb8 array, info) with whichever library can.

    budget: the most memory, in bytes, the decoding may take (None: no limit).
            A picture whose header asks for more raises TooBig before any
            pixel is decoded.
    kind:   what identify() said the file is, when the caller has asked already
    info: {'bits': bits per sample in the file, 'icc': profile bytes or None,
           'how': what the file is and which decoder read it,
           'grey': the file has one colour channel,
           'warning': None, or what is wrong with the file, when it is shown all the same}

    Raises Unreadable when no reader can open the file: without reading it at
    all when its first bytes are no picture format's.
    """
    path = long_path(path)
    ext = os.path.splitext(path)[1].lower()
    if kind is None:
        kind = identify(path)
    said = []
    for key in READERS.get(kind, ()):
        label, reader = _READ[key]
        try:
            got = _read_codec(kind, path, ext, threads, budget) if reader is None else reader(path, ext, threads, budget)
            pixels = got.pixels
            while pixels.ndim > 3:      # frames or layers a reader let through: the first
                pixels = pixels[0]
            if pixels.ndim == 3 and pixels.shape[2] > 4:
                pixels = pixels[:, :, :3]
            if pixels.ndim < 2 or 0 in pixels.shape:
                raise ValueError("the picture has no pixels")
            grey = pixels.ndim == 2 or pixels.shape[2] <= 2
            rgb, bits = to_rgb8(pixels, got.depth, got.premultiplied, got.linear, threads)
            return rgb, {"bits": got.bits or bits, "icc": got.icc, "grey": grey, "warning": got.warning,
                         "how": f"{got.kind or _NAMES.get(kind, ext[1:].upper())} via {got.via or label}"}
        except (MemoryError, TooBig, Damaged):
            raise
        except Declined:
            pass
        except Exception as exc:
            said.append(f"{label}: {plain(exc, path)}")
    raise _unreadable(kind, said)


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
    path = long_path(path)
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
    if rows > 65536 and math.prod(dims) < 16 * rows and tile[0] < dims[0]:
        # Tiles of a pixel or two (fpack's are whole rows, or 100 px squares and
        # more): millions of them, each a task with its own costs, from a file of
        # a few megabytes. No real file is cut up so finely.
        raise Damaged(_FITS_BAD_HEADER)
    if start + heap_at + heap_size > size:
        raise incomplete("FITS", size, start + heap_at + heap_size)
    # The table and the packed tiles are held whole while the picture is unpacked.
    held = row_bytes * rows + heap_size
    _check_room(dims[0], dims[1], math.prod(dims[2:]) * (abs(bitpix) // 8),
                None if budget is None else budget - held, "packed FITS")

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

    # Tiles a few hundred at a time: one task per tile would queue a future for
    # every one of them before the first is done (pool.map takes them all at once).
    threads = max(1, threads)
    chunk = max(1, -(-rows // (threads * 8)))

    def unpack_some(first):
        for row in range(first, min(rows, first + chunk)):
            unpack(row)

    try:
        with ThreadPoolExecutor(threads) as pool:
            list(pool.map(unpack_some, range(0, rows, chunk)))
    except MemoryError:
        raise
    except ImportError:
        # A codec missing from this copy of the app (a trimmed build or install),
        # not damage in the file: blaming the file would send the user the wrong way.
        raise OSError(f"This copy of the app can't unpack {method.split("_")[0].title()}-packed FITS files: a part "
                      "of it is missing. Reinstall Deep Field Viewer.") from None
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
    with open(long_path(path), "wb") as fh:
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
# BMP, TGA and PPM: the pixels as they are, a band of rows at a time
# ---------------------------------------------------------------------------

RAW_BAND = 8 << 20          # bytes of rows handed to the disk at a time
RAW_KEYS = ("bmp", "tga", "ppm")


def write_raw(key, path, arr, ppi=96.0, cancel=None, on_progress=None):
    """Write 8-bit RGB as an uncompressed BMP, TGA or PPM straight from the
    array. Only one band of rows is ever copied (BMP and TGA want blue first
    and the bottom row first), so a huge picture needs no second copy of
    itself, progress is known, and a cancel is noticed between bands."""
    h, w = arr.shape[:2]
    stride, tail = w * 3, b""
    if key == "bmp":
        stride = (w * 3 + 3) & ~3           # every row is padded to a multiple of four bytes
        per_metre = round(ppi / 0.0254)
        head = (struct.pack("<2sIHHI", b"BM", 54 + stride * h, 0, 0, 54)
                + struct.pack("<IiiHHIIiiII", 40, w, h, 1, 24, 0, stride * h, per_metre, per_metre, 0, 0))
    elif key == "tga":
        # Type 2 (true colour, not packed), 24 bits, rows from the bottom up; then the TGA 2.0 footer.
        head = struct.pack("<BBBHHBHHHHBB", 0, 0, 2, 0, 0, 0, 0, 0, w, h, 24, 0)
        tail = b"\0" * 8 + b"TRUEVISION-XFILE.\0"
    elif key == "ppm":
        head = b"P6\n%d %d\n255\n" % (w, h)
    else:
        raise ValueError(f"no plain writer for {key}")
    upward = key != "ppm"
    rows = max(1, RAW_BAND // max(1, stride))
    band = np.zeros((min(rows, h), stride), np.uint8) if upward else None
    with open(long_path(path), "wb") as fh:
        fh.write(head)
        for done in range(0, h, rows):
            if cancel is not None and cancel.is_set():
                raise Cancelled()
            n = min(rows, h - done)
            if upward:
                top = h - done - n
                pixels = band[:n, :w * 3].reshape(n, w, 3)
                for c in range(3):              # red, green, blue -> blue, green, red
                    pixels[:, :, 2 - c] = arr[top:top + n, :, c][::-1]
                fh.write(band[:n].data)
            else:
                fh.write(np.ascontiguousarray(arr[done:done + n]).data)
            if on_progress is not None:
                on_progress(100 * (done + n) / h)
        fh.write(tail)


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
    """Write 8-bit RGB as PNG many times faster than libpng does.

    The image is cut into slabs of rows. Each slab is filtered and deflated
    on its own thread, ending on a byte boundary, so the pieces simply join
    into one valid zlib stream that any PNG reader opens. Each slab gets its
    own IDAT chunk and a small private chunk (dfSL) records the slab height,
    which lets read_png_slabs load the file back in parallel.

    dfv_core.dll does the work when it is there (PNG_EFFORT; the best filter
    for each row, and Huffman coding alone where zlib's matching would only
    cost bits): its files say dfSL version 2. Without it the Python writer
    below makes version 1 files (every row filtered with "Sub", zlib `level`),
    some 10% bigger and several times slower. `arr` may be a view into a
    bigger picture; neither writer copies it whole. Either raises Cancelled
    when `cancel` is set, and deletes a file it could not finish.
    """
    path = long_path(path)
    if native.available:
        shown = [0.0]

        def report(percent):
            shown[0] = max(shown[0], percent)
            if on_progress is not None:
                on_progress(percent)
        try:
            native.png_write(path, arr, icc=icc, ppi=ppi, threads=threads, effort=PNG_EFFORT,
                             cancel=cancel, on_progress=report)
            return
        except MemoryError:
            pass    # (it deletes what it began) the Python writer below makes do with less memory
        if on_progress is not None:     # the progress bar goes on from where the DLL left it, not back
            on_progress = lambda p, tell=on_progress, start=shown[0]: tell(start + p * (100 - start) / 100)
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
            try:
                per_metre = round(ppi / 0.0254) if ppi else 0
            except (TypeError, ValueError, OverflowError):
                per_metre = 0
            if 0 < per_metre < 1 << 31:                      # (what PNG allows in the chunk: anything else is left out)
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
    except BaseException:
        # A file that could not be finished (cancelled, disk full) is not left behind: the DLL does the same.
        try:
            os.remove(path)
        except OSError:
            pass
        raise
    finally:
        pool.shutdown(wait=True, cancel_futures=True)


def png_size_impossible(path):
    """(width, height) when a PNG's header claims more pixels than the file could
    hold however well they compressed (deflate never does better than 1,032 to
    1); None for any other file. A few damaged bytes in the header can claim
    millions of rows, which would then be read, one empty row after another,
    for most of a minute."""
    with open(long_path(path), "rb") as fh:
        head = fh.read(26)
        size = os.fstat(fh.fileno()).st_size
    if len(head) < 26 or head[:8] != b"\x89PNG\r\n\x1a\n" or head[12:16] != b"IHDR":
        return None
    width, height, depth, colour = struct.unpack(">IIBB", head[16:26])
    samples = {0: 1, 2: 3, 3: 1, 4: 2, 6: 4}.get(colour, 1)
    return (width, height) if height * max(1, width * samples * depth // 8) > size * 1032 else None


def png_is_animated(path):
    """True when a PNG has an acTL chunk before its pixels (an APNG, whatever it
    is called). Only chunk headers are read."""
    try:
        with open(long_path(path), "rb") as fh:
            if fh.read(8) != b"\x89PNG\r\n\x1a\n":
                return False
            for _ in range(10_000):         # (a file of nothing but chunk headers ends this too)
                head = fh.read(8)
                if len(head) < 8 or head[4:] == b"IDAT":
                    return False
                if head[4:] == b"acTL":
                    return True
                fh.seek(struct.unpack(">I", head[:4])[0] + 4, os.SEEK_CUR)
    except OSError:
        pass
    return False


def read_png_slabs(path):
    """If a PNG was written by write_png and can be read back slab by slab here,
    where its slabs are; otherwise None, and the file is opened like any other PNG.

    Returns {'width', 'height', 'rows_per', 'version', 'icc', 'ppi',
    'slabs': [(offset, length), ...]}. Version 1 files (every row filtered with
    "Sub") are read with or without dfv_core.dll; version 2 files (any filter)
    only with it. Only the chunk headers are read, whatever the file's size.
    """
    with open(long_path(path), "rb") as fh:
        if fh.read(8) != b"\x89PNG\r\n\x1a\n":
            return None
        rows_per = icc = ppi = None
        width = height = version = 0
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
                # (A version this app doesn't know, or one only the DLL reads: libvips opens the file.)
                if version not in ((1, 2) if native.available else (1,)) or rows_per < 1:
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
    return {"width": width, "height": height, "rows_per": rows_per, "version": version, "icc": icc,
            "ppi": ppi, "slabs": slabs[:-1]}


_IDAT_CRC = zlib.crc32(b"IDAT")


def read_png_slab(buffer, info, index, out):
    """Decode slab `index` of one of this app's PNGs into out, a (rows, width, 3)
    uint8 array (a view into the picture is fine). Safe to call from many threads.

    buffer  the whole file: a memory map, a memoryview of one, or bytes
    info    what read_png_slabs returned for the file
    Raises ValueError when the slab is damaged: it lies outside the file, its
    chunk fails its checksum, it does not unpack to exactly its rows, or it
    has a filter its version can't have. Never more than the slab's rows are
    unpacked, whatever the data claims. dfv_core.dll does all this when it is
    there; the Python below reads version 1 files without it.
    """
    if native.available:
        native.png_read_slab(buffer, info, index, out)
        return
    if info.get("version", 1) != 1:
        raise ValueError("this PNG's slabs can only be read with dfv_core.dll")
    width, rows_per = info["width"], info["rows_per"]
    rows = min(rows_per, info["height"] - index * rows_per)
    offset, size = info["slabs"][index]
    data, crc = buffer[offset:offset + size], bytes(buffer[offset + size:offset + size + 4])
    if len(data) != size or len(crc) != 4:
        raise ValueError("a block of this PNG's pixel data lies outside the file")
    if zlib.crc32(data, _IDAT_CRC) != int.from_bytes(crc, "big"):
        raise ValueError("a block of this PNG's pixel data fails its checksum")
    want = rows * (1 + width * 3)
    # Never inflate more than the slab should hold (the one spare byte shows it is too long).
    raw = zlib.decompressobj(-15).decompress(data[2:] if index == 0 else data, want + 1)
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
    lossless_icc: bool = True   # False: the lossless kind can't carry one (see avif_settings)
    max_side: int = 0        # the format's own size limit in pixels a side, 0 = none that matters
    max_pixels: int = 0      # the format's own limit on width x height, 0 = none
    lossy_max_pixels: int = 0   # the same for the lossy kind only, where the lossless kind goes further
    memory: float = 0.0      # what the encoder takes while it works, in times the raw pixels (measured)
    memory_lossless: float = 0.0    # the same for the lossless kind, where that differs
    can_cancel: bool = True  # False: the encoder can't be stopped part-way, so a cancel waits for it
    note: str = ""           # shown under the format list

    @property
    def name(self):
        """'TIFF' from 'TIFF (lossless, LZW)': the format's name inside a sentence."""
        return self.label.split(" (")[0]

    def carries_profile(self, lossless=False):
        return self.icc and (self.lossless_icc or not lossless)

    def working_memory(self, raw, lossless=False):
        """Bytes the encoder needs for a picture of `raw` bytes, on top of the pixels themselves."""
        return raw * (self.memory_lossless if lossless and self.memory_lossless else self.memory)


# memory: the rise in committed memory while saving a 10800 x 7200 picture that
# was already loaded, over the picture's own 233 MB; checked again at 30000 x
# 20000 for the formats that can hold that, and the larger figure kept. PNG and
# TIFF keep a fixed set of buffers per thread whatever the size, so theirs is
# the 600-megapixel figure. (JPEG: nothing to speak of from jpeg_parallel, nor
# from libvips' one pass; libvips' optimised tables, which only pictures under
# 50 megapixels get, take four times that small picture.)
SAVE = {f.key: f for f in (
    SaveFormat("jpeg", "JPEG", ".jpg", "vips", quality=95, icc=True, max_side=65500,    # libjpeg's own limit
               note="Opens everywhere. What print labs expect."),
    SaveFormat("png", "PNG (lossless)", ".png", "array", icc=True, memory=0.3,
               note="Lossless. Written on all CPU cores."),
    SaveFormat("tiff", "TIFF (lossless, LZW)", ".tif", "array", icc=True, memory=0.2,
               note="Lossless. The safest choice for very large images."),
    # Lossy WebP: libwebp gives up once its table of block modes passes 512 KB,
    # which happened from 182 MP (a star field at quality 50) and to everything
    # at 16383 x 16383; pictures of the hardest kinds all saved at 150 MP. The
    # lossless kind has no such table and saves at the largest size there is.
    SaveFormat("webp", "WebP", ".webp", "vips", quality=90, lossless=True, icc=True, max_side=16383,
               lossy_max_pixels=150_000_000, memory=1.5, memory_lossless=11,
               note="Small files for the web. At most 16,383 px a side; lossy at most 150 megapixels."),
    SaveFormat("jxl", "JPEG XL", ".jxl", "array", quality=90, lossless=True, memory=2.3, memory_lossless=2.5,
               can_cancel=False,
               note="Smaller than JPEG at the same quality, or lossless. Newer apps only."),
    SaveFormat("avif", "AVIF", ".avif", "vips", quality=90, lossless=True, icc=True, lossless_icc=False,
               max_side=16384, memory=14.5, memory_lossless=14.5,      # (lossy was 9 at 4:2:0)
               note="Very small files. Slow to write."),
    SaveFormat("jp2", "JPEG 2000", ".jp2", "array", quality=90, lossless=True, memory=11, can_cancel=False,
               note="Used in archives, cinema and medical imaging."),
    SaveFormat("jxr", "JPEG XR", ".jxr", "array", quality=90, max_side=65535, memory=0.7, can_cancel=False),
    SaveFormat("gif", "GIF (256 colours)", ".gif", "array", max_side=65535, memory=4, can_cancel=False,
               note="Only 256 colours: photos will show banding."),
    SaveFormat("bmp", "BMP (uncompressed)", ".bmp", "array", max_side=32767),
    SaveFormat("tga", "TGA (uncompressed)", ".tga", "array", max_side=65535),
    SaveFormat("qoi", "QOI (lossless, fast)", ".qoi", "array", max_pixels=399_999_999,  # the format's own limit
               memory=1.6, can_cancel=False),
    SaveFormat("ppm", "PPM (uncompressed)", ".ppm", "array"),
    SaveFormat("fits", "FITS (astronomy)", ".fits", "array",
               note="8-bit RGB cube for astronomy software."),
    SaveFormat("pdf", "PDF (one page)", ".pdf", "array", quality=95, max_side=65500,    # the page is a JPEG
               memory=1.5, can_cancel=False,
               note="A single page at the size and PPI chosen."),
    SaveFormat("ico", "ICO (Windows icon)", ".ico", "array",
               note="Shrunk onto a square 256 px icon."),
)}
EXT_TO_KEY = {f.ext: f.key for f in SAVE.values()}
EXT_TO_KEY.update({".jpeg": "jpeg", ".jpe": "jpeg", ".jfif": "jpeg", ".tiff": "tiff", ".fit": "fits",
                   ".fts": "fits", ".j2k": "jp2", ".wdp": "jxr", ".hdp": "jxr"})

STREAMED = ("tiff", "png", "jpeg")  # libvips writes these a strip at a time, however big, in next to no memory
BANDED = ("png", "fits", "jpeg") + RAW_KEYS  # written from the array a band at a time: a crop is never copied whole


def format_for_path(path):
    """The SaveFormat a file name's extension asks for, or None."""
    return SAVE.get(EXT_TO_KEY.get(os.path.splitext(path)[1].lower()))


def saver(fmt):
    """How a picture held in memory is written in this format: "array" (the
    pixels go to save_array) or "vips" (libvips pulls them through as it
    writes). JPEG is an "array" format while dfv_core.dll has its JPEG encoder:
    jpeg_parallel then writes it on every core, Huffman tables optimised for
    the picture, with restart markers that let this app read it back on every
    core too. Without the DLL libvips writes it, as it always has (in one
    pass, optimised at top quality: see jpeg_settings). Pictures too big to
    hold are streamed by libvips either way (see imaging.export_image)."""
    if fmt.key == "jpeg" and native.available and native.extras:
        return "array"
    return fmt.saver


# ---------------------------------------------------------------------------
# Encoder settings. Everything that decides speed, size and quality is here,
# one function or constant per format; q is the quality asked for (1-100).
# ---------------------------------------------------------------------------

JPEG_OPTIMIZE_FROM = 98             # quality from which optimised Huffman tables are worth their time
JPEG_OPTIMIZE_MAX = 50_000_000      # pixels; a bigger picture is never given them
PNG_LEVEL = 6                       # zlib level, in write_png's Python writer and in libvips alike
PNG_EFFORT = 5                      # dfv_core.dll's PNG writer, 1 (fastest) to 9 (smallest): 5 was never
                                    # slower than the Python writer and keeps nearly all of the size gain
TIFF_CLASSIC_MAX = 2_800_000_000    # raw bytes from which a TIFF is written as BigTIFF
WEBP_LOSSLESS_Q = 0                 # lossless WebP: libwebp's effort setting, not a quality
JP2_CHECK_MAX = 64_000_000          # pixels up to which a lossless JPEG 2000 is read back before it is kept
JXL_EFFORT = 5                      # lossy JPEG XL: 12-17% smaller than effort 3 at the same quality,
                                    # about twice the time (2.6 s for 77 MP); 7 gains nothing more
JXL_LOSSLESS_EFFORT = 3             # lossless: 2.4% smaller than effort 2, 4 is 60% slower for 0.8%
AVIF_EFFORT = 3                     # lossy AVIF: 4 takes 3 times as long for the same size
AVIF_LOSSLESS_EFFORT = 2            # 10-30% faster than 3, which is at most 1.4% smaller
JP2_SAMPLE = 768                    # side of the nine tiles jp2_level measures

# One quality scale for every lossy format: quality q means "looks like a JPEG
# of quality q" (libjpeg, colour kept whole, 4:4:4), as SSIM on brightness
# judges it. Each format's own setting that matches was measured at the
# Q_KNOTS on a star field, a picture of edges and text, and photographs
# (median of the three); between knots it is a straight line. Before this,
# quality 70 meant anything from JPEG 36 to JPEG 96 depending on the format.
# JPEG and PDF pages use q as it is; JPEG 2000 is measured on each picture
# (jp2_level), because its setting is a noise level, not a quality.
Q_KNOTS = (1, 30, 50, 70, 80, 90, 95, 98, 100)
NATIVE_QUALITY = {
    "webp": (1, 35, 70, 82, 86, 92, 95, 99, 100),                      # libwebp Q (always 4:2:0)
    "avif": (1, 30, 43, 55, 66, 80, 88, 95, 100),                      # libvips heifsave Q at 4:4:4
    "jxr": (0.02, 0.21, 0.42, 0.53, 0.62, 0.77, 0.84, 0.92, 0.98),     # jxrlib level (1.0 is lossless)
    "jxl": (15.0, 6.1, 3.75, 2.4, 1.8, 1.05, 0.55, 0.28, 0.10),        # libjxl distance at JXL_EFFORT
}


def native_quality(key, q):
    """The setting format `key`'s own encoder needs for quality q (1-100)."""
    return float(np.interp(min(100.0, max(1.0, float(q))), Q_KNOTS, NATIVE_QUALITY[key]))


def jpeg_settings(q, pixels):
    # 4:4:4 keeps full colour detail. Optimised Huffman tables make the file 4%
    # (quality 98) to 8% (100) smaller, but libjpeg then keeps every coefficient
    # in memory, four times the picture, and takes 2.6 times as long: worth it
    # for an ordinary picture at top quality, never for a huge one.
    return dict(Q=q, subsample_mode="off",
                optimize_coding=q >= JPEG_OPTIMIZE_FROM and pixels <= JPEG_OPTIMIZE_MAX)


def jpeg_parallel_settings(q, pixels):
    """The same JPEG as jpeg_settings asks libvips for (quality, chroma kept
    whole: 4:4:4), written by jpeg_parallel on every core. Its Huffman tables
    are always optimised: with dfv_core.dll that costs about a sixth more time
    and no memory to speak of, where libjpeg's own optimising pass takes four
    times the picture's memory and two and a half times as long (hence
    JPEG_OPTIMIZE_FROM and _MAX, which only libvips' road needs). The tables
    come from the symbols of every 8th strip, within 0.1% of the smallest file;
    the pixels are those of a one-pass libjpeg encode either way."""
    vips = jpeg_settings(q, pixels)
    return dict(quality=vips["Q"], subsampling="444" if vips["subsample_mode"] == "off" else "420",
                optimize=True)


def webp_settings(q, lossless):
    if lossless:
        # In this mode libwebp reads Q as how hard to try, not as a quality:
        # passing the quality box's 90 took 3.5 times as long for a file 0.5% smaller.
        return dict(lossless=True, Q=WEBP_LOSSLESS_Q, effort=2)
    # Effort 2 is the knee: 3 and up take 8-10 times as long for a file 6% smaller,
    # and 0 and 1 fail outright on big pictures (see SaveFormat.lossy_max_pixels).
    return dict(Q=round(native_quality("webp", q)), effort=2)


def avif_settings(q, lossless):
    # Colour is always kept whole (4:4:4): at 4:2:0 coloured text and fine
    # coloured detail fell to 28 dB, for files at most 10% smaller.
    # (A lossless AVIF holds the red, green and blue numbers as they are. libvips
    # then writes either a colour profile or the tag that says so, never both,
    # and without the tag Windows' own decoder shows wrong colours: so the
    # lossless kind goes out with no profile, as sRGB. See save_vips.)
    if lossless:
        return dict(compression="av1", lossless=True, effort=AVIF_LOSSLESS_EFFORT, subsample_mode="off")
    return dict(compression="av1", Q=round(native_quality("avif", q)), effort=AVIF_EFFORT,
                subsample_mode="off")


def jxl_distance(quality):
    """libjxl's distance (its measure of visible loss; 1.0 is about where loss
    starts to show) for this app's quality scale at JXL_EFFORT."""
    return native_quality("jxl", quality)


def jxl_settings(q, lossless):
    if lossless or q >= 100:
        return dict(lossless=True, effort=JXL_LOSSLESS_EFFORT)
    return dict(distance=jxl_distance(q), effort=JXL_EFFORT)


def jp2_level(arr, q):
    """The level (the signal-to-noise ratio OpenJPEG aims for, in dB) at which
    a JPEG 2000 of this picture looks like a JPEG of quality q.

    A fixed level means a different quality on every picture: JPEG quality 90
    reaches 39 dB on a star field and 47 dB on a clean photo. So JPEG at quality
    q is tried on nine tiles spread over the picture, and JPEG 2000 is asked
    for 2 dB more than it reached there (at the same ratio JPEG 2000's blurring
    of fine detail shows more than JPEG's error). Takes about 20 ms."""
    import imagecodecs
    h, w = arr.shape[:2]
    n = JP2_SAMPLE
    ys = np.linspace(0, max(0, h - n), 3).astype(int)
    xs = np.linspace(0, max(0, w - n), 3).astype(int)
    q = int(min(100, max(1, q)))

    def tile_error(yx):
        tile = np.ascontiguousarray(arr[yx[0]:yx[0] + n, yx[1]:yx[1] + n])
        back = imagecodecs.jpeg8_decode(imagecodecs.jpeg8_encode(tile, q, subsampling="444"))
        diff = tile.astype(np.int16) - back
        return float(np.mean(np.square(diff, dtype=np.float32)))

    # (Every tile is the same size, so the tiles' mean error is the sample's.)
    with ThreadPoolExecutor(9) as pool:
        mse = float(np.mean(list(pool.map(tile_error, [(y, x) for y in ys for x in xs]))))
    return 70.0 if mse <= 0 else min(70.0, 10 * math.log10(255 * 255 / mse) + 2.0)


def jp2_settings(q, lossless, arr=None):
    """arr: the pixels, which a lossy JPEG 2000's level is measured on (jp2_level)."""
    if lossless or q >= 100:
        # mct (OpenJPEG's colour transform) stays off: with it on, the lossless
        # mode wrote files that decode to quite different pixels for some
        # pictures (flat saturated colour next to detail), without any error.
        # Off, the file is as small or smaller.
        return dict(reversible=True, mct=False)
    if arr is None:
        raise ValueError("a lossy JPEG 2000's level is measured on the picture: pass arr")
    return dict(level=jp2_level(arr, q))


JXR_NARROW = 16             # px: one of jxrlib's blocks; a picture no wider needs JXR_NARROW_LEVEL at least
JXR_NARROW_LEVEL = 0.51     # just above the level where jxrlib starts subsampling the colour


def jxr_settings(q):
    # Quality 100 is jxrlib's lossless level 1.0, as before; below it the scale's.
    return dict(level=1.0 if q >= 100 else native_quality("jxr", q))


def pdf_settings(q):
    return dict(quality=q, subsampling=0)   # the page is a JPEG: 4:4:4, like the JPEGs this app writes


def tiff_strip_rows(width):
    """About 4 MB a strip, in a height the loader's 128-row bands divide evenly."""
    rows = (4 << 20) // (width * 3)
    return min(512, rows // 128 * 128) if rows >= 128 else max(16, 1 << (max(rows, 1).bit_length() - 1))


# ---------------------------------------------------------------------------
# Saving
# ---------------------------------------------------------------------------

_VIPS_HEADER = ("width", "height", "bands", "format", "coding", "interpretation", "xoffset", "yoffset",
                "xres", "yres", "filename")


def _only_profile(image, profile=True):
    """The libvips image with nothing of its source's metadata but the colour profile."""
    extra = [name for name in image.get_fields()
             if name not in _VIPS_HEADER and not (profile and name == "icc-profile-data")]
    if extra:
        image = image.copy()
        for name in extra:
            image.remove(name)
    return image


def save_vips(fmt, image, path, quality=90, lossless=False):
    """Save a libvips image; libvips pulls the pixels through as it writes.

    Of the source's metadata only the colour profile goes into the file, with
    the resolution, which is the image's own. The source's EXIF is left out:
    its orientation tag would turn a picture that is saved the way it was
    shown, and a file made from pixels in memory has none to give anyway.
    (libvips' own way of leaving it out, keep="icc", also leaves the
    resolution out of a JPEG, so the fields are taken off the image instead.)
    """
    q = int(min(100, max(1, quality)))
    key = fmt.key
    path = long_path(path)
    # A lossless AVIF goes out without a profile: see avif_settings.
    image = _only_profile(image, profile=not (key == "avif" and lossless))
    if key == "jpeg":
        image.jpegsave(path, **jpeg_settings(q, image.width * image.height))
    elif key == "webp":
        said = None
        try:
            image.webpsave(path, **webp_settings(q, lossless))
        except Exception as exc:    # pyvips.Error; out of the except block before raising, see below
            said = str(exc)
        if said is not None:
            # libwebp gives up when its table of block modes passes 512 KB, which
            # lossy_max_pixels keeps ordinary pictures clear of; its own words are
            # only "unable to encode". (Raised here, outside the except block, so
            # the failed save isn't kept alive holding the file open.)
            if not lossless and "unable to encode" in said:
                raise ValueError("The WebP encoder gave up on this picture: it is too big or too detailed "
                                 "for lossy WebP. Tick Lossless, or use JPEG or AVIF, or save a smaller size.")
            raise RuntimeError(said)
    elif key == "avif":
        image.heifsave(path, **avif_settings(q, lossless))
    elif key == "png":
        image.pngsave(path, compression=PNG_LEVEL)
    elif key == "tiff":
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
    path = long_path(path)
    if key == "png":
        write_png(path, arr, icc=icc, ppi=ppi, threads=threads, level=PNG_LEVEL, cancel=cancel,
                  on_progress=on_progress)
        return
    if key == "tiff":
        import tifffile
        if on_progress is not None:
            on_progress(-1)
        # LZW makes data it can't compress up to 1.4 times bigger, so a classic
        # TIFF (4 GB at most) is only safe while the raw pixels are well under that.
        tifffile.imwrite(path, arr, photometric="rgb", compression="lzw", predictor=True,
                         rowsperstrip=tiff_strip_rows(w), maxworkers=threads,
                         iccprofile=bytes(icc) if icc else None,
                         resolution=(ppi, ppi), resolutionunit="INCH", metadata=None,
                         bigtiff=h * w * 3 > TIFF_CLASSIC_MAX)
        return
    if key == "fits":
        write_fits(path, arr, cancel=cancel, on_progress=on_progress)
        return
    if key == "jpeg":
        # On every core, rows read in place (see saver(): without dfv_core.dll
        # export_image has libvips write JPEGs, and this road, still correct,
        # would only have the standard Huffman tables).
        import jpeg_parallel
        settings = jpeg_parallel_settings(q, h * w)
        shown = [0.0]

        def report(percent):
            shown[0] = max(shown[0], percent)       # (never back, if it has to start again)
            if on_progress is not None:
                on_progress(shown[0])
        try:
            jpeg_parallel.encode(arr, path, icc=icc, ppi=ppi, threads=threads, cancel=cancel,
                                 on_progress=report, **settings)
        except (ValueError, MemoryError):
            # dfv_core.dll turned the optimised encode down (encode deletes what it
            # began): libjpeg-turbo's own strips, with the standard tables, need
            # nothing from it. Anything wrong with the pixels themselves is raised again.
            settings["optimize"] = False
            jpeg_parallel.encode(arr, path, icc=icc, ppi=ppi, threads=threads, cancel=cancel,
                                 on_progress=report, **settings)
        return
    if key in RAW_KEYS:
        write_raw(key, path, arr, ppi=ppi, cancel=cancel, on_progress=on_progress)
        return
    if on_progress is not None:
        on_progress(-1)             # these encoders report nothing until they finish
    arr = np.ascontiguousarray(arr)
    if key in ("jxl", "jp2", "jxr", "qoi"):
        import imagecodecs
        if key == "jxl":
            data = imagecodecs.jpegxl_encode(arr, numthreads=threads, **jxl_settings(q, lossless))
        elif key == "jp2":
            settings = jp2_settings(q, lossless, arr)
            data = imagecodecs.jpeg2k_encode(arr, codecformat="jp2", numthreads=threads, **settings)
            if settings.get("reversible") and h * w <= JP2_CHECK_MAX:
                # "Lossless" has to be true. This encoder has been caught getting it
                # silently wrong (see jp2_settings), so a file small enough to read
                # back quickly is compared with the pixels before it is kept.
                if cancel is not None and cancel.is_set():
                    raise Cancelled()
                back = imagecodecs.jpeg2k_decode(data, numthreads=threads)
                if back.shape != arr.shape or not np.array_equal(back, arr):
                    raise ValueError("The JPEG 2000 encoder made a file that doesn't read back as the same "
                                     "pixels, so nothing was saved. Save this picture as PNG, TIFF or "
                                     "lossless JPEG XL instead.")
        elif key == "jxr":
            settings = jxr_settings(q)
            if arr.shape[1] <= JXR_NARROW and settings["level"] <= 0.5:
                # At level 0.5 and below jxrlib subsamples the colour and overlaps two
                # levels, and then wants the picture at least two of its 16 px blocks
                # wide (it fails with no file, only a note on the console). A picture
                # this narrow is saved a step finer instead: its size hardly changes.
                settings["level"] = JXR_NARROW_LEVEL
            data = imagecodecs.jpegxr_encode(arr, resolution=(ppi, ppi), **settings)
        else:
            data = imagecodecs.qoi_encode(arr)
        if cancel is not None and cancel.is_set():
            raise Cancelled()
        with open(path, "wb") as fh:
            fh.write(data)
        return
    from PIL import Image
    image = Image.frombuffer("RGB", (w, h), arr, "raw", "RGB", 0, 1)
    if key == "gif":
        # (libvips' own GIF writer was tried: a decibel or two better, but 1.3
        # times slower on a 77-megapixel picture and no easier to stop.)
        image.save(path, "GIF")
    elif key == "pdf":
        image.save(path, "PDF", resolution=float(ppi), **pdf_settings(q))
    elif key == "ico":
        # Icons are square: centre the picture on a transparent 256 px tile.
        image.thumbnail((256, 256), Image.Resampling.LANCZOS)
        tile = Image.new("RGBA", (256, 256), (0, 0, 0, 0))
        tile.paste(image, ((256 - image.width) // 2, (256 - image.height) // 2))
        tile.save(path, "ICO", sizes=[(n, n) for n in (16, 24, 32, 48, 64, 128, 256)])
    else:
        raise ValueError(f"no saver for {fmt.label}")
