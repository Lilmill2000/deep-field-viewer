"""Image engine for Deep Field Viewer.

Loading: a TIFF made of independently compressed strips or tiles is decoded
on every CPU core at once, straight into RAM, together with a pyramid of
half-size copies for fast zooming. Anything else is read through libvips.

Exporting: crops are resampled by libvips (Lanczos) from the copy already in
RAM, so an export never has to read the file again. Images too big to hold
in RAM are streamed from disk instead.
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
from concurrent.futures import ThreadPoolExecutor

import numpy as np
import pyvips
import tifffile
from PIL import ImageCms

try:
    import cv2
    cv2.setNumThreads(1)  # the loader already runs one task per core
except ImportError:       # optional: only speeds up building the zoom pyramid
    cv2 = None

# libvips' operation cache would hand back an earlier load of a file with the
# same name (stale after the file is rewritten) and keep files open, which
# stops Windows deleting temp files. Every operation here is a one-off anyway.
pyvips.cache_set_max(0)

BAND = 128                  # rows decoded per task; 2**MAX_LEVELS, so bands halve cleanly
MAX_LEVELS = 7
RAM_SHARE = 0.6             # most of the free memory an image may take
PREVIEW_MAX = 3000          # longest side of the cached preview, px
JPEG_MAX_SIDE = 65535       # hard limit of the JPEG format
IN_RAM_LIMIT = 8 * 1024**3  # largest intermediate image kept in memory during an export

CACHE_DIR = os.path.join(os.environ.get("LOCALAPPDATA", os.path.expanduser("~")),
                         "DeepFieldViewer", "previews")


class Cancelled(Exception):
    pass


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


def srgb_profile_bytes():
    return ImageCms.ImageCmsProfile(ImageCms.createProfile("sRGB")).tobytes()


# ---------------------------------------------------------------------------
# Loading
# ---------------------------------------------------------------------------

def _half(a):
    """Half-size copy of an (h, w, 3) uint8 array: each pixel the mean of a 2x2 block."""
    h, w = a.shape[0] & ~1, a.shape[1] & ~1
    if h == 0 or w == 0:
        return np.empty((h // 2, w // 2, a.shape[2]), np.uint8)
    a = a[:h, :w]
    if cv2 is not None:
        # Same arithmetic as below, about ten times faster.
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
        """Read the header, reserve memory and start loading in the background."""
        self = cls(path)
        plan = self._plan_tiff()
        if plan is None:
            plan = self._plan_vips()
        self._allocate(ram if ram is not None else available_ram())
        threading.Thread(target=self._load, args=(plan, workers or worker_count()),
                         daemon=True).start()
        return self

    def _plan_tiff(self):
        """A fast-path plan for a plain 8-bit RGB TIFF, or None."""
        try:
            tif = tifffile.TiffFile(self.path)
        except Exception:
            return None
        try:
            page = tif.pages[0]
            plain = (page.photometric == tifffile.PHOTOMETRIC.RGB and page.bitspersample == 8
                     and page.samplesperpixel == 3 and page.dtype == np.uint8
                     and page.planarconfig == tifffile.PLANARCONFIG.CONTIG
                     and len(page.shape) == 3 and page.shape[2] == 3)
            if not plain:
                tif.close()
                return None
            self.height, self.width = page.shape[:2]
            tag = page.tags.get("InterColorProfile")
            self.icc = bytes(tag.value) if tag is not None else None
            self.profile = profile_name(self.icc)

            if (page.compression == tifffile.COMPRESSION.NONE and not page.is_tiled
                    and page.is_contiguous and page.predictor == 1):
                offset = page.dataoffsets[0]
                tif.close()
                self.band_h = BAND
                self.how = "uncompressed TIFF"
                return {"kind": "raw", "offset": offset}

            seg_h = page.tilelength if page.is_tiled else min(page.rowsperstrip, self.height)
            band_h = math.lcm(seg_h, BAND)
            if band_h > 4096:
                tif.close()   # e.g. one giant compressed strip: nothing to run in parallel
                return None
            # Make sure this build can decode the compression before committing to it.
            first = next((i for i, n in enumerate(page.databytecounts) if n), None)
            if first is not None:
                with open(self.path, "rb") as fh:
                    fh.seek(page.dataoffsets[first])
                    page.decode(fh.read(page.databytecounts[first]), first)
            self.band_h = band_h
            self.how = f"{page.compression.name.replace('ADOBE_', '').lower()} TIFF"
            return {"kind": "tiff", "tif": tif, "page": page, "seg_h": seg_h}
        except Exception:
            tif.close()
            return None

    def _plan_vips(self):
        img = pyvips.Image.new_from_file(self.path)
        self.width, self.height = img.width, img.height
        self.icc = img.get("icc-profile-data") if img.get_typeof("icc-profile-data") else None
        self.profile = profile_name(self.icc)
        self.band_h = BAND
        self.how = "libvips"
        return {"kind": "vips"}

    def _allocate(self, ram):
        w, h = self.width, self.height
        deepest = max(0, min(MAX_LEVELS, int(math.log2(max(1, max(w, h) / 256)))))
        sizes = [(h >> k) * (w >> k) * 3 for k in range(deepest + 1)]
        top = 0
        while top < deepest and sum(sizes[top:]) > ram * RAM_SHARE:
            top += 1
        self.top = top
        # zeros() only reserves; Windows hands out the pages as they are written.
        self.levels = [np.zeros((h >> k, w >> k, 3), np.uint8) if k >= top else None
                       for k in range(deepest + 1)]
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
        try:
            bands = range(len(self.band_done))
            with ThreadPoolExecutor(workers) as pool:
                if plan["kind"] == "vips":
                    self._load_vips(pool)
                else:
                    if plan["kind"] == "raw":
                        raw = np.memmap(self.path, np.uint8, "r", plan["offset"],
                                        (self.height, self.width, 3))
                        fill = lambda target, y0, y1: np.copyto(target, raw[y0:y1])
                    else:
                        with open(self.path, "rb") as fh:
                            mm = mmap.mmap(fh.fileno(), 0, access=mmap.ACCESS_READ)
                        view = memoryview(mm)
                        fill = self._tiff_filler(plan, view)
                    for future in [pool.submit(self._band, b, fill) for b in bands]:
                        future.result()
            if not self.cancelled:
                self.load_seconds = time.perf_counter() - started
        except BaseException as exc:
            self.error = exc
        finally:
            if view is not None:
                view.release()
            if mm is not None:
                mm.close()
            if plan.get("tif") is not None:
                plan["tif"].close()
            self.done.set()
            self.version += 1

    def _tiff_filler(self, plan, view):
        page, seg_h = plan["page"], plan["seg_h"]
        offsets, counts, decode = page.dataoffsets, page.databytecounts, page.decode
        across = math.ceil(self.width / page.tilewidth) if page.is_tiled else 1

        def fill(target, y0, y1):
            first, last = y0 // seg_h * across, math.ceil(y1 / seg_h) * across
            for i in range(first, min(last, len(offsets))):
                if not counts[i]:
                    continue  # a hole in a sparse file: stays black
                seg, (_, _, y, x, _), shape = decode(view[offsets[i]:offsets[i] + counts[i]], i)
                if seg is None:
                    continue
                seg = seg.reshape(shape[-3], shape[-2], shape[-1])
                # Tiles on the right and bottom edges hang over the picture.
                rows = min(seg.shape[0], y1 - y)
                cols = min(seg.shape[1], self.width - x)
                target[y - y0:y - y0 + rows, x:x + cols] = seg[:rows, :cols]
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

    def _load_vips(self, pool):
        """Anything the fast path can't take: libvips decodes top to bottom on
        one thread, and the pyramid is built on the others as rows arrive."""
        img = _to_srgb8(pyvips.Image.new_from_file(self.path, access="sequential"))
        region = pyvips.Region.new(img)
        futures = []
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
        for future in futures:
            future.result()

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
    return lambda p: on_progress(start + p * span / 100)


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


def export_image(source, out_path, box, out_size, ppi_tag, angle=0.0, fmt="jpeg",
                 quality=100, colour="auto", linear=False, on_progress=None, cancel=None):
    """Cut a (possibly turned) box out of an image, resample it to out_size, write out_path.

    source    an ImageStore (its in-RAM pixels are used when it holds full
              resolution) or a file path (streamed from disk)
    box       (cx, cy, w, h): centre and size of the crop in image pixels
    out_size  (width, height) of the file to write, in pixels
    ppi_tag   resolution recorded in the file (pixels per inch)
    angle     degrees the box is turned, positive = clockwise; the export is
              straightened so the box's top edge becomes the picture's top
    fmt       'jpeg' | 'tiff' | 'png'
    colour    'auto' keeps sRGB / Adobe RGB and converts anything else to sRGB;
              'srgb' always converts to sRGB
    linear    average in linear light when downsampling
    Returns a dict describing what was written.
    """
    started = time.time()
    out_w, out_h = (int(v) for v in out_size)
    if fmt not in ("jpeg", "tiff", "png"):
        raise ValueError(f"unknown format {fmt!r}")
    if fmt == "jpeg" and max(out_w, out_h) > JPEG_MAX_SIDE:
        raise ValueError(
            f"JPEG can't hold more than {JPEG_MAX_SIDE:,} px on a side "
            f"(this export is {out_w:,} x {out_h:,}). Use TIFF or a smaller size.")

    in_ram = False
    if isinstance(source, ImageStore):
        while not source.done.wait(0.1):
            if cancel is not None and cancel.is_set():
                raise Cancelled()
        if source.error:
            raise source.error
        if source.full is not None:
            img = source.vips_image()
            in_ram = True
        path = source.path
    else:
        path = source
    if not in_ram:
        img = pyvips.Image.new_from_file(path, access="sequential")
        if img.hasalpha():
            img = img.flatten(background=[0, 0, 0])
        if img.format != "uchar":
            img = img.cast("uchar", shift=True)  # printers and screens work in 8 bits
    icc = img.get("icc-profile-data") if img.get_typeof("icc-profile-data") else None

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
        if icc is not None and not img.get_typeof("icc-profile-data"):
            img = img.copy()
            img.set_type(pyvips.GValue.blob_type, "icc-profile-data", icc)

        has_profile = img.get_typeof("icc-profile-data") != 0
        name = profile_name(img.get("icc-profile-data")) if has_profile else None
        if not has_profile:
            img = img.copy()
            img.set_type(pyvips.GValue.blob_type, "icc-profile-data", srgb_profile_bytes())
            colour_note = "no profile in source; tagged as sRGB"
        elif colour == "srgb" or not profile_is_print_ready(name):
            if "srgb" in name.lower():
                colour_note = f"kept {name}"
            else:
                img = img.icc_transform("srgb", embedded=True)
                colour_note = f"converted {name} to sRGB"
        else:
            colour_note = f"kept {name}"

        res = ppi_tag / 25.4  # libvips stores resolution in pixels per mm
        img = img.copy(xres=res, yres=res)
        _watch(img, save_progress, cancel)

        part = out_path + ".part"
        raw = out_w * out_h * 3
        if fmt == "jpeg":
            _evaluate(lambda: img.jpegsave(part, Q=int(quality), subsample_mode="off",
                                           optimize_coding=True), cancel, part)
        elif fmt == "png":
            _evaluate(lambda: img.pngsave(part, compression=6), cancel, part)
        elif raw <= IN_RAM_LIMIT:
            # Render once, then compress the strips on every core.
            pixels = _evaluate(img.write_to_memory, cancel)
            arr = np.frombuffer(pixels, np.uint8).reshape(out_h, out_w, 3)
            final_icc = img.get("icc-profile-data")
            rows = max(16, min(512, (4 * 1024**2) // (out_w * 3)))
            try:
                tifffile.imwrite(part, arr, photometric="rgb", compression="lzw", predictor=True,
                                 rowsperstrip=rows, maxworkers=worker_count(),
                                 iccprofile=bytes(final_icc), resolution=(ppi_tag, ppi_tag),
                                 resolutionunit="INCH", metadata=None,
                                 bigtiff=raw > 3_500_000_000)
            except BaseException:
                _remove(part)
                raise
        else:
            _evaluate(lambda: img.tiffsave(part, compression="lzw", predictor="horizontal",
                                           resunit="inch", xres=res, yres=res, bigtiff=True),
                      cancel, part)
        if cancel is not None and cancel.is_set():
            _remove(part)
            raise Cancelled()
        os.replace(part, out_path)
    finally:
        img = None  # let go of the temp file so Windows can delete it
        if temp:
            _remove(temp)

    return {
        "path": out_path,
        "width": out_w,
        "height": out_h,
        "ppi": ppi_tag,
        "bytes": os.path.getsize(out_path),
        "seconds": time.time() - started,
        "resampled": resampled,
        "colour": colour_note,
        "from_ram": in_ram,
    }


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
