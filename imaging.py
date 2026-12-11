"""Image engine for Deep Field Viewer.

Loading: the picture is decoded straight into RAM as 8-bit RGB, together with
a pyramid of half-size copies for fast zooming. TIFF strips and tiles, FITS
and PNGs written by this app are decoded on every CPU core at once; so are
other PNGs and JPEGs with restart markers (every JPEG this app writes) when
dfv_core.dll is there. Other JPEGs, WebP, GIF and SVG stream through libvips,
as do PNGs too big to hold; everything else is decoded whole by the library
formats.py picks for it.

Saving: crops are resampled from the copy already in RAM, so a save never has
to read the file again, and are written in any format in formats.SAVE. The
resampling is done by dfv_core.dll (native.py) when the result fits in memory,
and by libvips otherwise. Images too big to hold in RAM are streamed from disk
by libvips instead.

The app works without dfv_core.dll, only slower: every use of it below sits
beside the libvips or numpy code that does the same job.
"""

import ctypes
import gc
import hashlib
import importlib.util
import io
import logging
import math
import mmap
import os
import re
import sys
import threading
import time
import traceback
from collections import deque
from concurrent.futures import ThreadPoolExecutor

os.environ.setdefault("OPENBLAS_NUM_THREADS", "1")    # before numpy: see formats.py
import numpy as np

import formats
import native
from formats import Cancelled
from previews import CACHE_DIR, PREVIEW_MAX, preview_cache_path   # noqa: F401  (decided there: see previews.py)


# Only numpy is needed to put most pictures on the screen, and the window is
# waiting for this module while it starts. libvips (pyvips), tifffile and
# Pillow's colour engine take about 50 ms between them to import, so each is
# left until a file or a save asks for it.

class _Later:
    """Stands in for a library until something is first asked of it; the
    library is imported then, and from then on the name is the module itself."""

    def __init__(self, name, load):
        self.__dict__.update(_name=name, _load=load)

    def __getattr__(self, attr):
        module = self._load()
        globals()[self._name] = module
        return getattr(module, attr)


# One plain import statement each, so that PyInstaller, which finds what to
# pack by reading the source, still sees all four.

def _import_pyvips():
    import pyvips
    return pyvips


def _import_tifffile():
    import tifffile
    return tifffile


def _import_image():
    from PIL import Image
    return Image


def _import_cms():
    from PIL import ImageCms
    return ImageCms


class _VipsCacheOff:
    """Switches libvips' operation cache off the moment pyvips is imported,
    whoever imports it first (formats.py does too). The cache would hand back
    an earlier load of a file with the same name (stale after the file is
    rewritten) and keep files open, which stops Windows deleting temp files.
    Every operation here is a one-off anyway.

    It is an import hook: asked for pyvips, it hands Python the usual loader
    wrapped in one that turns the cache off once the module has run."""

    _looking = False

    def __init__(self, loader):
        self._loader = loader

    def __getattr__(self, name):        # everything but exec_module is the real loader's business
        return getattr(self._loader, name)

    def exec_module(self, module):
        self._loader.exec_module(module)
        module.cache_set_max(0)

    @classmethod
    def find_spec(cls, name, path=None, target=None):
        if name != "pyvips" or cls._looking:
            return None
        cls._looking = True             # (the look-up below comes straight back here)
        try:
            spec = importlib.util.find_spec(name)
        finally:
            cls._looking = False
        if spec is not None and hasattr(spec.loader, "exec_module"):
            spec.loader = cls(spec.loader)
        return spec


if "pyvips" in sys.modules:             # something got there first: it is set up now
    import pyvips
    pyvips.cache_set_max(0)
else:
    if _VipsCacheOff not in sys.meta_path:
        sys.meta_path.insert(0, _VipsCacheOff)
    pyvips = _Later("pyvips", _import_pyvips)
tifffile = _Later("tifffile", _import_tifffile)
Image = _Later("Image", _import_image)
ImageCms = _Later("ImageCms", _import_cms)


def warm_up():
    """Import the libraries left for later, so that the first save or the next
    kind of file doesn't wait for them. For a background thread, once the
    first picture is on the screen."""
    for library in (pyvips, tifffile, Image, ImageCms):
        try:
            library.__name__
        except Exception:
            pass    # whatever is wrong with it is reported when it is really needed


# The zoom pyramid's inner loop, in Rust (the native folder builds dfv_core.dll).
# Without the DLL, OpenCV does the same job if it happens to be installed, and
# numpy if not.
_native_half = native.half if native.available else None
cv2 = None
if _native_half is None:
    try:
        import cv2
        cv2.setNumThreads(1)  # the loader already runs one task per core
    except ImportError:
        cv2 = None

BAND = 128                 # rows decoded per task; 2**MAX_LEVELS, so bands halve cleanly
MAX_LEVELS = 7
RAM_SHARE = 0.6             # most of the free memory an image may take
WORK_SHARE = 0.5            # most of what is then still free that the decoders may use while loading
SVG_MAX_SIDE = 32_767       # the drawing library's own limit; its memory grows with the canvas
SVG_SHARP_SIDE = 4000       # a smaller drawing is drawn enlarged until its long side is about this
PPI_MAX = 25_400_000        # a pixel per nanometre: the most libvips records, and inside PNG's and BMP's range
# Largest picture an export builds in memory, in bytes. None: as big as the free
# memory allows (RAM_SHARE of it, the encoder's own needs counted), which is what
# decides on every machine anyway; a fixed figure only turned down formats that
# have to be built whole (JPEG XL, BMP ...) on PCs with memory to spare.
IN_RAM_LIMIT = None
NATIVE_SHARE = 30           # percent of an export's progress given to dfv_core.dll's resampling; the encoder has the rest
PNG_DECODE_THREADS = 16    # the most dfv_core.dll's PNG decoder is given (its own default)


def png_decode_work(threads):
    """Bytes dfv_core.dll's PNG decoder holds while it works on `threads` threads
    (pieces of the stream unpacked ahead, and each thread's workings), with a
    margin. Measured on a 16000 x 14000 PNG that compresses 300 to 1, the
    worst kind (the less a file is compressed, the less is held): 3 MB on one
    thread (it streams), 142 MB on 4, 215 on 8, 313 on 16, 384 on 32. It
    does not grow with the picture."""
    if threads <= 1:
        return 16 << 20
    return min(40 * threads + 32, 180 + 10 * threads) << 20


def png_decode_threads(room):
    """How many threads dfv_core.dll's PNG decoder may use with `room` bytes to work in (1 at least)."""
    threads = min(PNG_DECODE_THREADS, worker_count())
    while threads > 1 and png_decode_work(threads) > room:
        threads -= 1
    return threads


def worker_count():
    # Leave a core or two for the window (and anything else running): 4 threads -> 3, 32 -> 28.
    cpus = os.cpu_count() or 4
    return max(2, min(32, cpus - max(1, cpus // 8)))


def available_ram():
    """Free physical memory in bytes."""
    class Status(ctypes.Structure):
        _fields_ = [("dwLength", ctypes.c_ulong), ("dwMemoryLoad", ctypes.c_ulong),
                    ("ullTotalPhys", ctypes.c_ulonglong), ("ullAvailPhys", ctypes.c_ulonglong),
                    ("ullTotalPageFile", ctypes.c_ulonglong), ("ullAvailPageFile", ctypes.c_ulonglong),
                    ("ullTotalVirtual", ctypes.c_ulonglong), ("ullAvailVirtual", ctypes.c_ulonglong),
                    ("ullAvailExtendedVirtual", ctypes.c_ulonglong)]
    status = Status()
    status.dwLength = ctypes.sizeof(Status)
    try:
        ctypes.windll.kernel32.GlobalMemoryStatusEx(ctypes.byref(status))
        return int(status.ullAvailPhys)
    except Exception:
        return 8 * 1024**3


def _size(count):
    """A number of bytes in words: "1.4 GB", "350 MB"."""
    return f"{count / 1024**3:.1f} GB" if count >= 1024**3 else f"{max(1, round(count / 1024**2)):,} MB"


# ---------------------------------------------------------------------------
# Colour profiles
# ---------------------------------------------------------------------------

def profile_name(data):
    """Human name of an ICC profile blob, or None when there is none."""
    if not data:
        return None
    try:
        prof = ImageCms.ImageCmsProfile(io.BytesIO(bytes(data)))
        return ImageCms.getProfileDescription(prof).strip() or "unnamed profile"
    except Exception:
        return "unreadable profile"


def profile_is_print_ready(name):
    """Print labs expect sRGB or Adobe RGB (1998) to be assigned."""
    if not name:
        return False
    low = name.lower()
    return "srgb" in low or "adobe rgb" in low


# Colours spread over the cube, dark ones included (where a plain 2.2 gamma and sRGB part ways).
_SRGB_PROBE = bytes([0, 0, 0, 255, 255, 255, 128, 128, 128, 200, 100, 50,
                     20, 200, 90, 40, 60, 220, 255, 0, 0, 0, 255, 255])
_srgb_checks = {}


def profile_is_srgb(data):
    """True when the profile behaves as sRGB: colours sent through it to sRGB stay put.

    The name can't tell: 'sRGB Linear' and 'sRGB-elle-V4-g10' are linear light,
    and monitor profiles are often called 'sRGB' something.
    """
    key = hashlib.sha1(bytes(data)).digest()
    if key not in _srgb_checks:
        try:
            to_srgb = ImageCms.buildTransform(ImageCms.ImageCmsProfile(io.BytesIO(bytes(data))),
                                              ImageCms.createProfile("sRGB"), "RGB", "RGB",
                                              ImageCms.Intent.RELATIVE_COLORIMETRIC)
            moved = ImageCms.applyTransform(Image.frombytes("RGB", (8, 1), _SRGB_PROBE), to_srgb).tobytes()
            _srgb_checks[key] = max(abs(a - b) for a, b in zip(moved, _SRGB_PROBE)) <= 2
        except Exception:   # unreadable, or not an RGB profile
            _srgb_checks[key] = False
    return _srgb_checks[key]


_SRGB_ICC = []


def srgb_profile_bytes():
    """LittleCMS's sRGB profile, made once with a fixed creation date: LittleCMS
    stamps the current second into it, so two saves of one picture differed."""
    if not _SRGB_ICC:
        data = bytearray(ImageCms.ImageCmsProfile(ImageCms.createProfile("sRGB")).tobytes())
        data[24:36] = b"".join(v.to_bytes(2, "big") for v in (2024, 1, 1, 0, 0, 0))   # (no profile ID to redo)
        _SRGB_ICC.append(bytes(data))
    return _SRGB_ICC[0]


def sane_ppi(ppi):
    """A resolution read from a file, or None when it is missing or a number no
    format could record (a damaged tag can claim billions of pixels per inch)."""
    try:
        return float(ppi) if 1 <= ppi <= PPI_MAX else None
    except TypeError:
        return None


# ---------------------------------------------------------------------------
# Loading
# ---------------------------------------------------------------------------

def _half(a):
    """Half-size copy of an (h, w, 3) uint8 array: each pixel the mean of a 2x2 block."""
    h, w = a.shape[0] & ~1, a.shape[1] & ~1
    if h == 0 or w == 0:
        return np.empty((h // 2, w // 2, a.shape[2]), np.uint8)
    # Each of these does the same arithmetic as the numpy lines at the end,
    # about ten times faster.
    if _native_half is not None:
        return _native_half(a)      # (a view into the picture goes in as it is, no copy)
    a = a[:h, :w]
    if cv2 is not None:
        return cv2.resize(a, (w // 2, h // 2), interpolation=cv2.INTER_AREA)
    s = a[0::2, 0::2].astype(np.uint16)
    s += a[0::2, 1::2]
    s += a[1::2, 0::2]
    s += a[1::2, 1::2]
    s += 2
    s >>= 2
    return s.astype(np.uint8)


_TIFF_MAGIC = (b"II*\0", b"MM\0*", b"II+\0", b"MM\0+")   # classic and BigTIFF, either byte order
# The TIFF compressions the libvips that ships with this app can read (found by
# trying each: it has no zstd, LZMA, JPEG 2000, JPEG XL, PNG, LERC or JPEG XR).
# By TIFF's own numbers, so that tifffile need not be imported to list them:
# none, CCITT RLE, T4 and T6, LZW, JPEG, Deflate (Adobe's number and the old one),
# PackBits, WebP.
_VIPS_TIFF = {1, 2, 3, 4, 5, 7, 8, 32946, 32773, 50001}


def _svg_geometry(path):
    """(width, height, scale) for an SVG drawing: its size in pixels as a web
    browser would give it (96 to the inch, so a 50 mm drawing is 189 px), and
    the whole number of times bigger it is drawn here. A drawing has no
    pixels of its own, and at its nominal size an icon would be a 24 px blur
    in a viewer made for looking closely: small drawings are drawn with a
    long side of about SVG_SHARP_SIDE px (never more than SVG_MAX_SIDE)."""
    # libvips takes a drawing's "px" for points (72 to the inch) and scales by
    # dpi / 72, so the browser's size is 96 dpi at three quarters. No rendering yet.
    path = long_path(path)
    nominal = pyvips.Image.svgload(path, dpi=96, scale=0.75, unlimited=True)
    long_side = max(nominal.width, nominal.height, 1)
    scale = max(1, min(-(-SVG_SHARP_SIDE // long_side), SVG_MAX_SIDE // long_side))
    if scale > 1 and not formats.svg_has_size(path):
        scale = 1       # the drawing library would enlarge the canvas of such a file, and not what is on it
    return nominal.width, nominal.height, scale


def _vips_open(path, strict=True, **options):
    """Open a file with libvips so that damage is an error. Left to itself
    (strict=False) it only logs a warning and hands back black wherever it
    could not decode. TIFFs are opened without its 50 MB cap on one strip,
    which any large picture saved as a single strip is over. SVG drawings are
    opened by name: libvips looks for "<svg" only in a file's first kilobyte,
    and many have a longer preamble (a licence, a DOCTYPE with entities)."""
    options["fail_on"] = "error" if strict else "none"
    path = long_path(path)
    with open(path, "rb") as fh:
        head = fh.read(formats.HEAD_BYTES)
    if head[:4] in _TIFF_MAGIC:
        options["unlimited"] = True
    elif formats.looks_svg(path, head):
        scale = _svg_geometry(path)[2]
        return pyvips.Image.svgload(path, dpi=96, scale=0.75 * scale, unlimited=True, **options)
    return _decoded(pyvips.Image.new_from_file(path, **options))


def _decoded(img):
    """A libvips image whose pixels are packed in one of its codings (8-bit Lab
    TIFFs arrive as LabQ, Radiance files as RGBE) unpacked into plain bands,
    so that its band count, format and alpha mean what they say: LabQ's four
    bytes are not colour and alpha. Plain images come back as they are."""
    if img.coding == "labq":
        return img.LabQ2Lab()
    if img.coding == "rad":
        return img.rad2float()
    return img


def _to_srgb8(img):
    """Any libvips image as 3-band 8-bit, transparency laid on the page colour."""
    img = _decoded(img)
    if img.hasalpha():
        # The page in the image's own numbers: 16-bit pictures count to 65,535, linear floats to 1.
        top = {"rgb16": 257, "grey16": 257, "scrgb": 1 / 255}.get(img.interpretation, 1)
        img = img.flatten(background=[c * top for c in formats.PAGE])
    if img.bands != 3 or img.format != "uchar":
        try:
            img = img.colourspace("srgb")
        except pyvips.Error:
            pass
    if img.format != "uchar":
        img = img.cast("uchar")
    if img.bands > 3:
        img = img.extract_band(0, n=3)
    elif img.bands < 3:
        img = img.extract_band(0).bandjoin([img.extract_band(0)] * 2)
    return img


_VIPS_BYTES = {"uchar": 1, "char": 1, "ushort": 2, "short": 2, "uint": 4, "int": 4, "float": 4,
               "complex": 8, "double": 8, "dpcomplex": 16}
_CONVERT_ROWS = 16      # rows libvips converts at a time in _srgb8_rows


def _vips_decode_memory(img):
    """Bytes libvips holds while it reads this file (an image just opened, not
    yet read), beyond the few rows a streaming decoder keeps: some decoders
    unpack the whole picture before handing over its first row. Per stored
    pixel, as measured with libvips 8.18 on a 10800 x 7200 picture: WebP 8
    (libwebp's RGBA picture and its workings), a progressive JPEG 7 at 4:4:4
    (libjpeg's coefficients, 2 bytes a sample), an interlaced PNG 3 (the
    picture), a GIF 7 (the frame and the canvas it is drawn on)."""
    loader = img.get("vips-loader") if img.get_typeof("vips-loader") else ""
    pixels = img.width * img.height
    interlaced = img.get_typeof("interlaced") and img.get("interlaced")
    sample = img.bands * _VIPS_BYTES.get(img.format, 1)
    if loader.startswith("webp"):
        return pixels * 8
    if loader.startswith("gif"):
        return pixels * 15 // 2
    if loader.startswith("jpeg") and interlaced:
        chroma = img.get("jpeg-chroma-subsample") if img.get_typeof("jpeg-chroma-subsample") else "4:4:4"
        share = {"4:2:0": 0.5, "4:2:2": 1.0, "4:4:0": 1.0, "4:1:1": 0.5}.get(chroma, img.bands - 1)
        return int(pixels * (2 * (1 + share) + 1))
    if (loader.startswith("png") and interlaced) or loader.startswith("heif"):
        return pixels * (sample + 1)
    return 0


def _srgb8_rows(raw, rows, width, kind):
    """A band of rows fetched from libvips as an (rows, width, 3) uint8 array.

    kind None: the rows are 8-bit sRGB already. Otherwise (width, bands,
    format, interpretation, profile) of the image they came from: they are
    brought to 8-bit sRGB by _to_srgb8, exactly as the whole image would be
    (every step of it works pixel by pixel), on the calling thread."""
    if kind is None:
        return np.frombuffer(raw, np.uint8).reshape(rows, width, 3)
    width, bands, fmt, interpretation, icc = kind
    band = pyvips.Image.new_from_memory(raw, width, rows, bands, fmt).copy(interpretation=interpretation)
    if icc:
        band.set_type(pyvips.GValue.blob_type, "icc-profile-data", icc)
    # A region evaluates on this thread, without starting libvips' own pool for a
    # few rows; and a few rows at a time, as libvips' colour steps work in floats
    # (a profile's conversion holds three or four float copies of what it is given).
    region = pyvips.Region.new(_to_srgb8(band))
    out = np.empty((rows, width, 3), np.uint8)
    for y in range(0, rows, _CONVERT_ROWS):
        n = min(_CONVERT_ROWS, rows - y)
        out[y:y + n] = np.frombuffer(region.fetch(0, y, width, n), np.uint8).reshape(n, width, 3)
    return out


def _forget_frames(exc):
    """Empty the stack frames an exception (and whatever led to it) still holds,
    so the buffers and file mappings its code was working on are released now."""
    seen = set()
    while exc is not None and id(exc) not in seen:
        seen.add(id(exc))
        traceback.clear_frames(exc.__traceback__)
        exc = exc.__cause__ or exc.__context__


def _tiff_data_end(page):
    """The byte in its file where a TIFF page's pixel data ends, going by the
    strips or tiles it lists. More than the file's size: the file was cut short."""
    count = min(len(page.dataoffsets), len(page.databytecounts))
    if not count:
        return 0
    # As floats: a damaged tag can claim sizes whose sum no 64-bit whole number holds.
    starts = np.array(page.dataoffsets[:count], np.float64)
    sizes = np.array(page.databytecounts[:count], np.float64)
    if (page.compression == tifffile.COMPRESSION.NONE and not page.is_tiled and page.rowsperstrip
            and page.bitspersample % 8 == 0):
        # An uncompressed strip is as long as its rows, whatever the tag says
        # (old programs wrote the full strip size for a short last strip too).
        per_row = page.imagewidth * page.bitspersample // 8
        if page.planarconfig == tifffile.PLANARCONFIG.CONTIG:
            per_row *= page.samplesperpixel
        strips = -(-page.imagelength // page.rowsperstrip)      # in each plane
        rows = np.minimum(page.rowsperstrip, page.imagelength - np.arange(count) % strips * page.rowsperstrip)
        sizes = np.minimum(sizes, rows * float(per_row))
    return int(np.max(np.where(sizes > 0, starts + sizes, 0)))


def _high_bytes(a):
    """The top byte of every 16-bit sample: the picture at 8 bits, with no arithmetic
    and (unless the samples are scattered in memory, as planes stored apart are) no copy."""
    return np.ascontiguousarray(a).view(np.uint8)[..., (1 if a.dtype.str.startswith("<") else 0)::2]


def _tiff_pixels(dtype, depth, samples, colours, alpha, premultiplied, stretch):
    """A function bringing decoded TIFF rows (rows, columns, samples) to what goes
    into the picture: 8 bits, the colour channels only (a lone grey channel
    spreads over red, green and blue as it is written), laid on the page colour
    where there is alpha. None when the rows are the picture already.

    alpha: index of the alpha sample, or None; other samples past the colour
           ones (a saved selection, infrared, depth) are not transparency and
           are left out
    stretch: for floats and wide whole numbers, formats.tiff_stretch's function
    """
    plain = dtype == np.uint8 and depth == 8
    if plain and samples == colours == 3 and alpha is None:
        return None
    wanted = colours + (alpha is not None)
    pick = slice(0, wanted) if alpha in (None, colours) else list(range(colours)) + [alpha]

    def convert(rows):
        rows = rows[:, :, pick]
        if stretch is not None:
            colour = stretch(rows[:, :, :colours])
            if alpha is None:
                return colour
            # Alpha in such a file: 0..1 in floats, the type's whole range in whole numbers.
            top = 1.0 if dtype.kind == "f" else float(np.iinfo(dtype).max)
            cover = np.clip(np.nan_to_num(rows[:, :, colours:].astype(np.float64)) * (255 / top) + 0.5, 0, 255)
            rows = np.concatenate([colour, cover.astype(np.uint8)], 2)
        elif dtype == np.uint16 and depth == 16:
            rows = _high_bytes(rows)
        elif not plain:     # 2, 4, 10, 12 ... bits: scaled up to the full range
            return formats.to_rgb8(rows, depth, premultiplied)[0]
        return rows if alpha is None else formats.to_rgb8(rows, None, premultiplied)[0]
    return convert


def _vips_shows(path):
    """Whether libvips, streaming a file from disk, gives the picture the loader
    shows. Not so for some TIFFs (see ImageStore._tiff_facts)."""
    probe = ImageStore(path)
    with open(probe.file, "rb") as fh:
        if fh.read(4) not in _TIFF_MAGIC:
            return True
    try:
        with tifffile.TiffFile(probe.file) as tif:
            probe._tiff_facts(tif)
    except formats.Damaged:
        raise
    except Exception:
        pass    # libvips will say what is wrong with it
    return probe._vips_ok


_upright = formats.upright      # pixels stored sideways or mirrored, turned the right way up
long_path = formats.long_path   # the name a library opens a file by (works past 260 characters)


class _VipsWarnings(logging.Handler):
    """What libvips complains of while one thread reads a file. Its warnings
    (a checksum that is wrong, data that ends early) go to the "pyvips" log
    and nowhere else; here they are kept for the loader that caused them."""

    def __init__(self):
        super().__init__(logging.WARNING)
        self.thread = threading.get_ident()
        self.said = []

    def emit(self, record):
        if threading.get_ident() == self.thread:
            self.said.append(record.getMessage())

    def __enter__(self):
        logging.getLogger("pyvips").addHandler(self)
        return self

    def __exit__(self, *exc):
        logging.getLogger("pyvips").removeHandler(self)


class _LogHeard(logging.Handler):
    """The messages a library's log gets that match `pattern`, while in a with
    block (from any thread: a library's own workers log too)."""

    def __init__(self, name, pattern):
        super().__init__(logging.DEBUG)
        self.logger, self.pattern, self.said = logging.getLogger(name), re.compile(pattern, re.IGNORECASE), []

    def emit(self, record):
        message = record.getMessage()
        if self.pattern.search(message):
            self.said.append(message)

    def __enter__(self):
        self.logger.addHandler(self)
        return self

    def __exit__(self, *exc):
        self.logger.removeHandler(self)


class _RawRows:
    """Rows of an uncompressed picture stored as one run of plain numbers (see
    ImageStore._tiff_plan), read with plain file reads, one handle a thread,
    straight into the rows they are asked for when no conversion is needed.

    Not a memory map: Windows takes about as long to let go of a mapping of a
    file that has been read through as it took to read it (a 2 GB TIFF: 0.2 to
    0.3 s more), and the file has to be let go before the load is done."""

    def __init__(self, path, dtype, offset, shape, convert):
        self.path, self.dtype, self.offset, self.convert = path, dtype, offset, convert
        self.width, self.samples = shape[1], shape[2]
        self.row_bytes = shape[1] * shape[2] * dtype.itemsize
        self._local, self._handles, self._lock = threading.local(), [], threading.Lock()

    def _read(self, into, y0):
        """Fill `into` (a flat uint8 array) from row y0 on."""
        fh = getattr(self._local, "fh", None)
        if fh is None:
            fh = open(self.path, "rb", buffering=0)
            with self._lock:
                self._handles.append(fh)
            self._local.fh = fh
        fh.seek(self.offset + y0 * self.row_bytes)
        view, got = memoryview(into), 0
        try:
            while got < into.size:
                n = fh.readinto(view[got:])
                if not n:
                    raise formats.Damaged(
                        "This TIFF file is incomplete: it ends before the last of its rows, so it was cut "
                        "short while being saved, copied or downloaded. Get a fresh copy of the file.")
                got += n
        finally:
            view.release()

    def __call__(self, target, y0, y1):
        if self.convert is None and target.flags.c_contiguous:     # 8-bit RGB: the file's bytes are the picture
            self._read(target.reshape(-1), y0)
            return
        rows = np.empty((y1 - y0, self.width, self.samples), self.dtype)
        self._read(rows.reshape(-1).view(np.uint8), y0)
        target[...] = rows if self.convert is None else self.convert(rows)

    def close(self):
        with self._lock:
            for fh in self._handles:
                fh.close()
            self._handles.clear()


class _Cancelled:
    """A store's `cancelled` flag, looked at the way dfv_core.dll looks at a threading.Event."""

    def __init__(self, store):
        self.store = store

    def is_set(self):
        return self.store.cancelled


def _vips_words(text):
    """The last thing libvips said in an error or a warning, without the names
    of its own parts and of the file in front."""
    lines = [line.strip() for line in str(text).splitlines()]
    lines = [line for line in lines if line and not re.fullmatch(r"\(?[\d.]+\)?", line)]     # (an error number alone)
    line = lines[-1] if lines else ""
    line = re.sub(r"^(?:[A-Za-z]:)?[^:]*[\\/][^:]*:\s*", "", line)             # "C:\folder\file.png: "
    return re.sub(r"^(?:VIPS|Vips\w+|\w+load\w*|\w+2vips|vips2\w+|\w+_\w+|heif|webp|jxl):\s*", "", line).strip()


# What libvips says of a file it understands but can't decode. Anything else it
# says while failing is damage.
_NOT_DAMAGE = ("unsupported", "not supported", "not been built in", "not built")
_VIPS_KINDS = ("jpeg", "png", "gif", "webp")    # what libvips reads here, as formats.identify names them
DAMAGED_PART = ("This file is damaged or incomplete: part of the picture is missing or wrong. "
                "Get a fresh copy of the file if you can.")
DAMAGED_READ = ("This file is slightly damaged ({said}), but the whole picture could still be read. "
                "Get a fresh copy of the file if anything looks wrong.")
# What libvips passes on from libjpeg that says nothing about the pixels: its own
# count of warnings, and libjpeg's notes on headers that are odd but harmless
# (an unknown JFIF version, a progression or scan header a little out of the
# rules, a broken colour profile marker, padding before the end marker).
_HARMLESS = re.compile(r"read gave \d+ warnings|Invalid SOS parameters|unknown JFIF revision|Unknown Adobe color "
                       r"transform|Inconsistent progression sequence|bad ICC marker|too many scanlines|"
                       r"extraneous bytes before marker 0xd9", re.IGNORECASE)
# ... and what says that rows were drawn from data that is missing or wrong.
_LOST = re.compile(r"Corrupt JPEG data|Premature end of JPEG", re.IGNORECASE)


class ImageStore:
    """An image held in RAM: levels[k] is the picture at 1/2**k scale.

    Opening returns at once; the pixels arrive on background threads. `version`
    goes up as bands land, `done` is set when loading has finished (check
    `error`), and `band_done[b]` says whether rows b*band_h.. are in place.
    """

    def __init__(self, path):
        self.path = formats.short_path(os.path.abspath(path))   # as the user knows it: shown, compared
        self.file = long_path(self.path)    # what every library is given to open it by
        self.width = self.height = 0
        self.icc = None
        self._profile = (None, None)    # (the profile it was read from, its name): see `profile`
        self.grey = False        # the file has one colour channel (held here as R = G = B)
        self.bits = 8             # bits per sample in the file (it is shown and saved as 8)
        self.ppi = None           # resolution the file records, when it does
        self.streamable = False   # libvips can read the file again, piece by piece
        self.levels = []
        self.top = 0              # sharpest level held; 0 = full resolution
        self.band_h = BAND
        self.band_done = np.zeros(0, bool)
        self.done = threading.Event()
        self.error = None
        self.cancelled = False
        self.version = 0
        self.load_seconds = None
        self.how = ""             # how it was loaded, for the status line
        # None, or one or two plain sentences for the user: the file is damaged
        # or incomplete, and what is shown may not be the whole picture. It can
        # be set at any time until `done` is.
        self.warning = None
        self._lock = threading.Lock()
        self._bands_left = 0
        self._vips_ok = True      # libvips would show this file as it should look

    # -- opening -------------------------------------------------------------

    def _first_look(self):
        """The file's first bytes. A file that is missing, locked or empty is
        refused here, in plain words, before any reader has its own say."""
        try:
            with open(self.file, "rb") as fh:
                head = fh.read(formats.HEAD_BYTES)
        except FileNotFoundError:
            raise FileNotFoundError("This file is no longer there. It may have been moved, renamed or "
                                    "deleted, or its drive unplugged.") from None
        except PermissionError:
            if os.path.isdir(self.file):
                raise ValueError("This is a folder, not a picture.") from None
            raise PermissionError("This file can't be read just now: another program has it open and "
                                  "isn't sharing it, or you don't have permission to read it. Close it "
                                  "in the other program (or wait until that has finished saving) and "
                                  "try again.") from None
        except OSError as exc:
            raise OSError(f"Windows couldn't read this file ({exc.strerror or exc}). Check that its "
                          "drive is connected and try again.") from None
        if not head:
            raise formats.Damaged("This file is empty (0 bytes): there is no picture in it. It was "
                                  "probably not saved or copied completely, so get a fresh copy.")
        return head

    @classmethod
    def open(cls, path, workers=None, ram=None):
        """Read the header, reserve memory and start loading in the background.

        Formats that can only be decoded whole (JPEG XL, JPEG 2000, PSD ...)
        are decoded here, before this returns: call it off the UI thread.
        """
        self = cls(path)
        workers = workers or worker_count()
        ram = ram if ram is not None else available_ram()
        self._first_look()
        # What the file is, by its contents: the name decides only what they can't.
        kind = formats.identify(self.file)
        is_tiff = kind == "tiff"
        if kind in ("png", "apng"):
            claim = formats.png_size_impossible(self.file)
            if claim:
                raise formats.Damaged(f"The file says the picture is {claim[0]:,} x {claim[1]:,} px, but "
                                      "the file is far too small to hold that many pixels. It is damaged "
                                      "or only partly downloaded: get a fresh copy of it.")
        order = [lambda: self._plan_tiff(workers, ram), self._plan_png,
                 lambda: self._plan_fits(workers, ram), lambda: self._plan_jpeg(kind),
                 lambda: self._plan_any_png(kind), self._plan_vips,
                 lambda: self._plan_array(workers, ram, kind)]
        if is_tiff:
            order.insert(6, lambda: self._plan_whole_tiff(workers, ram))
        if kind in formats.READERS and kind not in _VIPS_KINDS and not is_tiff:
            # Decoded whole by formats.py: libvips would fail on these, take several
            # times longer, or show the small preview inside a camera RAW as the photo.
            order.insert(0, order.pop())
        elif kind in _VIPS_KINDS:
            # A file libvips should read but won't, and nothing else will either:
            # show what there is of it, with a warning, rather than nothing.
            order.append(lambda: self._plan_vips(strict=False))
        plan, problems = None, []
        for planner in order:
            try:
                plan = planner()
            except Exception as exc:
                # Keep the reason, not the reader's stack: its frames hold the file
                # open (libvips, Pillow), and through this list would hold this
                # store too, until the garbage collector next came round.
                _forget_frames(exc)
                if isinstance(exc, (MemoryError, formats.Damaged)) or getattr(exc, "final", False):
                    raise               # no other reader would do better
                problems.append(exc.with_traceback(None))
            if plan is not None:
                break
        if plan is None:
            # "No room for it" says the most. Then the plain reason formats.py gives,
            # with what libvips said of the file (when it knew what it was) put
            # first among the readers' own words.
            error = next((p for p in problems if isinstance(p, formats.TooBig)), None)
            if error is None:
                error = next((p for p in problems if isinstance(p, formats.Unreadable)), None)
                said = [_vips_words(p) for p in problems if isinstance(p, pyvips.Error)]
                said = [f"libvips: {line}" for line in dict.fromkeys(said)
                        if line and "not a known file format" not in line]
                if error is not None and said:
                    error = formats.Unreadable(error.reason, said + error.said)
            error = error or next((p for p in problems if isinstance(p, ValueError)), None) or problems[0]
            if is_tiff and not isinstance(error, formats.TooBig):
                # Every reader has turned down a file that starts like a TIFF.
                note = next((str(p).strip().splitlines()[0][:160] for p in problems if str(p).strip()), "")
                error = formats.Damaged(
                    "This TIFF file can't be opened: it is damaged, or it has not been completely "
                    "saved or copied yet. If another program is still writing it, wait for that to "
                    "finish and try again; otherwise get a fresh copy of the file."
                    + (f"\n(What the reader said: {note})" if note else ""))
            try:
                raise error
            finally:
                del error, problems     # or the error would hold this frame, and the frame the error
        try:
            if self.width < 1 or self.height < 1:
                raise ValueError("The file says the picture has no pixels, so there is nothing "
                                 "to show. It is probably damaged.")
            self._allocate(ram, plan.get("pixels"))
            if plan["kind"] == "png_any":
                # dfv_core.dll decodes into the full-size picture and nothing else:
                # without it, libvips reads the PNG a few rows at a time. Its own
                # working memory grows with the threads it unpacks on, so it gets
                # as many as there is room for (one needs next to nothing).
                if self.top > 0:
                    plan = self._to_vips(plan, ram)
                else:
                    plan["threads"] = png_decode_threads((ram - self.nbytes) * WORK_SHARE)
            elif plan["kind"] in ("tiff", "png", "raw", "fits", "jpeg"):
                # Each worker needs room of its own while loading: what the decoder
                # hands back and, when the full-size picture isn't held, a band to
                # put it in. Run only as many workers as there is room for.
                band = self.band_h * self.width * 3 if self.top > 0 else 0
                room = (ram - self.nbytes) * WORK_SHARE
                fit = int(room // max(1, band + plan.get("scratch", 0)))
                if self.top > 0 and plan["kind"] != "fits" and (plan.get("by_rows") or fit < 1):
                    # Strips of any height are written straight into the full-size
                    # picture, which isn't held here, and a single band may be more
                    # than there is room for: libvips reads a few rows at a time.
                    plan = self._to_vips(plan, ram)
                else:
                    workers = max(1, min(workers, fit))
            hold = ram      # the memory the levels are sized against
            if plan["kind"] == "vips" and plan.get("scratch"):
                # This libvips decoder unpacks the whole picture before it hands over
                # a row: that copy and the levels together get the share of memory
                # any whole-file decoder gets (formats._check_room). When they
                # don't fit, the levels are held smaller, as for any picture too
                # big to hold; when even the smallest leaves too little, no luck.
                share = ram * RAM_SHARE
                if self.nbytes + plan["scratch"] > share:
                    hold = ram - plan["scratch"] / RAM_SHARE
                    self._allocate(hold)
                    if self.nbytes + plan["scratch"] > share:
                        raise formats.TooBig(
                            f"This picture is {self.width:,} x {self.height:,} px, and its kind of file has "
                            f"to be unpacked whole to be read, which takes about {_size(plan['scratch'])} of "
                            f"memory, but only {_size(max(0, share - self.nbytes))} can be spared. Close "
                            "other programs to free memory, or convert the picture to TIFF or PNG and open that.")
        except BaseException:
            if plan.get("tif") is not None:
                plan["tif"].close()
            raise
        if plan.get("turn", 1) != 1 and self.top > 0:
            # Turning it upright needs the whole picture in memory: show it as stored.
            if plan["turn"] >= 5:
                self.width, self.height = self.height, self.width
            plan["turn"] = 1
            self._allocate(hold)
        self._work_room = (ram - self.nbytes) * WORK_SHARE     # what the loader's helpers may hold at once
        threading.Thread(target=self._load, args=(plan, workers), daemon=True).start()
        return self

    @property
    def profile(self):
        """Human name of the embedded colour profile, or None when there is none.
        Read when first asked for: naming a profile takes Pillow's colour
        engine, which nothing on the way to the screen needs."""
        icc, name = self._profile
        if icc is not self.icc:
            icc, name = self.icc, profile_name(self.icc)
            self._profile = (icc, name)
        return name

    def _tiff_facts(self, tif):
        """What each TIFF reader here needs to know about the first page, read
        into this store. Returns (page, colour channels, index of the alpha
        sample or None, whether that alpha is premultiplied, orientation 1-8)."""
        page = tif.pages[0]
        self.height, self.width = int(page.imagelength), int(page.imagewidth)
        # The file's real depth: 10 or 12 bits arrive inside 16-bit numbers, 2 or 4 inside 8.
        self.bits = int(page.bitspersample)
        tag = page.tags.get("InterColorProfile")
        self.icc = bytes(tag.value) if tag is not None else None
        try:
            # TIFF 6.0: a resolution with no unit recorded is per inch.
            unit = page.tags["ResolutionUnit"].value if "ResolutionUnit" in page.tags else 2
            xres = page.tags["XResolution"].value
            self.ppi = sane_ppi(xres[0] / xres[1] * {2: 1.0, 3: 2.54}[int(unit)])
        except Exception:
            self.ppi = None
        end, size = _tiff_data_end(page), os.path.getsize(self.file)
        if end > size:
            raise formats.incomplete("TIFF", size, end)
        kind = tifffile.PHOTOMETRIC
        colours = {kind.RGB: 3, kind.YCBCR: 3, kind.SEPARATED: 4}.get(page.photometric, 1)
        self.grey = colours == 1 and page.photometric != kind.PALETTE
        # ExtraSamples says what each sample past the colour ones is: 2 is alpha,
        # 1 alpha already multiplied into the colour ("associated"). Anything
        # else is not transparency.
        extra = [int(e) for e in page.extrasamples]
        alpha = next((colours + i for i, e in enumerate(extra) if e in (1, 2)), None)
        premultiplied = alpha is not None and extra[alpha - colours] == 1
        # libvips can't decode some files at all, and shows others differently
        # from the readers here: it clips floats and wide numbers instead of
        # finding their range, and takes any fourth sample for transparency.
        samples, dtype = page.samplesperpixel, page.dtype
        ours = page.photometric in (kind.RGB, kind.MINISBLACK) and dtype is not None and dtype.kind in "uif"
        self._vips_ok = (
            page.compression in _VIPS_TIFF
            and self.bits in (1, 2, 4, 8, 16, 32, 64)      # (10, 12 and 14 bits are beyond it as well)
            and not (page.is_tiled and samples > 1 and page.planarconfig != tifffile.PLANARCONFIG.CONTIG)
            and not (ours and (dtype not in (np.uint8, np.uint16)
                               or (samples > colours and (alpha, samples) != (colours, colours + 1)))))
        turn = page.tags.get("Orientation")
        turn = int(turn.value) if turn is not None else 1
        return page, colours, alpha, premultiplied, turn if 2 <= turn <= 8 else 1

    def _plan_tiff(self, workers, ram):
        """A parallel plan for a grey or RGB TIFF, or None when the picture has to
        come from libvips or from tifffile whole (see _plan_whole_tiff)."""
        try:
            with open(self.file, "rb") as fh:
                if fh.read(2) not in (b"II", b"MM", b"EP"):
                    return None     # what tifffile itself would turn down: no need to import it to hear that
            tif = tifffile.TiffFile(self.file)
        except Exception:
            return None
        plan = None
        try:
            plan = self._tiff_plan(tif, workers)
        except (MemoryError, formats.Damaged):
            raise
        except Exception:
            plan = None      # nothing this reader can use: the next one will say what is wrong
        finally:
            if plan is None or plan.get("tif") is None:
                tif.close()
        return plan

    def _tiff_plan(self, tif, workers):
        page, colours, alpha, premultiplied, turn = self._tiff_facts(tif)
        samples, dtype = page.samplesperpixel, page.dtype
        kind = tifffile.PHOTOMETRIC
        simple = (page.photometric in (kind.RGB, kind.MINISBLACK) and dtype is not None
                  and dtype.kind in "uif" and samples >= colours and len(page.shape) in (2, 3))
        wide = simple and dtype not in (np.uint8, np.uint16)   # floats, 32- and 64-bit, signed numbers
        planar = samples > 1 and page.planarconfig != tifffile.PLANARCONFIG.CONTIG
        if not simple or planar or turn != 1:
            return None
        self.streamable = self._vips_ok     # whether a later save may read the file through libvips
        height, width = self.height, self.width
        compression = page.compression.name.replace("ADOBE_", "").replace("NONE", "uncompressed").lower()
        depth = "" if self.bits == 8 else f"{self.bits}-bit float " if dtype.kind == "f" else f"{self.bits}-bit "

        def pixels(sample):
            stretch = formats.tiff_stretch(sample(), dtype) if wide else None
            return _tiff_pixels(dtype, self.bits, samples, colours, alpha, premultiplied, stretch)

        if (page.compression == tifffile.COMPRESSION.NONE and not page.is_tiled and page.predictor == 1
                and self.bits == dtype.itemsize * 8 and page.is_contiguous):
            # Stored as plain numbers in one run: mapped straight from the file,
            # whatever the height of its strips.
            mapping = (dtype.newbyteorder(tif.byteorder), page.dataoffsets[0], (height, width, samples))
            need = mapping[1] + height * width * samples * dtype.itemsize
            if need > os.path.getsize(self.file):
                raise formats.incomplete("TIFF", os.path.getsize(self.file), need)

            def sample():
                step = max(1, int(math.sqrt(height * width * colours / 2_000_000)))
                return np.array(np.memmap(self.file, mapping[0], "r", mapping[1], mapping[2])[::step, ::step, :colours])

            self.band_h = BAND
            self.how = "uncompressed TIFF" if self.bits == 8 else f"{depth}uncompressed TIFF"
            # A worker's own share: nothing for 8 bits, a band's floats and their workings otherwise.
            convert = pixels(sample)
            return {"kind": "raw", "mapping": mapping, "convert": convert,
                    "scratch": 0 if convert is None else BAND * width * max(samples, 3) * (24 if wide else 4)}

        seg_h = page.tilelength if page.is_tiled else min(page.rowsperstrip, height)
        # Every strip (or tile) the height calls for must be listed. A file that
        # claims more rows than it has strips for is damaged or hostile (a few
        # bytes can claim billions of rows, one task per band): leave it to libvips.
        across = -(-width // page.tilewidth) if page.is_tiled else 1
        if min(len(page.dataoffsets), len(page.databytecounts)) < -(-height // seg_h) * across:
            return None
        band_h = math.lcm(seg_h, BAND)
        by_rows = band_h > 4096
        if by_rows:
            # Strips (or tile rows) whose height shares no handy multiple with
            # the pyramid's bands are decoded one task each, and a band's
            # pyramid is built once every strip touching it has landed.
            if seg_h > 4096:
                return None   # e.g. one giant compressed strip: nothing to run in parallel
            band_h = BAND
        listed = [i for i, n in enumerate(page.databytecounts) if n]

        def decoded(i):
            """Strip or tile i, cut to the part inside the picture: (rows, columns, samples)."""
            with open(self.file, "rb") as fh:
                start = page.dataoffsets[i]
                # read(n) reserves n bytes up front, and the tag can claim far
                # more than the file holds.
                room = max(0, os.fstat(fh.fileno()).st_size - start)
                fh.seek(start)
                seg, (_, _, y, x, _), shape = page.decode(fh.read(min(page.databytecounts[i], room)), i)
            if seg is None:
                return np.empty((0, 0, samples), dtype)
            return seg.reshape(shape[-3], shape[-2], shape[-1])[:height - y, :width - x]

        def sample():
            """Values from up to 64 strips or tiles spread evenly over the picture
            (a compressed file can't be dipped into any more finely)."""
            few = sorted({listed[round(k * (len(listed) - 1) / 63)] for k in range(64)}) if listed else []

            def some(i):
                seg = decoded(i)[:, :, :colours].reshape(-1, colours)
                return np.array(seg[::max(1, len(few) * len(seg) * colours // 2_000_000)], np.float64).ravel()
            with ThreadPoolExecutor(max(1, min(workers, len(few)))) as pool:
                return np.concatenate(list(pool.map(some, few)) or [np.empty(0)])

        convert = pixels(sample)
        if listed and not wide:
            decoded(listed[0])   # make sure this build can decode the compression before committing to it
        self.band_h = band_h
        self.how = f"{depth}{compression} TIFF"
        # Memory one worker needs beyond the picture itself: a decoded strip or
        # tile, and what bringing it to 8-bit RGB takes on top (floats most of all).
        piece = seg_h * (page.tilewidth if page.is_tiled else width) * samples * dtype.itemsize
        return {"kind": "tiff", "tif": tif, "page": page, "seg_h": seg_h, "convert": convert,
                "by_rows": by_rows, "scratch": piece * (1 if convert is None else 4 if wide else 2)}

    def _plan_whole_tiff(self, workers, ram):
        """The last word on TIFFs: tifffile decodes the whole first page in one go,
        whatever its layout (planes stored apart in tiles, pictures stored
        sideways, every compression imagecodecs knows), and the finished
        pixels come back with the plan. Needs room for the decoded page."""
        with tifffile.TiffFile(self.file) as tif:
            page, colours, alpha, premultiplied, turn = self._tiff_facts(tif)
            kind, samples, dtype = tifffile.PHOTOMETRIC, page.samplesperpixel, page.dtype
            if dtype is None or samples < colours or page.photometric not in (
                    kind.RGB, kind.MINISBLACK, kind.MINISWHITE, kind.PALETTE, kind.SEPARATED, kind.YCBCR):
                raise ValueError("this TIFF's colour model is not one tifffile's pixels can be shown from")
            height, width = self.height, self.width
            # Every strip or tile the size calls for must be listed: tifffile would
            # pad the missing ones with black (a few bytes can claim millions of rows).
            needed = int(np.prod(page.chunked))
            listed = min(len(page.dataoffsets), len(page.databytecounts))
            if listed < needed:
                raise formats.Damaged(
                    f"This TIFF file is damaged or incomplete: it says the picture is {width:,} x {height:,} px, "
                    f"but it lists the data of only {listed:,} of the {needed:,} pieces a picture that size is "
                    "stored in. Get a fresh copy of the file.")
            formats._check_room(width, height, samples * dtype.itemsize, ram * RAM_SHARE, "TIFF")
            # As (rows, columns, samples), whichever way round the file keeps them. A strip
            # or tile that decodes to less than its share (cut short, or its size lied
            # about) is padded with black by tifffile, which says so only in its log.
            with _LogHeard("tifffile", r"truncated|padded|expected \d+ segments") as short:
                raw = page.asarray(maxworkers=workers)
            if short.said:
                self.warning = DAMAGED_PART
            raw = raw.reshape(page.shaped)[:, 0]
            raw = np.moveaxis(raw, 0, 2).reshape(height, width, -1)
            dtype, samples = raw.dtype, raw.shape[2]   # (a JPEG-compressed page is RGB by now)
            if page.photometric == kind.PALETTE:
                table = page.colormap
                raw = (table >> 8 if table.max() > 255 else table).astype(np.uint8).T[raw[:, :, 0]]
                dtype, samples, colours, alpha, self.bits = raw.dtype, 3, 3, None, 8
            elif page.photometric == kind.MINISWHITE:   # 0 is white: turn the scale over
                raw = ~raw if dtype.kind == "b" else ((1 << self.bits) - 1 - raw).astype(dtype) \
                    if dtype.kind == "u" else -raw
            elif page.photometric == kind.YCBCR:
                colours, alpha = min(samples, 3), None
            if dtype.kind == "b":       # one bit a pixel: 0 and 1 in bytes, scaled up with the other low depths
                raw, dtype = raw.view(np.uint8), np.dtype(np.uint8)
            wide = dtype not in (np.uint8, np.uint16)
            if page.photometric == kind.SEPARATED:
                if wide or self.bits != dtype.itemsize * 8:
                    raise ValueError("CMYK is read at 8 or 16 bits only")
                # Inks (cyan, magenta, yellow, black) to light, the plain way: no profile is applied.
                ink = raw[:, :, :4] if dtype == np.uint8 else _high_bytes(np.ascontiguousarray(raw[:, :, :4]))
                paper = 255 - ink.astype(np.uint16)
                pixels = ((paper[:, :, :3] * paper[:, :, 3:] + 127) // 255).astype(np.uint8)
                self.icc = None      # a CMYK profile no longer describes these pixels
            else:
                step = max(1, int(math.sqrt(height * width * colours / 2_000_000)))
                stretch = formats.tiff_stretch(raw[::step, ::step, :colours], dtype) if wide else None
                convert = _tiff_pixels(dtype, self.bits, samples, colours, alpha, premultiplied, stretch)
                if convert is None:
                    pixels = np.ascontiguousarray(raw)
                else:
                    pixels = np.empty((height, width, 3), np.uint8)

                    def band(y0):
                        pixels[y0:y0 + BAND] = convert(raw[y0:y0 + BAND])
                    with ThreadPoolExecutor(workers) as pool:
                        list(pool.map(band, range(0, height, BAND)))
            del raw
            if turn != 1:
                pixels = np.ascontiguousarray(_upright(pixels, turn))
                self.height, self.width = pixels.shape[:2]
            compression = page.compression.name.replace("ADOBE_", "").replace("NONE", "uncompressed").lower()
            depth = "" if self.bits == 8 else f"{self.bits}-bit float " if dtype.kind == "f" else f"{self.bits}-bit "
            self.band_h = BAND
            self.streamable = False
            self.how = f"{depth}{compression} TIFF read whole"
            return {"kind": "array", "pixels": pixels}

    def _plan_png(self):
        """A PNG written by this app can be read back on every core. (One written
        with dfv_core.dll needs the DLL for that: without it read_png_slabs says
        None, and libvips reads the file like any other PNG.)"""
        info = formats.read_png_slabs(self.file)
        if info is None or info["rows_per"] % BAND or info["rows_per"] > 4096:
            return None
        self.width, self.height = info["width"], info["height"]
        self.icc, self.ppi = info["icc"], sane_ppi(info["ppi"])
        self.bits, self.grey = 8, False
        self.band_h = info["rows_per"]
        self.streamable = True
        self.how = "parallel PNG"
        # Each worker inflates one slab (a filter byte and three colour bytes a pixel).
        return {"kind": "png", "info": info,
                "scratch": self.band_h * (1 + self.width * 3)}

    def _plan_jpeg(self, kind):
        """A baseline JPEG with restart markers (every JPEG this app writes, and
        some cameras' and scanners'): the runs of rows between markers are
        decoded on every core (jpeg_parallel). libvips still reads the header,
        as for any JPEG, so the size, the way up, the colour profile and the
        resolution are what they always were; only the pixels come another way.

        Needs dfv_core.dll's damage check: libjpeg-turbo draws a damaged run
        without a word, and libvips at least passes on libjpeg's warnings, so
        without the check libvips reads the file."""
        if kind != "jpeg":
            return None
        import jpeg_parallel        # (here, not at the top: only JPEGs need it)
        if not jpeg_parallel.can_check():
            return None
        jpeg = jpeg_parallel.read_plan(self.file)
        if jpeg is None:
            return None             # no restart markers, progressive, CMYK ...: libvips' file
        plan = self._plan_vips()
        if plan is None:
            return None
        turn = plan["turn"]
        stored = (self.height, self.width) if turn >= 5 else (self.width, self.height)
        if stored != (jpeg["width"], jpeg["height"]):
            return plan             # (libvips sees another picture in the file: it reads it)
        seg_h = jpeg["seg_h"]
        # Bands of rows decoded on their own must start on a restart marker, like
        # a TIFF's strips; markers too far apart for that are decoded run by run.
        band_h = math.lcm(seg_h, BAND)
        by_rows = band_h > 4096
        self.band_h = BAND if by_rows else band_h
        vips_how, self.how = self.how, "parallel JPEG"
        # A worker's own share: a run's compressed bytes and, unless libjpeg-turbo
        # can write straight into the picture, the decoded run with the rows
        # around it that subsampled colour needs.
        return {"kind": "jpeg", "jpeg": jpeg, "turn": turn, "strict": True, "seg_h": seg_h,
                "by_rows": by_rows, "vips_how": vips_how,
                "scratch": (self.band_h + 2 * seg_h) * jpeg["width"] * 3 * (2 if jpeg["context"] or turn != 1 else 1)}

    def _plan_any_png(self, kind):
        """Any PNG this app did not write: dfv_core.dll decodes it on every core,
        straight into the picture (about 14 times sooner than libvips for a big
        one). libvips still reads the header, so the size, the colour profile
        and the resolution are what they always were. The decoder lays what is
        transparent on formats.PAGE, as the libvips road does, and keeps the
        high byte of 16-bit samples, as libvips' conversion does.

        Not for a PNG stored turned (an eXIf chunk asks for that): the decoder
        writes rows top to bottom only, so libvips reads those. Not for an
        animated one: libvips' reading of those is kept as it was. Nor, see
        open(), when the whole picture can't be held in memory."""
        if kind != "png" or not (native.available and native.extras) or formats.png_is_animated(self.file):
            return None
        plan = self._plan_vips()
        if plan is None or plan["turn"] != 1:
            return plan
        probe = native.png_probe(self.file)
        if probe is None or (probe["width"], probe["height"]) != (self.width, self.height):
            return plan
        vips_how, self.how = self.how, "PNG via dfv_core"
        return {"kind": "png_any", "turn": 1, "strict": True, "vips_how": vips_how, "threads": 1}

    def _plan_fits(self, workers, ram):
        with open(self.file, "rb") as fh:
            if fh.read(6) != b"SIMPLE":
                return None
        try:
            info = formats.fits_open(self.file, budget=ram * RAM_SHARE, threads=workers)
        except Exception as exc:
            # It is a FITS file, so this is the last word on it. The other
            # readers would only show a table's bytes as a tiny picture, or
            # the first plane of a colour cube in grey.
            exc.final = True
            raise
        self.width, self.height = info["width"], info["height"]
        self.bits = abs(info["bitpix"])
        self.icc = self.ppi = None
        self.grey = False   # no profile to read it through, so one plane is simply R = G = B
        self.band_h = BAND
        self.how = f"{self.bits}-bit FITS" + ("" if isinstance(info["data"], np.memmap) else ", unpacked")
        # A worker's own share: the band's raw numbers as float64, and the stretch's workings.
        return {"kind": "fits", "info": info, "scratch": BAND * self.width * 16}

    def _plan_array(self, workers, ram, kind=None):
        """Formats that are decoded in one go: the pixels come back with the plan."""
        pixels, info = formats.decode(self.file, threads=workers, budget=ram * RAM_SHARE, kind=kind)
        self.height, self.width = pixels.shape[:2]
        self.icc, self.bits, self.grey = info["icc"], info["bits"], info.get("grey", False)
        self.warning = info.get("warning")
        self.band_h = BAND
        self.how = info["how"]
        return {"kind": "array", "pixels": pixels}

    def _plan_vips(self, strict=True):
        """strict=False: read a damaged file as far as it goes (see _load_vips)."""
        if not self._vips_ok:
            return None     # a TIFF libvips can't decode, or would show with the wrong tones
        claim = formats.png_size_impossible(self.file)
        if claim:
            raise formats.Damaged(f"The file says the picture is {claim[0]:,} x {claim[1]:,} px, but "
                                  "the file is far too small to hold that many pixels. It is damaged "
                                  "or only partly downloaded: get a fresh copy of it.")
        img = _vips_open(self.file, strict)
        loader = img.get("vips-loader") if img.get_typeof("vips-loader") else "libvips"
        if img.get_typeof("heif-compression") and img.get("heif-compression") != "av1":
            # This libvips opens the container of a HEIC photo but has no decoder
            # for the HEVC video inside it: Windows' codecs read those.
            return None
        drawn = ""
        if loader.startswith("svgload"):
            width, height, scale = _svg_geometry(self.file)
            if max(width, height) > SVG_MAX_SIDE:
                # A drawing has no pixel size of its own, and a few bytes can ask
                # for a canvas of any size. (final: no other reader draws SVG.)
                raise formats.Unreadable(
                    f"This SVG drawing asks for a {width:,} x {height:,} px canvas; the most this app "
                    f"draws is {SVG_MAX_SIDE:,} px a side. Open it in a drawing program and export it "
                    "as a smaller picture.", final=True)
            drawn = f", drawn at {scale} times its {width:,} x {height:,} px" if scale > 1 else ""
        # A phone or camera held sideways stores the picture as the sensor saw it,
        # with a note saying which way is up.
        turn = img.get("orientation") if img.get_typeof("orientation") else 1
        turn = turn if isinstance(turn, int) and 2 <= turn <= 8 else 1
        self.width, self.height = (img.height, img.width) if turn >= 5 else (img.width, img.height)
        self.icc = img.get("icc-profile-data") if img.get_typeof("icc-profile-data") else None
        self.bits = {"uchar": 8, "char": 8, "ushort": 16, "short": 16}.get(img.format, 32)
        if img.interpretation == "lab" and img.get_typeof("bits-per-sample"):
            self.bits = int(img.get("bits-per-sample"))     # (an 8-bit Lab TIFF arrives unpacked to floats)
        self.grey = img.bands - (1 if img.hasalpha() else 0) == 1
        # libvips counts pixels per millimetre in single precision: 300 ppi comes back as
        # 300.0000023, which the rounding takes off again (as export_image does for a path).
        ppi = round(img.xres * 25.4, 4)
        self.ppi = sane_ppi(ppi) if ppi > 26 else None   # 25.4 is libvips' stand-in for "not recorded"
        if loader.startswith("svgload"):
            self.ppi = 96.0 * scale     # so that it prints at the size the drawing gives itself
        self.band_h = BAND
        self.streamable = True
        self.how = loader.replace("load", "").upper() + " via libvips" + drawn
        return {"kind": "vips", "turn": turn, "strict": strict, "scratch": _vips_decode_memory(img)}

    def _to_vips(self, plan, ram):
        """Swap a parallel plan for libvips' reader, which needs room for only a few rows."""
        tif = plan.pop("tif", None)
        if tif is not None:
            tif.close()
        try:
            plan = self._plan_vips()
            if plan is None:
                raise ValueError("libvips can't show this file as it should look")
        except formats.Damaged:
            raise
        except Exception as exc:
            raise formats.TooBig(
                "This picture is too big for the free memory, and this kind of file can't be "
                "read a few rows at a time. Close other programs to free memory and try again."
            ) from exc
        self._allocate(ram)
        return plan

    def _allocate(self, ram, pixels=None):
        # Levels sized before (a plan swapped for libvips', a picture to be held
        # smaller) go first: zeros() commits its memory up front on Windows, and
        # the old and the new levels together could be more than is free.
        self.levels = []
        w, h = self.width, self.height
        deepest = max(0, min(MAX_LEVELS, int(math.log2(max(1, max(w, h) / 256)))))
        # A very long, thin picture runs out of rows (or columns) to halve before
        # its long side is small: stop at the last level with a pixel in it.
        deepest = min(deepest, int(math.log2(max(1, min(w, h)))))
        sizes = [(h >> k) * (w >> k) * 3 for k in range(deepest + 1)]
        top = 0
        while pixels is None and top < deepest and sum(sizes[top:]) > ram * RAM_SHARE:
            top += 1
        self.top = top
        # zeros() only reserves; Windows hands out the pages as they are written.
        self.levels = [np.zeros((h >> k, w >> k, 3), np.uint8) if k >= top else None
                       for k in range(deepest + 1)]
        if pixels is not None:
            self.levels[0] = pixels   # already decoded: no second copy
        bands = math.ceil(h / self.band_h)
        self.band_done = np.zeros(bands, bool)
        self._bands_left = bands

    @property
    def full(self):
        """The full-resolution pixels, or None if they would not fit in RAM."""
        return self.levels[0] if self.top == 0 else None

    @property
    def nbytes(self):
        """Memory held by the pixels."""
        return sum(level.nbytes for level in self.levels if level is not None)

    @property
    def progress(self):
        total = len(self.band_done)
        return 1.0 if total == 0 else 1 - self._bands_left / total

    def cancel(self):
        self.cancelled = True

    # -- loading -------------------------------------------------------------

    def _load(self, plan, workers):
        started = time.perf_counter()
        mm = view = raw = None
        tasks = []
        self._workers = workers
        try:
            bands = range(len(self.band_done))
            with ThreadPoolExecutor(workers) as pool:
                if plan["kind"] == "vips":
                    turn, strict = plan.get("turn", 1), plan.get("strict", True)
                    try:
                        self._load_vips(pool, tasks, turn, strict)
                    except pyvips.Error as exc:
                        if not strict:
                            raise self._damaged(exc) from None
                        self._load_again(pool, tasks, workers, exc, turn)
                elif plan["kind"] == "png_any":
                    self._load_any_png(pool, tasks, workers, plan)
                elif plan["kind"] == "jpeg":
                    with open(self.file, "rb") as fh:
                        mm = mmap.mmap(fh.fileno(), 0, access=mmap.ACCESS_READ)
                    view = memoryview(mm)
                    self._load_jpeg(pool, tasks, workers, plan, view)
                else:
                    if plan["kind"] == "raw":
                        raw = fill = _RawRows(self.file, *plan["mapping"], plan["convert"])
                    elif plan["kind"] == "array":
                        fill = lambda target, y0, y1: None   # the pixels are in place already
                    elif plan["kind"] == "fits":
                        fill = self._fits_filler(plan["info"])
                    else:
                        with open(self.file, "rb") as fh:
                            mm = mmap.mmap(fh.fileno(), 0, access=mmap.ACCESS_READ)
                        view = memoryview(mm)
                        fill = (self._png_filler(plan, view) if plan["kind"] == "png"
                                else self._tiff_filler(plan, view))
                    if plan.get("by_rows"):
                        tasks += self._row_tasks(plan["seg_h"], fill, pool)
                    else:
                        tasks += [pool.submit(self._band, b, fill) for b in bands]
                    try:
                        self._wait(tasks)
                    except MemoryError:
                        if plan["kind"] != "png" or self.cancelled:
                            raise
                        self._png_again(pool, tasks)
            if not self.cancelled:
                self.load_seconds = time.perf_counter() - started
        except BaseException as exc:
            self.error = exc
        finally:
            try:
                # A failed band's traceback still holds what it was working on: a
                # slice of the mapped file (which can't be closed while anything
                # points into it) and whatever it had decoded. Let go of both.
                _forget_frames(self.error)
                for future in tasks:
                    if future.done() and not future.cancelled():
                        _forget_frames(future.exception())
                tasks.clear()
                if isinstance(raw, _RawRows):
                    raw.close()
                future = fill = raw = None   # the last holders of a memory-mapped FITS
                if view is not None:
                    view.release()
                if mm is not None:
                    try:
                        mm.close()
                    except BufferError:
                        pass   # still pointed into by something unforeseen: it closes when that goes
                if plan.get("tif") is not None:
                    plan["tif"].close()
                plan.clear()   # lets go of a memory-mapped FITS file
            except Exception:
                pass
            finally:
                self.done.set()   # whatever happened above, nobody is left waiting for ever
                self.version += 1

    @staticmethod
    def _wait(tasks):
        """Wait for every task; after the first failure, call off those not yet started."""
        try:
            for future in tasks:
                future.result()
        except BaseException:
            for future in tasks:
                future.cancel()
            raise

    def _tiff_filler(self, plan, view):
        page, seg_h = plan["page"], plan["seg_h"]
        offsets, counts, decode = page.dataoffsets, page.databytecounts, page.decode
        across = math.ceil(self.width / page.tilewidth) if page.is_tiled else 1
        convert = plan["convert"]

        def fill(target, y0, y1):
            first, last = y0 // seg_h * across, math.ceil(y1 / seg_h) * across
            for i in range(first, min(last, len(offsets))):
                if not counts[i]:
                    continue  # a hole in a sparse file: stays black
                try:
                    seg, (_, _, y, x, _), shape = decode(view[offsets[i]:offsets[i] + counts[i]], i)
                except Exception as exc:
                    row = i // across * seg_h
                    raise formats.Damaged(
                        f"Part of this TIFF file is damaged: the pixels from row {row + 1:,} to row "
                        f"{min(self.height, row + seg_h):,} can't be decoded, so the picture can't be "
                        "shown whole. Get a fresh copy of the file.") from exc
                if seg is None:
                    continue
                seg = seg.reshape(shape[-3], shape[-2], shape[-1])
                # Keep the part inside the rows asked for and inside the picture
                # (tiles on the right and bottom edges hang over it).
                top, bottom = max(y, y0), min(y + seg.shape[0], y1)
                cols = min(seg.shape[1], self.width - x)
                if bottom <= top or cols <= 0:
                    continue
                seg = seg[top - y:bottom - y, :cols]
                if convert is not None:   # grey, not 8 bits deep, or with samples past the colour
                    seg = convert(seg)
                target[top - y0:bottom - y0, x:x + cols] = seg
        return fill

    def _row_tasks(self, seg_h, fill, pool):
        """Decode strips of any height, each once, straight into the full-size
        picture; build each band's pyramid when the last strip touching it is in."""
        full, height, band_h = self.levels[0], self.height, self.band_h
        step = seg_h * max(1, 64 // seg_h)          # very short strips share a task
        starts = range(0, height, step)
        waiting = [0] * len(self.band_done)
        for y0 in starts:
            for b in range(y0 // band_h, (min(height, y0 + step) - 1) // band_h + 1):
                waiting[b] += 1
        lock = threading.Lock()

        def task(y0):
            if self.cancelled:
                return
            y1 = min(height, y0 + step)
            fill(full[y0:y1], y0, y1)
            ready = []
            with lock:
                for b in range(y0 // band_h, (y1 - 1) // band_h + 1):
                    waiting[b] -= 1
                    if waiting[b] == 0:
                        ready.append(b)
            for b in ready:
                self._pyramid(b, full[b * band_h:min(height, (b + 1) * band_h)])
        return [pool.submit(task, y0) for y0 in starts]

    def _png_filler(self, plan, view):
        info, band_h = plan["info"], self.band_h

        def fill(target, y0, y1):
            try:
                formats.read_png_slab(view, info, y0 // band_h, target)
            except MemoryError:
                raise
            except Exception as exc:
                raise formats.Damaged(
                    f"Part of this PNG file is damaged: the pixels from row {y0 + 1:,} to row {y1:,} "
                    "can't be decoded, so the picture can't be shown whole. Get a fresh copy of the "
                    "file.") from exc
        return fill

    def _fits_filler(self, info):
        data, planes, height = info["data"], info["planes"], self.height
        stretch = formats.fits_stretch(info)
        top_down = info.get("top_down")

        def fill(target, y0, y1):
            for c in range(planes):
                if top_down:    # the file says its first row is the top one
                    target[:, :, c] = stretch(data[c, y0:y1])
                else:           # FITS counts rows from the bottom of the picture
                    target[::-1, :, c] = stretch(data[c, height - y1:height - y0])
            if planes == 1:
                target[:, :, 1] = target[:, :, 0]
                target[:, :, 2] = target[:, :, 0]
        return fill

    def _band(self, b, fill):
        """Decode one band of rows and build its share of every pyramid level."""
        if self.cancelled:
            return
        y0 = b * self.band_h
        y1 = min(self.height, y0 + self.band_h)
        if self.top == 0:
            target = self.levels[0][y0:y1]
        else:
            target = np.zeros((y1 - y0, self.width, 3), np.uint8)
        fill(target, y0, y1)
        self._pyramid(b, target)

    def _pyramid(self, b, rows):
        y0 = b * self.band_h
        cur = rows
        for k in range(1, len(self.levels)):
            cur = _half(cur)
            if k >= self.top:
                level = self.levels[k]
                r0 = y0 >> k
                n = min(cur.shape[0], level.shape[0] - r0)
                if n > 0:
                    level[r0:r0 + n] = cur[:n, :level.shape[1]]
        with self._lock:
            self.band_done[b] = True
            self._bands_left -= 1
            self.version += 1

    def _load_vips(self, pool, futures, turn=1, strict=True):
        """Anything the fast path can't take: libvips decodes top to bottom on
        one thread, and the pyramid is built on the others as rows arrive.

        strict=False: where the file can't be decoded libvips carries on and
        leaves that part blank, and `warning` says so. A picture with nothing
        in it at all is still an error.
        """
        with _VipsWarnings() as heard:
            source = _vips_open(self.file, strict, access="sequential")
            img = _to_srgb8(source)
            # Only the decoding has to be done here, top to bottom on one thread.
            # Bringing the rows to 8-bit sRGB (a colour profile, 16 bits, transparency
            # laid on the page) is pixel by pixel, so each band of rows is converted
            # on the pool, as is turning a sideways photo upright.
            kind = None
            if img is not source:
                icc = source.get("icc-profile-data") if source.get_typeof("icc-profile-data") else None
                kind = (source.width, source.bands, source.format, source.interpretation, icc)
            region = pyvips.Region.new(source if kind else img)
            width, height = img.width, img.height       # as stored
            # Bands handed over hold their own memory until they are done with:
            # only as many are let wait as there is room for.
            per_band = BAND * width * (3 + (source.bands * _VIPS_BYTES.get(source.format, 8) if kind else 0))
            room = getattr(self, "_work_room", None)
            room = (available_ram() - self.nbytes) * WORK_SHARE if room is None else room
            waiting = deque()
            most = max(1, min(2 * getattr(self, "_workers", worker_count()), int(room // (2 * per_band))))

            def hand_over(work, *args):
                while len(waiting) >= most:
                    waiting.popleft().result()
                waiting.append(pool.submit(work, *args))
                futures.append(waiting[-1])

            if turn != 1:
                # Stored sideways or mirrored: each band of rows as stored goes
                # where turning the picture upright puts it, then the pyramid is built.
                stored = _upright(self.levels[0], {6: 8, 8: 6}.get(turn, turn))

                def place(raw, y0, rows):
                    if not self.cancelled:
                        stored[y0:y0 + rows] = _srgb8_rows(raw, rows, width, kind)

                for y0 in range(0, height, BAND):
                    if self.cancelled:
                        return
                    rows = min(BAND, height - y0)
                    hand_over(place, region.fetch(0, y0, width, rows), y0, rows)
                self._wait(futures)
                futures += [pool.submit(self._band, b, lambda target, y0, y1: None)
                            for b in range(len(self.band_done))]
            else:
                for b in range(len(self.band_done)):
                    if self.cancelled:
                        break
                    y0 = b * self.band_h
                    y1 = min(self.height, y0 + self.band_h)
                    raw = region.fetch(0, y0, self.width, y1 - y0)
                    if kind is not None:
                        hand_over(self._vips_rows, b, raw, kind)
                        continue
                    rows = np.frombuffer(raw, np.uint8).reshape(y1 - y0, self.width, 3)
                    if self.top == 0:
                        self.levels[0][y0:y1] = rows
                        futures.append(pool.submit(self._pyramid, b, self.levels[0][y0:y1]))
                    else:
                        hand_over(self._pyramid, b, rows)
            # libvips passes on what libjpeg warned of while decoding ("Corrupt JPEG
            # data: ...") only when the image is freed: free it while listening.
            region = img = source = None
        self._wait(futures)
        if self.cancelled:
            return
        said = [line for line in heard.said if not _HARMLESS.search(line)]
        if not strict:
            deepest = self.levels[-1]
            if heard.said and deepest.size and deepest.min() == deepest.max():
                # Nothing of the picture came through: an error, not a blank picture with a warning.
                raise pyvips.Error("\n".join(heard.said) or "no picture data could be read")
            self.warning = DAMAGED_PART
        elif said and not self.warning:
            if any(_LOST.search(line) for line in said):
                # Data missing or wrong in the middle: those rows are drawn wrong, not just read slowly.
                self.warning = DAMAGED_PART
            else:
                line = _vips_words(next((line for line in said if "warnings" not in line), said[0]))
                self.warning = DAMAGED_READ.format(said=line) if line else DAMAGED_PART

    def _vips_rows(self, b, raw, kind):
        """Band b as libvips decoded it (raw, in the file's own numbers) brought
        to 8-bit sRGB, put in place and its pyramid built (on a pool thread)."""
        if self.cancelled:
            return
        y0 = b * self.band_h
        y1 = min(self.height, y0 + self.band_h)
        rows = _srgb8_rows(raw, y1 - y0, self.width, kind)
        if self.top == 0:
            self.levels[0][y0:y1] = rows
            rows = self.levels[0][y0:y1]
        self._pyramid(b, rows)

    @staticmethod
    def _damaged(why):
        said = _vips_words(why) or "no reason given"
        if any(word in said.lower() for word in _NOT_DAMAGE):
            return formats.Unreadable("This file is of a variety this viewer can't decode. Try opening it in "
                                      "the program that made it and saving it again, or as a TIFF or PNG.",
                                      [f"libvips: {said}"])
        return formats.Damaged("This file is damaged or incomplete: it can't be read all the way "
                               "through, so the picture can't be shown whole. Get a fresh copy of "
                               f"the file.\n(What the reader said: {said})")

    def _load_again(self, pool, tasks, workers, why, turn=1, part=None):
        """libvips gave up part-way (a damaged file, or a kind of compression it
        lacks). Rather than leave the rest of the picture black, let the next
        reader decode it whole and put that in place of what had arrived. When
        no reader can, libvips reads the file again as far as it goes, and
        `warning` says that part of the picture is missing. A TIFF is never
        shown in part: what is past the damage there is not a few lost rows
        but, as often, the whole picture shifted or in the wrong tones.

        part: (plan, view) of a JPEG with restart markers, whose top can be
        decoded run by run when libvips can't get through it (_load_jpeg_part).
        """
        for future in tasks:
            future.cancel()
        for future in tasks:
            if not future.cancelled():
                future.exception()      # (waits for one already running)
        tasks.clear()
        if self.cancelled:
            return
        with open(self.file, "rb") as fh:
            is_tiff = fh.read(4) in _TIFF_MAGIC
        pixels = None
        if self.top == 0:
            other = ImageStore(self.path)
            try:
                plan = (other._plan_whole_tiff if is_tiff else other._plan_array)(workers, available_ram())
                if (other.width, other.height) == (self.width, self.height):
                    pixels = plan["pixels"]
            except Exception as exc:
                _forget_frames(exc)
        with self._lock:
            self.band_done[:] = False
            self._bands_left = len(self.band_done)
        if pixels is None:
            if is_tiff:
                raise self._damaged(why) from None
            try:
                self._load_vips(pool, tasks, turn, strict=False)
            except pyvips.Error:
                # A JPEG with restart markers cut short: libvips gives up at the
                # first marker it misses. The runs of rows above it are whole.
                if part is None or not self._load_jpeg_part(pool, tasks, *part):
                    raise self._damaged(why) from None
            return
        np.copyto(self.levels[0], pixels)
        self.how, self.bits = other.how, other.bits
        said = _vips_words(why)
        if other.warning or not any(word in said.lower() for word in _NOT_DAMAGE):
            # Another reader got through a file libvips calls damaged: say so all the same.
            self.warning = other.warning or (DAMAGED_READ.format(said=said) if said and not _LOST.search(said)
                                             else DAMAGED_PART)
        tasks += [pool.submit(self._band, b, lambda target, y0, y1: None)
                  for b in range(len(self.band_done))]
        self._wait(tasks)

    def _png_again(self, pool, tasks):
        """A PNG of this app's own was being inflated slab by slab on every core
        when memory ran short (each worker holds a slab's worth): libvips reads
        it again from the top, a few rows at a time, on one thread."""
        self._drop_tasks(tasks)
        gc.collect()
        self.how = "PNG via libvips (memory ran short for the parallel reader)"
        try:
            self._load_vips(pool, tasks)
        except Exception as exc:
            _forget_frames(exc)
            raise MemoryError("There wasn't enough free memory to read this picture. Close other programs "
                              "to free memory and open it again.") from None

    def _drop_tasks(self, tasks):
        """Call off a road's tasks (waiting for those already running) and mark every band to do again."""
        for future in tasks:
            future.cancel()
        for future in tasks:
            if not future.cancelled():
                _forget_frames(future.exception())      # (waits for one still running)
        tasks.clear()
        with self._lock:
            self.band_done[:] = False
            self._bands_left = len(self.band_done)

    def _vips_road(self, pool, tasks, workers, plan, view=None):
        """Start the load again on the road every JPEG and PNG took before the
        parallel ones: the parallel decoder turned the file down part-way (a
        damaged file, or dfv_core.dll refusing it). libvips reads it from the
        top, and a file it can't read either goes on to _load_again.
        view: a JPEG's memory-mapped file, for _load_jpeg_part."""
        self._drop_tasks(tasks)
        self.how, self.warning = plan["vips_how"], None
        if self.cancelled:
            return
        turn = plan.get("turn", 1)
        try:
            self._load_vips(pool, tasks, turn)
        except pyvips.Error as exc:
            part = (plan, view) if plan["kind"] == "jpeg" and view is not None else None
            self._load_again(pool, tasks, workers, exc, turn, part)

    def _load_jpeg_part(self, pool, tasks, plan, view):
        """Show the top of a JPEG with restart markers that is cut short (or whose
        markers are lost further down): the runs of rows whose markers are all
        there, in order, are decoded on every core, the rest is left blank, and
        `warning` says part of the picture is missing. False when not one run
        of rows can be had (nothing is changed then)."""
        import jpeg_parallel
        self._drop_tasks(tasks)
        if self.cancelled:
            return True
        try:
            part = jpeg_parallel.locate_part(plan["jpeg"], view, pool, cancel=_Cancelled(self))
        except Cancelled:
            return True
        except (ValueError, MemoryError):
            part = None
        if part is None:
            return False
        good, seg_h, turn = part["height"], part["seg_h"], plan.get("turn", 1)
        step = seg_h * max(1, BAND // seg_h)

        def decode(target, y0, y1):
            try:
                jpeg_parallel.decode_rows(part, view, y0, y1, target)
            except Exception:
                target[...] = 0     # a run libjpeg-turbo can't get through stays blank

        if self.top == 0:
            # As stored (turned upright by where it is written: see _load_jpeg).
            stored = self.levels[0] if turn == 1 else _upright(self.levels[0], {6: 8, 8: 6}.get(turn, turn))
            stored[good:] = 0       # whatever an earlier road left below the good rows

            def run(y0):
                if not self.cancelled:
                    y1 = min(good, y0 + step)
                    decode(stored[y0:y1], y0, y1)
            tasks += [pool.submit(run, y0) for y0 in range(0, good, step)]
            self._wait(tasks)
            fill = lambda target, y0, y1: None
        else:
            # The picture isn't held at full size (and so is shown as stored), and
            # its bands start on restart markers (see open()).
            def fill(target, y0, y1):
                if y0 < good:
                    decode(target[:min(y1, good) - y0], y0, min(y1, good))
        tasks += [pool.submit(self._band, b, fill) for b in range(len(self.band_done))]
        self._wait(tasks)
        if not self.cancelled:
            self.how = "parallel JPEG, as far as it goes"
            self.warning = DAMAGED_PART
        return True

    def _load_any_png(self, pool, tasks, workers, plan):
        """dfv_core.dll decodes the PNG into the full-size picture on its own
        threads; the pyramid of each band is built here as its rows come in."""
        full, band_h, height = self.levels[0], self.band_h, self.height
        sent = [0]      # bands handed to the pyramid so far

        def on_band(y0, y1):
            # Every row above y1 is final now (called on this thread, top to bottom).
            last = len(self.band_done) if y1 >= height else y1 // band_h
            for b in range(sent[0], last):
                tasks.append(pool.submit(self._pyramid, b, full[b * band_h:min(height, (b + 1) * band_h)]))
            sent[0] = max(sent[0], last)

        try:
            done = native.png_decode(self.file, full, page=formats.PAGE, threads=plan.get("threads", 1),
                                     band_rows=band_h, on_band=on_band, cancel=_Cancelled(self))
        except Cancelled:
            if self.cancelled:
                return
            raise
        except native.PngError as exc:
            if exc.rows == 0:
                # Nothing of it could be read: libvips, then the other readers, have their say.
                return self._vips_road(pool, tasks, workers, plan)
            # Damaged or cut short part-way: the rows above the damage are shown
            # (whatever the decoder had begun below it is cleared), as the other
            # readers show a damaged file.
            full[exc.rows:] = 0
            self.warning = DAMAGED_PART
        except (ValueError, MemoryError, OSError):
            return self._vips_road(pool, tasks, workers, plan)     # the DLL turned it down: libvips reads it
        else:
            if done["warning"]:
                # Every row decoded, but a checksum is wrong or the end is missing.
                said = re.search(r"\(([^)]*)\)", done["warning"])
                self.warning = DAMAGED_READ.format(said=said[1] if said else "a checksum does not match")
        on_band(height, height)
        self._wait(tasks)

    def _load_jpeg(self, pool, tasks, workers, plan, view):
        """A JPEG with restart markers, decoded a band of rows at a time on every
        core (see _plan_jpeg). view: the whole file, memory-mapped."""
        import jpeg_parallel
        jpeg, seg_h, turn = plan["jpeg"], plan["seg_h"], plan.get("turn", 1)
        try:
            found = jpeg_parallel.locate(jpeg, view, pool, cancel=_Cancelled(self))
        except Cancelled:
            return
        except (ValueError, MemoryError):
            found = False
        if not found:
            # Restart markers missing, out of place or out of order (a damaged or
            # cut-short file): libvips reads it, as it reads any JPEG.
            return self._vips_road(pool, tasks, workers, plan, view)
        damaged = []

        def fill(target, y0, y1):
            # True: dfv_core.dll's check found the run's compressed data damaged
            # (libjpeg-turbo still drew what it could of it).
            if jpeg_parallel.decode_rows(jpeg, view, y0, y1, target):
                damaged.append(y0)

        try:
            if turn == 1:
                if plan["by_rows"]:
                    tasks += self._row_tasks(seg_h, fill, pool)
                else:
                    tasks += [pool.submit(self._band, b, fill) for b in range(len(self.band_done))]
            else:
                # Stored sideways or mirrored: each run of rows as stored goes where
                # turning the picture upright puts it, then the pyramid is built
                # (as _load_vips does it, but on every core).
                stored = _upright(self.levels[0], {6: 8, 8: 6}.get(turn, turn))
                step = seg_h * max(1, BAND // seg_h)

                def run(y0):
                    if not self.cancelled:
                        y1 = min(jpeg["height"], y0 + step)
                        fill(stored[y0:y1], y0, y1)
                tasks += [pool.submit(run, y0) for y0 in range(0, jpeg["height"], step)]
                self._wait(tasks)
                tasks += [pool.submit(self._band, b, lambda target, y0, y1: None)
                          for b in range(len(self.band_done))]
            self._wait(tasks)
        except Exception:
            # libjpeg-turbo gave up on a run (damage it can't draw past), or memory ran short.
            if self.cancelled:
                return
            return self._vips_road(pool, tasks, workers, plan, view)
        if damaged and not self.cancelled:
            self.warning = DAMAGED_PART

    # -- reading -------------------------------------------------------------

    def level_for(self, zoom):
        """Sharpest-enough level for showing the image at `zoom` screen px per image px."""
        deepest = len(self.levels) - 1
        k = 0 if zoom >= 1 else int(math.floor(math.log2(1 / zoom) + 1e-9))
        return max(self.top, min(deepest, k))

    def ready_runs(self, k, row0, row1):
        """Rows [row0, row1) of level k as (start, end) runs whose pixels have loaded."""
        if self.done.is_set() and self.error is None and not self.cancelled:
            return [(row0, row1)]
        runs = []
        per_band = self.band_h >> k
        b0, b1 = row0 // per_band, min(len(self.band_done), -(-row1 // per_band))
        start = None
        for b in range(b0, b1 + 1):
            ready = b < b1 and self.band_done[b]
            if ready and start is None:
                start = b
            elif not ready and start is not None:
                runs.append((max(row0, start * per_band), min(row1, b * per_band)))
                start = None
        return [r for r in runs if r[1] > r[0]]

    def vips_image(self):
        """The full-resolution pixels as a libvips image (no copy)."""
        full = self.full
        img = pyvips.Image.new_from_memory(full, self.width, self.height, 3, "uchar")
        img = img.copy(interpretation="srgb")
        if self.icc:
            img.set_type(pyvips.GValue.blob_type, "icc-profile-data", self.icc)
        return img


# ---------------------------------------------------------------------------
# Preview cache (shown instantly the next time the same file is opened).
# Where a preview is kept is decided in previews.py, which the window can
# use before this module has been imported.
# ---------------------------------------------------------------------------

PREVIEW_KEEP = 100              # most previews kept; the least recently opened go first
PREVIEW_KEEP_BYTES = 400 << 20  # ... and at most this much of them
_PREVIEW_NAME = re.compile(r"[0-9a-f]{40}\.jpg(\.part)?")


def prune_previews(keep=None):
    """Delete the least recently used previews past PREVIEW_KEEP files or
    PREVIEW_KEEP_BYTES, and unfinished ones (.part) left by a run that ended
    mid-write. Only names this app gives its previews are touched. keep: a
    preview never deleted (the one just written)."""
    try:
        entries = list(os.scandir(long_path(CACHE_DIR)))
    except OSError:
        return
    now, found = time.time(), []
    for entry in entries:
        if not _PREVIEW_NAME.fullmatch(entry.name):
            continue
        try:
            st = entry.stat()
            if entry.name.endswith(".part"):
                if now - st.st_mtime > 600:     # (another copy of the app may be writing one just now)
                    os.remove(entry.path)
            else:
                found.append((st.st_mtime, st.st_size, entry.path))
        except OSError:
            pass
    found.sort(reverse=True)    # newest first: a preview's time is when it was last written or opened
    total = 0
    for count, (_, size, path) in enumerate(found):
        total += size
        if (count >= PREVIEW_KEEP or total > PREVIEW_KEEP_BYTES) and os.path.basename(path) != os.path.basename(keep or ""):
            try:
                os.remove(path)
            except OSError:
                pass


def save_preview(store):
    """Write the small cached preview for a loaded image, if it has none yet
    (if it has, mark it as just used: the cache keeps the most recently used).
    It holds the picture as the window shows it: in sRGB (see needs_srgb)."""
    try:
        cache = long_path(preview_cache_path(store.path))
        if os.path.exists(cache):
            os.utime(cache)
            return
        if store.error or store.cancelled:
            return
        k = store.top
        for level in range(len(store.levels) - 1, store.top - 1, -1):
            if max(store.levels[level].shape[:2]) >= PREVIEW_MAX:
                k = level
                break
        arr = store.levels[k]
        img = pyvips.Image.new_from_memory(arr, arr.shape[1], arr.shape[0], 3, "uchar")
        scale = min(1.0, PREVIEW_MAX / max(arr.shape[:2]))
        if scale < 1:
            img = img.resize(scale)
        if needs_srgb(store.icc, store.grey):
            img = _converted_to_srgb(img, store.icc, store.grey)
        os.makedirs(CACHE_DIR, exist_ok=True)
        part = cache + ".part"
        img.jpegsave(part, Q=90)
        os.replace(part, cache)
        img = None
        prune_previews(keep=cache)
    except Exception:
        pass  # the preview is only a convenience


# ---------------------------------------------------------------------------
# Crop geometry
# ---------------------------------------------------------------------------

def output_size(crop_w, crop_h, print_w_in, print_h_in, ppi):
    """Pixel size of a print export. ppi=None means keep the crop's own pixels."""
    crop_w, crop_h = max(1, round(crop_w)), max(1, round(crop_h))
    if ppi is None:
        return crop_w, crop_h
    out_w = max(1, round(print_w_in * ppi))
    out_h = max(1, round(print_h_in * ppi))
    # A target within a pixel of the crop is the crop: don't resample for nothing.
    if abs(out_w - crop_w) <= 1 and abs(out_h - crop_h) <= 1:
        return crop_w, crop_h
    return out_w, out_h


def is_level(angle):
    return abs(angle) < 1e-6


def normalize_angle(angle):
    """Degrees into [-180, 180)."""
    return ((angle + 180.0) % 360.0) - 180.0


def box_extent(w, h, angle):
    """Half width and half height of the upright rectangle around a turned box."""
    t = math.radians(angle)
    c, s = abs(math.cos(t)), abs(math.sin(t))
    return (w * c + h * s) / 2, (w * s + h * c) / 2


def max_box_width(sw, sh, aspect, angle):
    """Widest box of this aspect and angle that fits inside an sw x sh image."""
    t = math.radians(angle)
    c, s = abs(math.cos(t)), abs(math.sin(t))
    return min(sw / (c + s / aspect), sh / (s + c / aspect))


def axis_crop_pixels(box, sw, sh):
    """A level box (cx, cy, w, h) as whole source pixels (x, y, w, h)."""
    cx, cy, w, h = box
    wi = min(max(1, round(w)), sw)
    hi = min(max(1, round(h)), sh)
    xi = min(max(0, round(cx - w / 2)), sw - wi)
    yi = min(max(0, round(cy - h / 2)), sh - hi)
    return xi, yi, wi, hi


class CropBox:
    """A crop rectangle of fixed aspect, turned to any angle, kept inside the image.

    (cx, cy) is its centre and (w, h) its size in image pixels. `angle` is in
    degrees, positive clockwise as seen on screen.
    """

    MIN_WIDTH = 64
    CORNERS = (("nw", -1, -1), ("ne", 1, -1), ("se", 1, 1), ("sw", -1, 1))

    def __init__(self, sw, sh, aspect=1.5):
        self.sw, self.sh = sw, sh
        self.aspect = aspect
        self.angle = 0.0
        self.cx, self.cy, self.w, self.h = sw / 2, sh / 2, 0.0, 0.0
        self.largest()

    def place(self, cx, cy, w):
        """Centre a box of width w on (cx, cy), shrunk and moved as needed to fit."""
        wmax = max_box_width(self.sw, self.sh, self.aspect, self.angle)
        w = max(min(w, wmax), min(self.MIN_WIDTH, wmax))
        h = w / self.aspect
        ex, ey = box_extent(w, h, self.angle)
        self.cx = min(max(cx, ex), self.sw - ex)
        self.cy = min(max(cy, ey), self.sh - ey)
        self.w, self.h = w, h

    def largest(self):
        self.place(self.cx, self.cy, float("inf"))

    def centre(self):
        self.place(self.sw / 2, self.sh / 2, self.w)

    def set_aspect(self, aspect):
        """Change shape, keeping roughly the same area."""
        area = self.w * self.h
        self.aspect = aspect
        self.place(self.cx, self.cy, (area * aspect) ** 0.5)

    def set_angle(self, angle, keep=None):
        """Turn the box. keep=(cx, cy, w) re-places it from that starting point,
        so turning back regrows a box that had to shrink to fit."""
        self.angle = normalize_angle(float(angle))
        cx, cy, w = keep if keep else (self.cx, self.cy, self.w)
        self.place(cx, cy, w)

    def axes(self):
        """The box's own right (u) and down (v) directions."""
        t = math.radians(self.angle)
        c, s = math.cos(t), math.sin(t)
        return (c, s), (-s, c)

    def point(self, fu, fv):
        """Image point at (fu, fv) in box units: -1 is the left/top edge, +1 the right/bottom."""
        (ux, uy), (vx, vy) = self.axes()
        a, b = fu * self.w / 2, fv * self.h / 2
        return self.cx + a * ux + b * vx, self.cy + a * uy + b * vy

    def corners(self):
        return [self.point(fu, fv) for _, fu, fv in self.CORNERS]

    def contains(self, x, y):
        (ux, uy), (vx, vy) = self.axes()
        dx, dy = x - self.cx, y - self.cy
        return (abs(dx * ux + dy * uy) <= self.w / 2 and abs(dx * vx + dy * vy) <= self.h / 2)

    def drag_corner(self, anchor, fu, fv, x, y):
        """Resize with the corner opposite (fu, fv) pinned at `anchor` and the
        dragged corner following (x, y)."""
        ax, ay = anchor
        a = self.aspect
        (ux, uy), (vx, vy) = self.axes()
        dx, dy = x - ax, y - ay
        w = max(fu * (dx * ux + dy * uy), fv * (dx * vx + dy * vy) * a)
        # Largest width with the anchor fixed and every corner still in the image.
        wmax = float("inf")
        for gx, gy in ((fu * ux, fu * uy), (fv * vx / a, fv * vy / a),
                       (fu * ux + fv * vx / a, fu * uy + fv * vy / a)):
            for g, start, size in ((gx, ax, self.sw), (gy, ay, self.sh)):
                if g > 1e-12:
                    wmax = min(wmax, (size - start) / g)
                elif g < -1e-12:
                    wmax = min(wmax, start / -g)
        w = min(max(w, min(self.MIN_WIDTH, wmax)), wmax)
        gx, gy = fu * ux + fv * vx / a, fu * uy + fv * vy / a
        self.place(ax + gx * w / 2, ay + gy * w / 2, w)

    def as_tuple(self):
        return self.cx, self.cy, self.w, self.h

    def pixels(self):
        """A level box as whole image pixels (x, y, w, h)."""
        return axis_crop_pixels(self.as_tuple(), self.sw, self.sh)

    def dims(self):
        """Width and height in image px: whole pixels when the box is level."""
        if is_level(self.angle):
            return self.pixels()[2:]
        return self.w, self.h


# ---------------------------------------------------------------------------
# Exporting
# ---------------------------------------------------------------------------

def _watch(image, on_progress, cancel):
    """Report progress from, and allow cancelling of, a libvips pipeline."""
    image.set_progress(True)

    def on_eval(img, progress):
        if cancel is not None and cancel.is_set():
            img.set_kill(True)
        elif on_progress is not None:
            on_progress(progress.percent)

    image.signal_connect("eval", on_eval)


def _phase(on_progress, start, span):
    if on_progress is None:
        return None
    # A negative value means "busy, no percentage" and passes through as it is.
    return lambda p: on_progress(p if p < 0 else start + p * span / 100)


def _evaluate(work, cancel, part=None):
    """Run a libvips evaluation; on failure or cancel, delete the half-written file."""
    failure = None
    result = None
    try:
        result = work()
    except BaseException as exc:
        failure = exc if not isinstance(exc, pyvips.Error) else RuntimeError(str(exc))
    if failure is None:
        return result
    # Only out here, with the exception's traceback gone, is the failed save
    # released and its file handle closed, so only here can Windows delete it.
    if part:
        _remove(part)
    if cancel is not None and cancel.is_set():
        raise Cancelled()
    raise failure


def _remove(path):
    """Delete a half-written file, retrying briefly while it is still open."""
    path = long_path(path)
    for _ in range(20):
        gc.collect()
        try:
            os.remove(path)
            return
        except FileNotFoundError:
            return
        except OSError:
            time.sleep(0.1)


def colour_plan(icc, colour, fmt, grey=False, lossless=False):
    """What to do about colour when saving: (convert to sRGB?, profile to embed, note).

    grey: the source has one colour channel (its pixels are held as R = G = B).
    lossless: the file is saved without loss (in a format that offers both).
    """
    name = profile_name(icc)
    carries = fmt.carries_profile(lossless)
    srgb = srgb_profile_bytes() if carries else None
    if not icc:
        return False, srgb, "no profile in source; tagged as sRGB" if carries else "no profile in source"
    space = bytes(icc[16:20])   # what kind of numbers the profile describes
    if name == "unreadable profile" or (space == b"GRAY" and not grey):
        # Damaged, or a one-channel profile on a colour picture: there is nothing to convert with.
        return False, srgb, f"{name} can't be used; pixels unchanged" + (", tagged as sRGB" if carries else "")
    if space == b"GRAY":        # the file written has three channels, so a grey profile is never kept
        return True, srgb, f"converted {name} to sRGB"
    if space != b"RGB ":
        # CMYK, Lab ...: the pixels were brought to sRGB when the file was read,
        # so the profile no longer describes them.
        return False, srgb, f"converted {name} to sRGB"
    if profile_is_srgb(icc):
        return False, (icc if carries else None), f"kept {name}"
    if colour == "srgb" or not fmt.icc or not profile_is_print_ready(name):
        return True, srgb, f"converted {name} to sRGB"
    if not carries:
        return True, srgb, f"converted {name} to sRGB (a lossless {fmt.name} can't carry another profile)"
    return False, icc, f"kept {name}"


def needs_srgb(icc, grey=False):
    """Whether pixels with this profile have to be converted before they are
    right as plain sRGB numbers: on the screen, in the cached preview, in a
    file that carries no profile. The answer a save gives (colour_plan), so
    that what is shown and what is saved are the same picture."""
    # (BMP stands for any format that carries no profile.)
    return bool(icc) and colour_plan(icc, "srgb", formats.SAVE["bmp"], grey)[0]


def _converted_to_srgb(img, icc, grey):
    """A libvips image whose numbers are in the profile `icc`, brought to sRGB."""
    if grey and bytes(icc[16:20]) == b"GRAY":
        # A grey profile describes one channel. Given three (R = G = B),
        # libvips ignores it without a word and converts nothing.
        img = img[0].copy(interpretation="b-w")
    img.set_type(pyvips.GValue.blob_type, "icc-profile-data", icc)
    return img.icc_transform("srgb", embedded=True)


def check_size(fmt, width, height, lossless=None):
    """Raise ValueError when a format can't hold a picture this big.

    lossless: whether the lossless kind was chosen, for a format whose lossy
    kind has a lower limit (WebP); None when that isn't decided yet, which
    tests only what holds for both kinds (export_image tests the rest).
    """
    if fmt.max_side and max(width, height) > fmt.max_side:
        raise ValueError(
            f"{fmt.name} can't hold more than {fmt.max_side:,} px on a side "
            f"(this is {width:,} x {height:,}). Use TIFF or PNG, or a smaller size.")
    if fmt.max_pixels and width * height > fmt.max_pixels:
        raise ValueError(
            f"{fmt.name} can't hold more than {fmt.max_pixels:,} pixels in all "
            f"(this is {width:,} x {height:,} = {width * height:,}). Use TIFF or PNG, or a smaller size.")
    lossy = not (lossless and fmt.lossless) if lossless is not None else not fmt.lossless
    if lossy and fmt.lossy_max_pixels and width * height > fmt.lossy_max_pixels:
        instead = "Tick Lossless, or use " if fmt.lossless else "Use "
        raise ValueError(
            f"Lossy {fmt.name} can't hold more than {fmt.lossy_max_pixels / 1e6:,.0f} million pixels "
            f"(this is {width:,} x {height:,} = {width * height / 1e6:,.0f} million): its encoder gives up "
            f"on pictures this big. {instead}JPEG or AVIF, or save a smaller size.")


def _memory_error(fmt, width, height, lossless, need):
    """The ValueError for a save that needs more memory than is free; it names the formats that would work."""
    others = []
    for key in formats.STREAMED:
        other = formats.SAVE[key]
        try:
            check_size(other, width, height)
        except ValueError:
            continue
        if other is not fmt:
            others.append(other.name)
    use = others[0] if len(others) == 1 else ", ".join(others[:-1]) + " or " + others[-1]
    kind = ("lossless " if lossless and fmt.lossless else "") + fmt.name

    def size(count):
        return f"{count / 1024**3:.1f} GB" if count >= 1024**3 else f"{max(1, round(count / 1024**2)):,} MB"

    spare = available_ram() * RAM_SHARE
    if need > spare or IN_RAM_LIMIT is None:
        short = f"but only {size(max(spare, 0))} can be spared right now"
    else:   # the pixels alone are over IN_RAM_LIMIT
        short = f"more than this viewer builds in memory for one file ({size(IN_RAM_LIMIT)} of pixels)"
    return ValueError(
        f"Saving this as {kind} ({width:,} x {height:,} px) takes about {size(need)} of memory, {short}. "
        f"{use} can be written however big the picture is: use "
        f"{'that' if len(others) == 1 else 'one of those'} instead, or save a smaller size.")


def check_memory(fmt, width, height, lossless=False, built=False):
    """Raise ValueError when there isn't the free memory to save a picture this
    big in this format (the same test export_image makes before it starts).

    built: the picture has to be made first (resampled, turned or converted to
    sRGB) rather than saved straight from the pixels already loaded.
    """
    raw = width * height * 3
    lossless = bool(lossless and fmt.lossless)
    if fmt.key in formats.STREAMED:
        return      # libvips writes these piece by piece when memory is short
    held = raw if built and formats.saver(fmt) == "array" else 0
    need = fmt.working_memory(raw, lossless) + held
    if _over_limit(held) or need > available_ram() * RAM_SHARE:
        raise _memory_error(fmt, width, height, lossless, need)


def _over_limit(count):
    """Whether `count` bytes of pixels are more than IN_RAM_LIMIT, when that is set."""
    return IN_RAM_LIMIT is not None and count > IN_RAM_LIMIT


def _check_target(out_path, reading=None):
    """Raise ValueError, before any work is done, when the finished file could
    not be put where it was asked for. reading: the file the pixels are being
    streamed from, if any."""
    name = os.path.basename(out_path)
    folder = formats.short_path(os.path.dirname(os.path.abspath(out_path)))     # (as shown)
    out_path = long_path(out_path)      # (as Windows is asked)
    if os.path.isdir(out_path):
        raise ValueError(f"{name} is a folder, not a file. Save under another name.")
    if not os.path.isdir(os.path.dirname(out_path)):
        raise ValueError(f"The folder {folder} doesn't exist. Pick another place to save.")
    if os.path.exists(out_path):
        if reading and os.path.samefile(out_path, long_path(reading)):
            raise ValueError(f"{name} is the picture being saved: it is too big for memory, so it is read "
                             "from that file while the new one is written. Save under another name.")
        if not os.access(out_path, os.W_OK):
            raise ValueError(f"{name} is marked read-only, so it can't be replaced. Save under another "
                             "name, or clear Read-only in the file's Properties first.")
        try:
            # Windows won't rename a file some program holds open, not even to its
            # own name; and what can't be renamed can't be replaced either.
            os.rename(out_path, out_path)
        except OSError:
            raise ValueError(_IN_USE.format(name=name)) from None
    part = out_path + ".part"
    try:
        with open(part, "wb"):
            pass
        os.remove(part)
    except OSError as exc:
        raise ValueError(f"Can't save into the folder {folder} ({exc.strerror or exc}). "
                         "Pick another place to save.") from None


_IN_USE = ("{name} can't be replaced: it is open in another program. Close it there, or save under "
           "another name.")


def _replace(part, out_path):
    """Put the finished file in place of the old one. If Windows won't have
    it, the finished file is deleted (it would be left behind for good, at
    full size) and the reason given."""
    name = os.path.basename(out_path)
    part, out_path = long_path(part), long_path(out_path)
    for attempt in range(5):
        try:
            os.replace(part, out_path)
            return
        except PermissionError:
            time.sleep(0.05 * (attempt + 1))    # a virus scanner can hold a brand-new file for a moment
        except OSError:
            break
    _remove(part)
    if os.path.exists(out_path) and not os.access(out_path, os.W_OK):
        raise ValueError(f"{name} is marked read-only, so it can't be replaced. Save under another "
                         "name, or clear Read-only in the file's Properties first.")
    raise ValueError(_IN_USE.format(name=name))


def export_image(source, out_path, box=None, out_size=None, ppi_tag=None, angle=0.0, fmt="jpeg",
                 quality=None, colour="auto", linear=False, lossless=False, on_progress=None,
                 cancel=None):
    """Write an image, or a (possibly turned) box cut out of it, in any format.

    source    an ImageStore (its in-RAM pixels are used when it holds full
              resolution) or a file path (streamed from disk)
    box       (cx, cy, w, h): centre and size of the crop in image pixels;
              None for the whole image
    out_size  (width, height) of the file to write, in pixels; None keeps the
              crop's own pixels
    ppi_tag   resolution recorded in the file (pixels per inch); None keeps
              the source's
    angle     degrees the box is turned, positive = clockwise; the export is
              straightened so the box's top edge becomes the picture's top
    fmt       a key of formats.SAVE: 'jpeg', 'png', 'tiff', 'webp', 'jxl' ...
    quality   1-100 for the lossy formats (None: the format's default)
    lossless  save without loss in a format that offers both
    colour    'auto' keeps sRGB / Adobe RGB and converts anything else to sRGB;
              'srgb' always converts to sRGB. Formats that can't carry a
              profile are always converted.
    linear    average in linear light when downsampling
    on_progress(percent): -1 means "working, can't say how far along"
    cancel    a threading.Event; set it to stop. Formats whose SaveFormat says
              can_cancel=False only notice once their encoder has finished.
    Returns a dict describing what was written; its 'resampler' says what made
    the pixels: 'dfv_core' (the DLL, from memory), 'libvips', or None when they
    are the source's own. The file carries the colour profile and the
    resolution, and nothing else of the source's metadata.
    Raises ValueError, in words meant for the user, when the picture can't be
    saved as asked: too big for the format or for free memory, or the file
    can't be written there.
    """
    started = time.time()
    if fmt not in formats.SAVE:
        raise ValueError(f"unknown format {fmt!r}")
    spec = formats.SAVE[fmt]
    saver = formats.saver(spec)     # "array": the pixels go to save_array; "vips": libvips writes them
    if quality is None:
        quality = spec.quality or 90
    lossless = bool(lossless and spec.lossless)

    store = source if isinstance(source, ImageStore) else None
    in_ram = False
    if store is not None:
        while not store.done.wait(0.1):
            if cancel is not None and cancel.is_set():
                raise Cancelled()
        if store.error:
            raise store.error
        if store.full is not None:
            if not store.band_done.all():   # its load was called off part-way: rows are missing
                if cancel is not None and cancel.is_set():
                    raise Cancelled()
                raise ValueError("This image was not loaded completely, so it can't be saved. "
                                 "Open it again and wait for loading to finish.")
            img = store.vips_image()
            in_ram = True
        elif not store.streamable:
            raise ValueError("This image doesn't fit in free memory, and its format can't be "
                             "read piece by piece, so it can't be saved from here.")
        path = store.path
        grey = store.grey
    else:
        path = source
        if not _vips_shows(path):
            raise ValueError("This TIFF can't be saved straight from its file: it is of a kind that has "
                             "to be worked out while it loads (floating-point or 32-bit samples, 10 to 14 "
                             "bits, extra channels, or a compression that must be unpacked whole). "
                             "Open it and save from there.")
    if not in_ram:
        # (A damaged file that was shown as far as it goes is saved as far as it goes.)
        img = _vips_open(path, store is None or not store.warning, access="sequential")
        unpacked = _vips_decode_memory(img)     # (what libvips holds to read it, as when it was loaded)
        grey = img.bands - (1 if img.hasalpha() else 0) == 1
        # The same road to 8-bit sRGB as the loader takes, so the file matches the screen.
        # (A picture this big is shown as it is stored; formats.save_vips sees to it
        # that the tag which would have other programs turn the saved file stays behind.)
        img = _to_srgb8(img)
    icc = img.get("icc-profile-data") if img.get_typeof("icc-profile-data") else None

    if box is None:
        box, angle = (img.width / 2, img.height / 2, img.width, img.height), 0.0
    if out_size is None:
        out_size = (round(box[2]), round(box[3]))
    out_w, out_h = (int(v) for v in out_size)
    if spec.key == "ico" and max(out_w, out_h) > 256:   # an icon is 256 px at most
        shrink = 256 / max(out_w, out_h)
        out_w, out_h = max(1, round(out_w * shrink)), max(1, round(out_h * shrink))
    check_size(spec, out_w, out_h, lossless)
    if ppi_tag is None:
        if store is not None:
            own = store.ppi
        else:   # a path: libvips has read what the file records (25.4 is its "not recorded")
            own = round(img.xres * 25.4, 4) if img.xres * 25.4 > 26 else None
        ppi_tag = sane_ppi(own) or 96.0
    convert, embed, colour_note = colour_plan(icc, colour, spec, grey, lossless)
    threads = worker_count()
    out_file = long_path(out_path)      # what the encoders and Windows are given; out_path is what the user sees
    part = out_file + ".part"
    raw = out_w * out_h * 3
    working = spec.working_memory(raw, lossless) + (0 if in_ram else unpacked)

    def room(held=0):
        """True when the encoder's working memory, and `held` bytes of pixels made for it, are free."""
        return working + held <= available_ram() * RAM_SHARE

    # Better to hear now that the file can't go there than after a long encode.
    _check_target(out_path, None if in_ram else path)

    def finish(resampler):
        """resampler: what made the picture's pixels, "dfv_core" or "libvips"; None when they are the source's own."""
        if cancel is not None and cancel.is_set():
            _remove(part)
            raise Cancelled()
        _replace(part, out_path)
        return {"path": out_path, "width": out_w, "height": out_h, "ppi": ppi_tag,
                "bytes": os.path.getsize(out_file), "seconds": time.time() - started,
                "resampled": resampler is not None, "resampler": resampler, "colour": colour_note,
                "from_ram": in_ram, "format": spec.label}

    def save_pixels(arr, report):
        try:
            formats.save_array(spec, arr, part, icc=embed, ppi=ppi_tag, quality=quality,
                               lossless=lossless, threads=threads, cancel=cancel,
                               on_progress=report)
        except BaseException:
            _remove(part)
            raise

    # The shortest road: pixels that are already in memory and need nothing
    # done to them go straight to the encoder, with no copy.
    if in_ram and is_level(angle) and not convert and saver == "array":
        x, y, w, h = axis_crop_pixels(box, store.width, store.height)
        if (w, h) == (out_w, out_h):
            view = store.full[y:y + h, x:x + w]
            # (Most encoders want one unbroken block, so for them a crop narrower than the picture is copied.)
            copied = 0 if view.flags.c_contiguous or spec.key in formats.BANDED else raw
            if room(copied):
                img = None
                save_pixels(view, on_progress)
                return finish(None)
            if spec.key not in formats.STREAMED:
                raise _memory_error(spec, out_w, out_h, lossless, working + copied)
            view = None     # PNG and TIFF go on to be written by libvips, piece by piece

    # Memory is looked at before the picture is made, not after: an "array"
    # format is handed all its pixels at once (`raw` bytes), then needs its own
    # working memory on top; a "vips" format only the latter.
    stream = saver == "vips"
    held = 0 if stream or spec.key in formats.STREAMED else raw    # (what can't be written piece by piece)
    left = available_ram() * RAM_SHARE - (working - (0 if in_ram else unpacked)) - held
    if not in_ram and unpacked and 0 <= left < unpacked:
        # Short of room only because of how the source file has to be read: another
        # format to save as wouldn't help.
        raise ValueError(
            f"This picture's file has to be unpacked whole to be read, which takes about "
            f"{_size(unpacked)} of memory beside the saving, but only {_size(left)} can be "
            "spared right now. Close other programs to free memory and try again.")
    if not stream and (_over_limit(raw) or not room(raw)):
        if spec.key not in formats.STREAMED:
            raise _memory_error(spec, out_w, out_h, lossless, working + raw)
        stream = True
    elif stream and not room():
        raise _memory_error(spec, out_w, out_h, lossless, working)

    level = is_level(angle)
    if level:
        x, y, w, h = axis_crop_pixels(box, img.width, img.height)
    resampler = "libvips" if not level or (out_w, out_h) != (w, h) else None

    # Resampling from the pixels in memory is dfv_core.dll's job when the finished
    # picture can be held there: several times faster than libvips, in a fraction
    # of its working memory. What comes out goes straight to the encoder, or
    # through libvips for a colour conversion or one of its encoders. Anything
    # else (no DLL, a streamed source, a picture too big to hold) is libvips'
    # job from end to end, below.
    made = None
    if resampler and in_ram and native.available:
        # Held at the most: the finished pixels, and with them either the working
        # copy a turned crop is made from (gone before the encoder starts) or what
        # the encoder needs, which after a colour conversion into an "array"
        # encoder includes a second copy of the pixels.
        copy = 0 if level else _turn_copy_bytes(store.width, store.height, box, angle, out_w)
        again = raw if convert and saver == "array" else 0
        if not _over_limit(max(raw, copy)) and room(raw + max(copy - working, again)):
            step = _phase(on_progress, 0, NATIVE_SHARE)
            try:
                if level:
                    made = _native_resized(store.full[y:y + h, x:x + w], out_w, out_h, linear, threads,
                                           step, cancel)
                else:
                    made = _native_turned(store.full, box, angle, out_w, out_h, linear, threads,
                                          step, cancel)
            except (ValueError, MemoryError, OSError):
                made = None     # the DLL would not have it: libvips does the same job below
    if made is not None:
        resampler = "dfv_core"
        save_progress = _phase(on_progress, NATIVE_SHARE, 100 - NATIVE_SHARE)
        if saver == "array" and not convert:
            img = None
            save_pixels(made, save_progress)
            return finish(resampler)
        # The finished pixels as a libvips image (no copy), for what follows.
        img = pyvips.Image.new_from_memory(made, out_w, out_h, 3, "uchar").copy(interpretation="srgb")
        stream = saver == "vips"

    temp = None
    try:
        if made is not None:
            pass
        elif level:
            img = img.extract_area(x, y, w, h)
            if resampler:
                img = _resized(img, out_w, out_h, linear)
            save_progress = on_progress
        else:
            temp = f"{out_file}.{os.getpid()}-{time.time_ns()}.rotating.v"
            # The area being turned is held in memory while the result is made from
            # it: beside the encoder's needs and, unless streamed, the result itself.
            area_room = available_ram() * RAM_SHARE - working - (0 if stream else raw)
            if IN_RAM_LIMIT is not None:
                area_room = min(area_room, IN_RAM_LIMIT)
            img, temp = _turned_crop(img, box, angle, out_w, out_h, linear, temp, area_room,
                                     _phase(on_progress, 0, 70), cancel)
            save_progress = _phase(on_progress, 70, 30)

        # Colour is converted after the resampling, never before: the picture's
        # own numbers are what gets averaged (in linear light too, see _resized),
        # with nothing clipped to sRGB's gamut or rounded to 8 bits first, and
        # only the finished picture goes through the colour engine.
        img = img.copy()
        if convert:
            img = _converted_to_srgb(img, icc, grey).copy()
        if embed:
            img.set_type(pyvips.GValue.blob_type, "icc-profile-data", embed)
        elif img.get_typeof("icc-profile-data"):
            img.remove("icc-profile-data")
        res = ppi_tag / 25.4  # libvips stores resolution in pixels per mm
        img = img.copy(xres=res, yres=res)

        if stream:
            _watch(img, save_progress, cancel)
            _evaluate(lambda: formats.save_vips(spec, img, part, quality=quality,
                                                lossless=lossless), cancel, part)
        else:
            # Render once, then hand the pixels to the encoder.
            _watch(img, _phase(save_progress, 0, 50), cancel)
            pixels = _evaluate(img.write_to_memory, cancel)
            img = made = None
            save_pixels(np.frombuffer(pixels, np.uint8).reshape(out_h, out_w, 3),
                        _phase(save_progress, 50, 50))
        return finish(resampler)
    finally:
        img = None  # let go of the temp file so Windows can delete it
        if temp:
            _remove(temp)


def _enlarged(img, sx, sy, out_w, out_h):
    """img made sx by sy times bigger (each 1 or more), bicubic, as exactly out_w x out_h.

    libvips' own resize, when it enlarges, puts every pixel half an output
    pixel too far right and down: it tells its affine step where the input's
    pixel centres are (idx, idy = 0.5) but not the output's. Here both are
    said, so the middle of the picture stays the middle.
    """
    return img.affine([sx, 0, 0, sy], interpolate=pyvips.Interpolate.new("bicubic"),
                      oarea=[0, 0, out_w, out_h], idx=0.5, idy=0.5, odx=-0.5, ody=-0.5, extend="copy")


def _resized(img, out_w, out_h, linear):
    """img resampled to exactly out_w x out_h: Lanczos when made smaller, bicubic when made bigger.

    linear: average in linear light. The numbers are taken off the sRGB curve
    for that whatever profile the picture has, here and in dfv_core.dll alike:
    exact for sRGB, as near as makes no difference for Adobe RGB (gamma 2.2),
    and the picture stays in its own colours throughout, so any conversion to
    sRGB comes afterwards, on the finished pixels.
    """
    w, h = img.width, img.height
    sx, sy = out_w / w, out_h / h
    use_linear = linear and out_w < w
    if use_linear:
        img = img.colourspace("scrgb")
    if sx < 1 or sy < 1:    # (libvips' shrinking is exact; a side that is to grow is left for below)
        img = img.resize(min(sx, 1.0), vscale=min(sy, 1.0), kernel="lanczos3")
    if sx > 1 or sy > 1:
        wide, high = (out_w if sx > 1 else img.width), (out_h if sy > 1 else img.height)
        img = _enlarged(img, wide / img.width, high / img.height, wide, high)
    if use_linear:
        img = img.colourspace("srgb")
    if (img.width, img.height) != (out_w, out_h):
        img = img.gravity("centre", out_w, out_h, extend="copy")
    return img


def _native_resized(view, out_w, out_h, linear, threads, on_progress, cancel):
    """A level crop (a view into the picture, read in place) resampled to exactly
    out_w x out_h by dfv_core.dll: an (out_h, out_w, 3) uint8 array. The same
    kernels as _resized above: Lanczos for a side made smaller, bicubic for a
    side made bigger, so the DLL changes how long a save takes and not what
    the picture looks like."""
    h, w = view.shape[:2]
    small_w, small_h = min(out_w, w), min(out_h, h)
    grows = (small_w, small_h) != (out_w, out_h)
    if (small_w, small_h) != (w, h):
        view = native.resize(view, small_w, small_h, linear=linear and out_w < w, threads=threads,
                             cancel=cancel, on_progress=_phase(on_progress, 0, 50) if grows else on_progress)
        on_progress = _phase(on_progress, 50, 50)
    if grows:
        # Output pixel index -> pixel index in view, pixel centres on pixel centres.
        sx, sy = small_w / out_w, small_h / out_h
        view = native.affine(view, out_w, out_h, (sx, 0.0, (sx - 1) / 2, 0.0, sy, (sy - 1) / 2),
                             threads=threads, cancel=cancel, on_progress=on_progress, black_outside=False)
    return view


def _turn_area(sw, sh, box, angle, scale):
    """The upright area (x0, y0, x1, y1) of an sw x sh picture that a turned box
    is resampled from: the box and room around it for the resampling kernels."""
    cx, cy, w, h = box
    ex, ey = box_extent(w, h, angle)
    margin = max(8, math.ceil(4 / scale))
    x0 = max(0, math.floor(cx - ex - margin))
    y0 = max(0, math.floor(cy - ey - margin))
    x1 = min(sw, math.ceil(cx + ex + margin))
    y1 = min(sh, math.ceil(cy + ey + margin))
    if x1 <= x0 or y1 <= y0:
        raise ValueError("The crop box lies outside the picture, so there is nothing to save. "
                         "Move it back onto the picture.")
    return x0, y0, x1, y1


def _turn_shrink(sw, sh, box, angle, scale):
    """How _native_turned makes its working copy of a box that is to be made
    smaller: (x0, y0, x1, y1, bx, by, bw, bh, mw, mh). The part (bx, by, bw, bh)
    of the area x0..x1, y0..y1 is resized to mw x mh pixels, at exactly `scale`.
    """
    x0, y0, x1, y1 = _turn_area(sw, sh, box, angle, scale)

    def side(lo, hi, size):
        span = hi - lo
        n = max(1, math.floor(span * scale + 1e-9))     # whole pixels only
        spare = max(0.0, span - n / scale)              # so under one of them's worth of source is left out
        # It is left out where the area has a margin to lose it from. An area
        # that ends at the picture's edge on both sides loses half on each: a
        # pixel of a box inside the picture is centred at least half a pixel
        # in from that edge, so it is still on the copy.
        start = 0.0 if hi < size else spare if lo > 0 else spare / 2
        width = min(n / scale, span - start)
        while start + width > span:     # (not by a rounding error either: the DLL checks)
            width = math.nextafter(width, 0.0)
        return start, width, n

    bx, bw, mw = side(x0, x1, sw)
    by, bh, mh = side(y0, y1, sh)
    return x0, y0, x1, y1, bx, by, bw, bh, mw, mh


def _turn_shrinks(box_w, out_w):
    """Whether a turned box is made smaller in a step of its own before it is
    turned. Not when the size asked for is the box's own in whole pixels (a
    2000.4 px box saved 2000 px wide): that is the crop as it is, and goes
    through one interpolation like any crop that isn't made smaller, not two."""
    return out_w <= box_w - 1


def _turn_copy_bytes(sw, sh, box, angle, out_w):
    """Memory _native_turned takes for its working copy (none unless the box is made smaller)."""
    if not _turn_shrinks(box[2], out_w):
        return 0
    mw, mh = _turn_shrink(sw, sh, box, angle, out_w / box[2])[-2:]
    return mw * mh * 3


def _native_turned(full, box, angle, out_w, out_h, linear, threads, on_progress, cancel):
    """Straightened, resampled copy of a turned box, made by dfv_core.dll from
    pixels in memory: an (out_h, out_w, 3) uint8 array.

    The same steps, and the same geometry, as _turned_crop below. Made
    smaller: the upright area around the box is resized to the output scale
    (Lanczos, in linear light if asked), then turned (bicubic). Otherwise the
    turn and any enlarging are one bicubic step from the picture's own pixels,
    with no working copy at all. A pixel centred off the picture takes the
    edge's colour: the box is kept inside the picture, but the last row or
    column of a size rounded up can reach a hair over the edge, and must not
    come out black.
    """
    cx, cy, w, h = box
    scale = out_w / w
    if _turn_shrinks(w, out_w):
        x0, y0, x1, y1, bx, by, bw, bh, mw, mh = _turn_shrink(full.shape[1], full.shape[0], box, angle, scale)
        src = native.resize(full[y0:y1, x0:x1], mw, mh, linear=linear, threads=threads, cancel=cancel,
                            on_progress=_phase(on_progress, 0, 60), box=(bx, by, bw, bh))
        on_progress = _phase(on_progress, 60, 40)
        # The box centre in the copy just made, as a pixel index (pixel k is centred on k).
        mx, my, grow = (cx - x0 - bx) * mw / bw - 0.5, (cy - y0 - by) * mh / bh - 0.5, 1.0
    else:
        src, mx, my, grow = full, cx - 0.5, cy - 0.5, scale
    t = math.radians(angle)
    a, b = math.cos(t) / grow, math.sin(t) / grow
    # Output pixel index -> pixel index in src: a turn about the box centre, which lands mid-output.
    ox, oy = out_w / 2 - 0.5, out_h / 2 - 0.5
    matrix = (a, -b, mx - a * ox + b * oy,
              b, a, my - b * ox - a * oy)
    return native.affine(src, out_w, out_h, matrix, threads=threads, cancel=cancel,
                         on_progress=on_progress, black_outside=False)


def _turned_crop(img, box, angle, out_w, out_h, linear, temp, room, on_progress, cancel):
    """Straightened, resampled copy of a turned box. Returns (image, temp file or None).

    Made smaller: the upright area around the box is first resized to the
    output scale (Lanczos, the same as a level crop), and the turn is then done
    on that much smaller image with bicubic interpolation. Made bigger: the
    turn and the enlarging are one bicubic step from the area's own pixels.
    The area is held in RAM when it takes no more than `room` bytes, otherwise
    in a temporary file.
    """
    cx, cy, w, h = box
    scale = out_w / w
    shrink = _turn_shrinks(w, out_w)
    x0, y0, x1, y1 = _turn_area(img.width, img.height, box, angle, scale)
    region = img.extract_area(x0, y0, x1 - x0, y1 - y0)

    use_linear = linear and shrink
    if use_linear:
        region = region.colourspace("scrgb")
    if shrink:
        region = region.resize(scale, kernel="lanczos3")
    if use_linear:
        region = region.colourspace("srgb")
    _watch(region, on_progress, cancel)
    if region.width * region.height * region.bands <= room:
        mid = _evaluate(region.copy_memory, cancel)
        temp = None
    else:
        _evaluate(lambda: region.write_to_file(temp), cancel, temp)
        mid = pyvips.Image.new_from_file(temp)
    region = None

    # Box centre in the area just made, as a pixel index (pixel k is centred on
    # k), and what is still to be scaled: nothing if the area was shrunk above.
    done = scale if shrink else 1.0
    grow = scale / done
    mx = (cx - x0) * done - 0.5
    my = (cy - y0) * done - 0.5
    if shrink:
        # libvips' resize makes a whole number of pixels and centres them on the
        # area: when the area times the scale is not whole, everything sits half
        # the difference further in.
        mx += (mid.width - (x1 - x0) * scale) / 2
        my += (mid.height - (y1 - y0) * scale) / 2
    t = math.radians(angle)
    c, s = math.cos(t), math.sin(t)
    # Forward transform: the box's own axes (cos, sin) and (-sin, cos) become x and y.
    a, b, cc, d = c * grow, s * grow, -s * grow, c * grow
    odx = (out_w / 2 - 0.5) - (a * mx + b * my)
    ody = (out_h / 2 - 0.5) - (cc * mx + d * my)
    turned = mid.affine([a, b, cc, d], oarea=[0, 0, out_w, out_h], odx=odx, ody=ody,
                        interpolate=pyvips.Interpolate.new("bicubic"), extend="copy")
    return turned, temp
