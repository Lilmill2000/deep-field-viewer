"""Image engine for Deep Field Viewer.

Loading: the picture is decoded straight into RAM as 8-bit RGB, together with
a pyramid of half-size copies for fast zooming. TIFF strips and tiles, FITS
and PNGs written by this app are decoded on every CPU core at once; JPEG, PNG,
WebP, GIF, AVIF and SVG stream through libvips; everything else is decoded
whole by the library formats.py picks for it.

Saving: crops are resampled by libvips (Lanczos) from the copy already in RAM,
so a save never has to read the file again, and are written in any format in
formats.SAVE. Images too big to hold in RAM are streamed from disk instead.
"""

import ctypes
import gc
import hashlib
import io
import math
import mmap
import os
import threading
import time
import traceback
from concurrent.futures import ThreadPoolExecutor

import numpy as np
import pyvips
import tifffile
from PIL import Image, ImageCms

import formats
from formats import Cancelled

# The zoom pyramid's inner loop, in Rust (the native folder builds dfv_core.dll).
# Without the DLL, OpenCV does the same job if it happens to be installed, and
# numpy if not.
_native = _native_half = cv2 = None
try:
    _native = ctypes.CDLL(os.path.join(os.path.dirname(os.path.abspath(__file__)), "dfv_core.dll"))
    _native_half = _native.dfv_half_rgb8
    _native_half.restype = None
    _native_half.argtypes = [ctypes.c_void_p, ctypes.c_ssize_t, ctypes.c_void_p, ctypes.c_ssize_t,
                             ctypes.c_int, ctypes.c_int]
except (OSError, AttributeError):
    _native = _native_half = None
    try:
        import cv2
        cv2.setNumThreads(1)  # the loader already runs one task per core
    except ImportError:
        cv2 = None

# libvips' operation cache would hand back an earlier load of a file with the
# same name (stale after the file is rewritten) and keep files open, which
# stops Windows deleting temp files. Every operation here is a one-off anyway.
pyvips.cache_set_max(0)

BAND = 128                  # rows decoded per task; 2**MAX_LEVELS, so bands halve cleanly
MAX_LEVELS = 7
RAM_SHARE = 0.6             # most of the free memory an image may take
WORK_SHARE = 0.5            # most of what is then still free that the decoders may use while loading
PREVIEW_MAX = 3000          # longest side of the cached preview, px
SVG_MAX_SIDE = 32_767       # the drawing library's own limit; its memory grows with the canvas
PPI_MAX = 25_400_000        # a pixel per nanometre: the most libvips records, and inside PNG's and BMP's range
IN_RAM_LIMIT = 8 * 1024**3  # largest intermediate image kept in memory during an export

CACHE_DIR = os.path.join(os.environ.get("LOCALAPPDATA", os.path.expanduser("~")),
                         "DeepFieldViewer", "previews")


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


def srgb_profile_bytes():
    return ImageCms.ImageCmsProfile(ImageCms.createProfile("sRGB")).tobytes()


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
        if a.strides[1] != 3 or a.strides[2] != 1:
            a = np.ascontiguousarray(a)
        out = np.empty((h // 2, w // 2, 3), np.uint8)
        _native_half(a.ctypes.data, a.strides[0], out.ctypes.data, out.strides[0], w // 2, h // 2)
        return out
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


def _to_srgb8(img):
    """Any libvips image as 3-band 8-bit."""
    if img.hasalpha():
        img = img.flatten(background=[0, 0, 0])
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


def _forget_frames(exc):
    """Empty the stack frames an exception (and whatever led to it) still holds,
    so the buffers and file mappings its code was working on are released now."""
    seen = set()
    while exc is not None and id(exc) not in seen:
        seen.add(id(exc))
        traceback.clear_frames(exc.__traceback__)
        exc = exc.__cause__ or exc.__context__


def _upright(a, turn):
    """Pixels stored sideways or mirrored (EXIF orientation 2-8), turned the right way up."""
    if turn == 2:
        return a[:, ::-1]
    if turn == 3:
        return a[::-1, ::-1]
    if turn == 4:
        return a[::-1]
    t = a.transpose(1, 0, 2)
    return {5: t, 6: t[:, ::-1], 7: t[::-1, ::-1], 8: t[::-1]}.get(turn, a)


class ImageStore:
    """An image held in RAM: levels[k] is the picture at 1/2**k scale.

    Opening returns at once; the pixels arrive on background threads. `version`
    goes up as bands land, `done` is set when loading has finished (check
    `error`), and `band_done[b]` says whether rows b*band_h.. are in place.
    """

    def __init__(self, path):
        self.path = os.path.abspath(path)
        self.width = self.height = 0
        self.icc = None
        self.profile = None
        self.grey = False         # the file has one colour channel (held here as R = G = B)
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
        self._lock = threading.Lock()
        self._bands_left = 0

    # -- opening -------------------------------------------------------------

    @classmethod
    def open(cls, path, workers=None, ram=None):
        """Read the header, reserve memory and start loading in the background.

        Formats that can only be decoded whole (JPEG XL, JPEG 2000, PSD ...)
        are decoded here, before this returns: call it off the UI thread.
        """
        self = cls(path)
        workers = workers or worker_count()
        ram = ram if ram is not None else available_ram()
        ext = os.path.splitext(self.path)[1].lower()
        order = [self._plan_tiff, self._plan_png, self._plan_fits, self._plan_vips,
                 lambda: self._plan_array(workers, ram)]
        if ext in formats.ARRAY_FIRST:
            order.insert(0, order.pop())
        plan, problems = None, []
        for planner in order:
            try:
                plan = planner()
            except (MemoryError, formats.Damaged) as exc:
                _forget_frames(exc)     # so the reader lets go of the file now
                raise
            except Exception as exc:
                # Keep the reason, not the reader's stack: its frames hold the file
                # open (libvips, Pillow), and through this list would hold this
                # store too, until the garbage collector next came round.
                _forget_frames(exc)
                problems.append(exc.with_traceback(None))
            if plan is not None:
                break
        if plan is None:
            # "No room for it" says the most; then the array decoders' reasons, then libvips'.
            error = (next((p for p in problems if isinstance(p, formats.TooBig)), None)
                     or next((p for p in problems if isinstance(p, ValueError)), None) or problems[0])
            try:
                raise error
            finally:
                del error, problems     # or the error would hold this frame, and the frame the error
        try:
            if self.width < 1 or self.height < 1:
                raise ValueError("The file says the picture has no pixels, so there is nothing "
                                 "to show. It is probably damaged.")
            self._allocate(ram, plan.get("pixels"))
            if plan["kind"] in ("tiff", "png", "raw", "fits"):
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
        except BaseException:
            if plan.get("tif") is not None:
                plan["tif"].close()
            raise
        if plan.get("turn", 1) != 1 and self.top > 0:
            # Turning it upright needs the whole picture in memory: show it as stored.
            if plan["turn"] >= 5:
                self.width, self.height = self.height, self.width
            plan["turn"] = 1
            self._allocate(ram)
        self.profile = profile_name(self.icc)
        threading.Thread(target=self._load, args=(plan, workers), daemon=True).start()
        return self

    def _plan_tiff(self):
        """A parallel plan for a grey or RGB TIFF of 8 or 16 bits, or None."""
        try:
            tif = tifffile.TiffFile(self.path)
        except Exception:
            return None
        try:
            page = tif.pages[0]
            samples = page.samplesperpixel
            usable = (page.photometric in (tifffile.PHOTOMETRIC.RGB, tifffile.PHOTOMETRIC.MINISBLACK)
                      and page.dtype in (np.uint8, np.uint16) and 1 <= samples <= 4
                      and (samples == 1 or page.planarconfig == tifffile.PLANARCONFIG.CONTIG)
                      and len(page.shape) in (2, 3))
            turn = page.tags.get("Orientation")
            if turn is not None and int(turn.value) != 1:
                usable = False   # stored sideways (rare in TIFF): the libvips path turns it
            if not usable:
                tif.close()
                return None
            self.height, self.width = page.shape[:2]
            # The file's real depth: 10 or 12 bits arrive inside 16-bit numbers, 2 or 4 inside 8.
            self.bits = int(page.bitspersample)
            self.streamable = True
            tag = page.tags.get("InterColorProfile")
            self.icc = bytes(tag.value) if tag is not None else None
            try:
                unit = page.tags["ResolutionUnit"].value
                xres = page.tags["XResolution"].value
                per_unit = xres[0] / xres[1]
                self.ppi = sane_ppi(per_unit * {2: 1.0, 3: 2.54}[int(unit)])
            except Exception:
                self.ppi = None
            colours = 3 if page.photometric == tifffile.PHOTOMETRIC.RGB else 1
            if samples < colours:
                tif.close()
                return None
            plain = colours == samples == 3 and page.dtype == np.uint8 and self.bits == 8
            # A channel past the colour ones is transparency, flattened onto black.
            # Associated (premultiplied) alpha is already multiplied into the colour,
            # so on black the colour channels are the picture: leave that channel out.
            straight = samples > colours and tuple(page.extrasamples)[:1] != (1,)
            keep = colours + (1 if straight else 0)
            self.grey = colours == 1

            if (plain and page.compression == tifffile.COMPRESSION.NONE and not page.is_tiled
                    and page.is_contiguous and page.predictor == 1):
                offset = page.dataoffsets[0]
                tif.close()
                self.band_h = BAND
                self.how = "uncompressed TIFF"
                return {"kind": "raw", "offset": offset}

            seg_h = page.tilelength if page.is_tiled else min(page.rowsperstrip, self.height)
            # Every strip (or tile) the height calls for must be listed. A file that
            # claims more rows than it has strips for is damaged or hostile (a few
            # bytes can claim billions of rows, one task per band): leave it to libvips.
            across = -(-self.width // page.tilewidth) if page.is_tiled else 1
            if min(len(page.dataoffsets), len(page.databytecounts)) < -(-self.height // seg_h) * across:
                tif.close()
                return None
            band_h = math.lcm(seg_h, BAND)
            by_rows = band_h > 4096
            if by_rows:
                # Strips (or tile rows) whose height shares no handy multiple with
                # the pyramid's bands are decoded one task each, and a band's
                # pyramid is built once every strip touching it has landed.
                if seg_h > 4096:
                    tif.close()   # e.g. one giant compressed strip: nothing to run in parallel
                    return None
                band_h = BAND
            # Make sure this build can decode the compression before committing to it.
            first = next((i for i, n in enumerate(page.databytecounts) if n), None)
            if first is not None:
                with open(self.path, "rb") as fh:
                    start = page.dataoffsets[first]
                    # read(n) reserves n bytes up front, and the tag can claim far
                    # more than the file holds.
                    room = max(0, os.fstat(fh.fileno()).st_size - start)
                    fh.seek(start)
                    page.decode(fh.read(min(page.databytecounts[first], room)), first)
            self.band_h = band_h
            depth = "" if self.bits == 8 else f"{self.bits}-bit "
            self.how = f"{depth}{page.compression.name.replace('ADOBE_', '').lower()} TIFF"
            # Memory one worker needs beyond the picture itself: a decoded strip or
            # tile, and as much again while that is brought to 8-bit RGB.
            piece = seg_h * (page.tilewidth if page.is_tiled else self.width) * samples * page.dtype.itemsize
            return {"kind": "tiff", "tif": tif, "page": page, "seg_h": seg_h, "plain": plain,
                    "keep": keep, "depth": self.bits, "by_rows": by_rows,
                    "scratch": piece if plain else 2 * piece}
        except Exception:
            tif.close()
            return None

    def _plan_png(self):
        """A PNG written by this app can be read back on every core."""
        info = formats.read_png_slabs(self.path)
        if info is None or info["rows_per"] % BAND or info["rows_per"] > 4096:
            return None
        self.width, self.height = info["width"], info["height"]
        self.icc, self.ppi = info["icc"], sane_ppi(info["ppi"])
        self.bits, self.grey = 8, False
        self.band_h = info["rows_per"]
        self.streamable = True
        self.how = "parallel PNG"
        # Each worker inflates one slab (a filter byte and three colour bytes a pixel).
        return {"kind": "png", "slabs": info["slabs"],
                "scratch": self.band_h * (1 + self.width * 3)}

    def _plan_fits(self):
        with open(self.path, "rb") as fh:
            if fh.read(6) != b"SIMPLE":
                return None
        info = formats.fits_open(self.path)
        self.width, self.height = info["width"], info["height"]
        self.bits = abs(info["bitpix"])
        self.icc = self.ppi = None
        self.grey = False   # no profile to read it through, so one plane is simply R = G = B
        self.band_h = BAND
        self.how = f"{self.bits}-bit FITS"
        # A worker's own share: the band's raw numbers as float64, and the stretch's workings.
        return {"kind": "fits", "info": info, "scratch": BAND * self.width * 16}

    def _plan_array(self, workers, ram):
        """Formats that are decoded in one go: the pixels come back with the plan."""
        pixels, info = formats.decode(self.path, threads=workers, budget=ram * RAM_SHARE)
        self.height, self.width = pixels.shape[:2]
        self.icc, self.bits, self.grey = info["icc"], info["bits"], info.get("grey", False)
        self.band_h = BAND
        self.how = info["how"]
        return {"kind": "array", "pixels": pixels}

    def _plan_vips(self):
        claim = formats.png_size_impossible(self.path)
        if claim:
            raise formats.Damaged(f"The file says the picture is {claim[0]:,} x {claim[1]:,} px, but "
                                  "the file is far too small to hold that many pixels. It is damaged "
                                  "or only partly downloaded: get a fresh copy of it.")
        img = pyvips.Image.new_from_file(self.path)
        loader = img.get("vips-loader") if img.get_typeof("vips-loader") else "libvips"
        if loader.startswith("svgload") and max(img.width, img.height) > SVG_MAX_SIDE:
            # A drawing has no pixel size of its own, and a few bytes can ask
            # for a canvas of any size.
            raise ValueError(f"This SVG drawing asks for a {img.width:,} x {img.height:,} px canvas; "
                             f"the most this app draws is {SVG_MAX_SIDE:,} px a side. Open it in "
                             "a drawing program and export it as a smaller picture.")
        # A phone or camera held sideways stores the picture as the sensor saw it,
        # with a note saying which way is up.
        turn = img.get("orientation") if img.get_typeof("orientation") else 1
        turn = turn if isinstance(turn, int) and 2 <= turn <= 8 else 1
        self.width, self.height = (img.height, img.width) if turn >= 5 else (img.width, img.height)
        self.icc = img.get("icc-profile-data") if img.get_typeof("icc-profile-data") else None
        self.bits = {"uchar": 8, "char": 8, "ushort": 16, "short": 16}.get(img.format, 32)
        self.grey = img.bands - (1 if img.hasalpha() else 0) == 1
        ppi = img.xres * 25.4
        self.ppi = sane_ppi(ppi) if ppi > 26 else None   # 25.4 is libvips' stand-in for "not recorded"
        self.band_h = BAND
        self.streamable = True
        self.how = loader.replace("load", "").upper() + " via libvips"
        return {"kind": "vips", "turn": turn}

    def _to_vips(self, plan, ram):
        """Swap a parallel plan for libvips' reader, which needs room for only a few rows."""
        tif = plan.pop("tif", None)
        if tif is not None:
            tif.close()
        try:
            plan = self._plan_vips()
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
        w, h = self.width, self.height
        deepest = max(0, min(MAX_LEVELS, int(math.log2(max(1, max(w, h) / 256)))))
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
        mm = view = None
        tasks = []
        try:
            bands = range(len(self.band_done))
            with ThreadPoolExecutor(workers) as pool:
                if plan["kind"] == "vips":
                    self._load_vips(pool, tasks, plan.get("turn", 1))
                else:
                    if plan["kind"] == "raw":
                        raw = np.memmap(self.path, np.uint8, "r", plan["offset"],
                                        (self.height, self.width, 3))
                        fill = lambda target, y0, y1: np.copyto(target, raw[y0:y1])
                    elif plan["kind"] == "array":
                        fill = lambda target, y0, y1: None   # the pixels are in place already
                    elif plan["kind"] == "fits":
                        fill = self._fits_filler(plan["info"])
                    else:
                        with open(self.path, "rb") as fh:
                            mm = mmap.mmap(fh.fileno(), 0, access=mmap.ACCESS_READ)
                        view = memoryview(mm)
                        fill = (self._png_filler(plan, view) if plan["kind"] == "png"
                                else self._tiff_filler(plan, view))
                    if plan.get("by_rows"):
                        tasks += self._row_tasks(plan["seg_h"], fill, pool)
                    else:
                        tasks += [pool.submit(self._band, b, fill) for b in bands]
                    self._wait(tasks)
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
                future = fill = raw = None   # the last holders of a memory-mapped TIFF or FITS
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
        plain, keep, depth = plan["plain"], plan["keep"], plan["depth"]

        def fill(target, y0, y1):
            first, last = y0 // seg_h * across, math.ceil(y1 / seg_h) * across
            for i in range(first, min(last, len(offsets))):
                if not counts[i]:
                    continue  # a hole in a sparse file: stays black
                seg, (_, _, y, x, _), shape = decode(view[offsets[i]:offsets[i] + counts[i]], i)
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
                if not plain:   # grey, not 8 bits deep, or with transparency
                    seg = formats.to_rgb8(seg[:, :, :keep], depth)[0]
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
        slabs, width, band_h = plan["slabs"], self.width, self.band_h

        def fill(target, y0, y1):
            b = y0 // band_h
            offset, size = slabs[b]
            formats.read_png_slab(view[offset:offset + size], b == 0, y1 - y0, width, target)
        return fill

    def _fits_filler(self, info):
        data, planes, height = info["data"], info["planes"], self.height
        stretch = formats.fits_stretch(info)

        def fill(target, y0, y1):
            # FITS counts rows from the bottom of the picture.
            for c in range(planes):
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

    def _load_vips(self, pool, futures, turn=1):
        """Anything the fast path can't take: libvips decodes top to bottom on
        one thread, and the pyramid is built on the others as rows arrive."""
        img = _to_srgb8(pyvips.Image.new_from_file(self.path, access="sequential"))
        if turn != 1:
            # Decode as stored, then turn it upright into place.
            stored = np.frombuffer(img.write_to_memory(), np.uint8)
            np.copyto(self.levels[0], _upright(stored.reshape(img.height, img.width, 3), turn))
            del stored
            futures += [pool.submit(self._band, b, lambda target, y0, y1: None)
                        for b in range(len(self.band_done))]
            self._wait(futures)
            return
        region = pyvips.Region.new(img)
        for b in range(len(self.band_done)):
            if self.cancelled:
                break
            y0 = b * self.band_h
            y1 = min(self.height, y0 + self.band_h)
            rows = np.frombuffer(region.fetch(0, y0, self.width, y1 - y0), np.uint8)
            rows = rows.reshape(y1 - y0, self.width, 3)
            if self.top == 0:
                self.levels[0][y0:y1] = rows
                rows = self.levels[0][y0:y1]
            futures.append(pool.submit(self._pyramid, b, rows))
        self._wait(futures)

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
# Preview cache (shown instantly the next time the same file is opened)
# ---------------------------------------------------------------------------

def preview_cache_path(path):
    st = os.stat(path)
    key = f"{os.path.abspath(path)}|{st.st_size}|{st.st_mtime_ns}|{PREVIEW_MAX}"
    return os.path.join(CACHE_DIR, hashlib.sha1(key.encode("utf-8")).hexdigest() + ".jpg")


def save_preview(store):
    """Write the small cached preview for a loaded image, if it has none yet."""
    try:
        cache = preview_cache_path(store.path)
        if os.path.exists(cache) or store.error or store.cancelled:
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
        os.makedirs(CACHE_DIR, exist_ok=True)
        part = cache + ".part"
        img.jpegsave(part, Q=90)
        os.replace(part, cache)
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
    for _ in range(20):
        gc.collect()
        try:
            os.remove(path)
            return
        except FileNotFoundError:
            return
        except OSError:
            time.sleep(0.1)


def colour_plan(icc, colour, fmt, grey=False):
    """What to do about colour when saving: (convert to sRGB?, profile to embed, note).

    grey: the source has one colour channel (its pixels are held as R = G = B).
    """
    name = profile_name(icc)
    srgb = srgb_profile_bytes() if fmt.icc else None
    if not icc:
        return False, srgb, "no profile in source; tagged as sRGB" if fmt.icc else "no profile in source"
    space = bytes(icc[16:20])   # what kind of numbers the profile describes
    if name == "unreadable profile" or (space == b"GRAY" and not grey):
        # Damaged, or a one-channel profile on a colour picture: there is nothing to convert with.
        return False, srgb, f"{name} can't be used; pixels unchanged" + (", tagged as sRGB" if fmt.icc else "")
    if space == b"GRAY":        # the file written has three channels, so a grey profile is never kept
        return True, srgb, f"converted {name} to sRGB"
    if space != b"RGB ":
        # CMYK, Lab ...: the pixels were brought to sRGB when the file was read,
        # so the profile no longer describes them.
        return False, srgb, f"converted {name} to sRGB"
    if profile_is_srgb(icc):
        return False, (icc if fmt.icc else None), f"kept {name}"
    if colour == "srgb" or not fmt.icc or not profile_is_print_ready(name):
        return True, srgb, f"converted {name} to sRGB"
    return False, icc, f"kept {name}"


def check_size(fmt, width, height):
    """Raise ValueError when a format can't hold a picture this big."""
    if fmt.max_side and max(width, height) > fmt.max_side:
        raise ValueError(
            f"{fmt.label.split(' (')[0]} can't hold more than {fmt.max_side:,} px on a side "
            f"(this is {width:,} x {height:,}). Use TIFF or PNG, or a smaller size.")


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
    Returns a dict describing what was written.
    """
    started = time.time()
    if fmt not in formats.SAVE:
        raise ValueError(f"unknown format {fmt!r}")
    spec = formats.SAVE[fmt]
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
    if not in_ram:
        img = pyvips.Image.new_from_file(path, access="sequential")
        grey = img.bands - (1 if img.hasalpha() else 0) == 1
        # The same road to 8-bit sRGB as the loader takes, so the file matches the screen.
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
    check_size(spec, out_w, out_h)
    if ppi_tag is None:
        if store is not None:
            own = store.ppi
        else:   # a path: libvips has read what the file records (25.4 is its "not recorded")
            own = round(img.xres * 25.4, 4) if img.xres * 25.4 > 26 else None
        ppi_tag = sane_ppi(own) or 96.0
    convert, embed, colour_note = colour_plan(icc, colour, spec, grey)
    threads = worker_count()
    part = out_path + ".part"
    raw = out_w * out_h * 3

    def finish(resampled):
        if cancel is not None and cancel.is_set():
            _remove(part)
            raise Cancelled()
        os.replace(part, out_path)
        return {"path": out_path, "width": out_w, "height": out_h, "ppi": ppi_tag,
                "bytes": os.path.getsize(out_path), "seconds": time.time() - started,
                "resampled": resampled, "colour": colour_note, "from_ram": in_ram,
                "format": spec.label}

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
    if in_ram and is_level(angle) and not convert and spec.saver == "array":
        x, y, w, h = axis_crop_pixels(box, store.width, store.height)
        if (w, h) == (out_w, out_h):
            img = None
            save_pixels(store.full[y:y + h, x:x + w], on_progress)
            return finish(False)

    temp = None
    try:
        if is_level(angle):
            x, y, w, h = axis_crop_pixels(box, img.width, img.height)
            img = img.extract_area(x, y, w, h)
            resampled = (out_w, out_h) != (w, h)
            if resampled:
                use_linear = linear and out_w < w
                if use_linear:
                    img = img.colourspace("scrgb")
                img = img.resize(out_w / w, vscale=out_h / h, kernel="lanczos3")
                if use_linear:
                    img = img.colourspace("srgb")
                if (img.width, img.height) != (out_w, out_h):
                    img = img.gravity("centre", out_w, out_h, extend="copy")
            save_progress = on_progress
        else:
            resampled = True
            temp = f"{out_path}.{os.getpid()}-{time.time_ns()}.rotating.v"
            img, temp = _turned_crop(img, box, angle, out_w, out_h, linear, temp, in_ram,
                                     _phase(on_progress, 0, 70), cancel)
            save_progress = _phase(on_progress, 70, 30)

        img = img.copy()
        if convert:
            if grey and bytes(icc[16:20]) == b"GRAY":
                # A grey profile describes one channel. Given three (R = G = B),
                # libvips ignores it without a word and converts nothing.
                img = img[0].copy(interpretation="b-w")
            img.set_type(pyvips.GValue.blob_type, "icc-profile-data", icc)
            img = img.icc_transform("srgb", embedded=True).copy()
        if embed:
            img.set_type(pyvips.GValue.blob_type, "icc-profile-data", embed)
        elif img.get_typeof("icc-profile-data"):
            img.remove("icc-profile-data")
        res = ppi_tag / 25.4  # libvips stores resolution in pixels per mm
        img = img.copy(xres=res, yres=res)

        stream = spec.saver == "vips"
        if not stream and raw > min(IN_RAM_LIMIT, available_ram() * RAM_SHARE):
            if spec.key not in ("png", "tiff"):
                raise ValueError(
                    f"A {spec.label.split(' (')[0]} this big ({out_w:,} x {out_h:,} px) has to be "
                    f"built in memory, and {raw / 1024**3:.1f} GB isn't free. Use TIFF, PNG or JPEG.")
            stream = True
        if stream:
            _watch(img, save_progress, cancel)
            _evaluate(lambda: formats.save_vips(spec, img, part, quality=quality,
                                                lossless=lossless), cancel, part)
        else:
            # Render once, then hand the pixels to the encoder.
            _watch(img, _phase(save_progress, 0, 50), cancel)
            pixels = _evaluate(img.write_to_memory, cancel)
            img = None
            save_pixels(np.frombuffer(pixels, np.uint8).reshape(out_h, out_w, 3),
                        _phase(save_progress, 50, 50))
        return finish(resampled)
    finally:
        img = None  # let go of the temp file so Windows can delete it
        if temp:
            _remove(temp)


def _turned_crop(img, box, angle, out_w, out_h, linear, temp, in_ram, on_progress, cancel):
    """Straightened, resampled copy of a turned box. Returns (image, temp file or None).

    The upright area around the box is first resized to the output scale
    (Lanczos, the same as a level crop); the turn is then done on that much
    smaller image with bicubic interpolation. The resized area is held in RAM
    when it fits, otherwise in a temporary file.
    """
    cx, cy, w, h = box
    scale = out_w / w
    ex, ey = box_extent(w, h, angle)
    margin = max(8, math.ceil(4 / scale))  # room for the resampling kernels
    x0 = max(0, math.floor(cx - ex - margin))
    y0 = max(0, math.floor(cy - ey - margin))
    x1 = min(img.width, math.ceil(cx + ex + margin))
    y1 = min(img.height, math.ceil(cy + ey + margin))
    region = img.extract_area(x0, y0, x1 - x0, y1 - y0)

    use_linear = linear and scale < 1
    if use_linear:
        region = region.colourspace("scrgb")
    if abs(scale - 1) > 1e-9:
        region = region.resize(scale, kernel="lanczos3")
    if use_linear:
        region = region.colourspace("srgb")
    _watch(region, on_progress, cancel)
    if region.width * region.height * region.bands <= IN_RAM_LIMIT:
        mid = _evaluate(region.copy_memory, cancel)
        temp = None
    else:
        _evaluate(lambda: region.write_to_file(temp), cancel, temp)
        mid = pyvips.Image.new_from_file(temp)
    region = None

    # Box centre in the resized image, as a pixel index (pixel k is centred on k).
    mx = (cx - x0) * scale - 0.5
    my = (cy - y0) * scale - 0.5
    t = math.radians(angle)
    c, s = math.cos(t), math.sin(t)
    # Forward transform: the box's own axes (cos, sin) and (-sin, cos) become x and y.
    a, b, cc, d = c, s, -s, c
    odx = (out_w / 2 - 0.5) - (a * mx + b * my)
    ody = (out_h / 2 - 0.5) - (cc * mx + d * my)
    turned = mid.affine([a, b, cc, d], oarea=[0, 0, out_w, out_h], odx=odx, ody=ody,
                        interpolate=pyvips.Interpolate.new("bicubic"), extend="copy")
    return turned, temp
