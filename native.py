"""The Python side of dfv_core.dll, the app's native routines (Rust, in native/).

    available                       False when the DLL is missing or too old: use the slower paths
    half(a)                         half-size copy for the zoom pyramid
    png_write(path, arr, ...)       PNG written on every core
    png_read_slabs(path)            where such a PNG's slabs are, or None for any other file
    png_read_slab(buffer, info, index, out)   decode one slab (from any thread)
    resize(src, out_w, out_h, ...)  Lanczos resize, optionally in linear light
    turned_crop(full, box, angle, out_w, out_h, ...)   straightened copy of a turned box

Pixels are (height, width, 3) uint8 numpy arrays. Views into a bigger array
(a crop) go in without being copied: the DLL reads them through a pointer and
the distance between rows. ctypes lets go of Python's lock for every call, so
other threads keep running.

`cancel` is a threading.Event and `on_progress` takes 0..100; both are served
on the calling thread, about every 20 ms. A cancelled call raises
formats.Cancelled (this module's own Cancelled when formats isn't there).
"""
import ctypes
import math
import mmap
import os
import sys
import zlib

import numpy as np

try:
    from formats import Cancelled
except ImportError:           # used on its own, or imported while formats is still loading
    class Cancelled(Exception):
        """The user cancelled the work."""

ABI = 2                       # the interface this file was written for (dfv_version() >> 16)
PNG_ICC_MAX = 16 << 20        # no colour profile is bigger; a file that says so is a decompression bomb
SSE2, SSE41, AVX2 = 1, 2, 3   # cpu_level() / set_cpu_limit()

available = False
why_unavailable = None        # for diagnostics when available is False
_lib = None

_PROGRESS = ctypes.CFUNCTYPE(ctypes.c_int, ctypes.c_void_p, ctypes.c_double)


class _PngInfo(ctypes.Structure):
    _fields_ = [("width", ctypes.c_uint32), ("height", ctypes.c_uint32),
                ("rows_per", ctypes.c_uint32), ("version", ctypes.c_uint32),
                ("n_slabs", ctypes.c_uint32),
                ("phys_x", ctypes.c_uint32), ("phys_y", ctypes.c_uint32), ("phys_unit", ctypes.c_uint32),
                ("icc_offset", ctypes.c_uint64), ("icc_len", ctypes.c_uint64)]


def _load():
    lib = ctypes.CDLL(os.path.join(os.path.dirname(os.path.abspath(__file__)), "dfv_core.dll"))
    lib.dfv_version.restype = ctypes.c_uint32    # AttributeError: a DLL from before version 2
    lib.dfv_version.argtypes = []
    version = lib.dfv_version()
    if version >> 16 != ABI:
        raise OSError(f"dfv_core.dll speaks interface {version >> 16}, this app needs {ABI}")
    p, ss, i32, u32, u64, f64, size = (ctypes.c_void_p, ctypes.c_ssize_t, ctypes.c_int32, ctypes.c_uint32,
                                       ctypes.c_uint64, ctypes.c_double, ctypes.c_size_t)

    def declare(name, *argtypes, restype=i32):
        fn = getattr(lib, name)
        fn.restype, fn.argtypes = restype, list(argtypes)

    declare("dfv_last_error", ctypes.c_char_p, size, restype=size)
    declare("dfv_cpu_level")
    declare("dfv_set_cpu_limit", i32)
    declare("dfv_threads")
    declare("dfv_half_rgb8", p, ss, p, ss, i32, i32)
    declare("dfv_png_write", ctypes.c_char_p, p, ss, i32, i32, ctypes.c_char_p, size, f64,
            i32, i32, i32, i32, i32, p, _PROGRESS, p, ctypes.POINTER(u64), ctypes.POINTER(u32))
    declare("dfv_png_scan", p, size, ctypes.POINTER(_PngInfo), ctypes.POINTER(u64), size)
    declare("dfv_png_read_slab", p, size, u64, u64, i32, i32, i32, p, ss)
    declare("dfv_png_release_scratch", restype=None)
    declare("dfv_resize_rgb8", p, ss, i32, i32, f64, f64, f64, f64, p, ss, i32, i32,
            i32, u32, i32, i32, i32, p, _PROGRESS, p)
    declare("dfv_affine_rgb8", p, ss, i32, i32, p, ss, i32, i32, ctypes.POINTER(f64), u32, i32, p, _PROGRESS, p)
    return lib


try:
    _lib = _load()
    available = True
except (OSError, AttributeError) as exc:
    why_unavailable = f"{type(exc).__name__}: {exc}"


# ---------------------------------------------------------------------------
# Shared plumbing
# ---------------------------------------------------------------------------

def _need():
    if _lib is None:
        raise RuntimeError(f"dfv_core.dll can't be used ({why_unavailable}); check native.available first")
    return _lib


def _last_error():
    buf = ctypes.create_string_buffer(600)
    _lib.dfv_last_error(buf, len(buf))
    return buf.value.decode("utf-8", "replace")


def _cancelled():
    """The exception for a cancelled call: formats.Cancelled whenever that module is loaded."""
    global Cancelled
    cls = getattr(sys.modules.get("formats"), "Cancelled", None)
    if isinstance(cls, type) and issubclass(cls, BaseException):
        Cancelled = cls       # formats was still loading when this module was imported
    return Cancelled()


def _rgb8(a, what="the image"):
    """The array as the DLL wants it: (h, w, 3) uint8, 3-byte pixels, rows any distance apart.
    Copies only when the layout can't be passed as it is (wrong type, mirrored, every other pixel)."""
    a = np.asarray(a)
    if a.ndim != 3 or a.shape[2] != 3 or a.shape[0] < 1 or a.shape[1] < 1:
        raise ValueError(f"{what} must be a (height, width, 3) array with at least one pixel, not {a.shape}")
    if a.dtype != np.uint8 or a.strides[1] != 3 or a.strides[2] != 1 or a.strides[0] < a.shape[1] * 3:
        a = np.ascontiguousarray(a, np.uint8)
    return a


def _writable(out, shape, what="out"):
    if (not isinstance(out, np.ndarray) or out.dtype != np.uint8 or out.shape != shape
            or out.strides[1:] != (3, 1) or out.strides[0] < shape[1] * 3 or not out.flags.writeable):
        raise ValueError(f"{what} must be a writable {shape} uint8 array of packed RGB rows")
    return out


def _run(call, cancel, on_progress, span=(0.0, 100.0)):
    """Run call(callback) -> code, serving progress and cancel from the DLL's callback
    (which arrives on this thread), and turn the code into a return or an exception."""
    failure = []
    shown = [None]
    lo, hi = span

    def step(_user, percent):
        try:
            if on_progress is not None:
                value = lo + (hi - lo) * percent / 100.0
                if value != shown[0]:
                    shown[0] = value
                    on_progress(value)
            return 1 if cancel is not None and cancel.is_set() else 0
        except BaseException as exc:      # nothing may be raised through native code
            failure.append(exc)
            return 1

    if cancel is not None and cancel.is_set():
        raise _cancelled()
    quiet = cancel is None and on_progress is None
    code = call(_PROGRESS() if quiet else _PROGRESS(step))
    if failure:
        raise failure[0]
    if code == 1:
        raise _cancelled()
    return code


def cpu_level():
    """The instruction set in use: SSE2 (1), SSE41 (2) or AVX2 (3)."""
    return _need().dfv_cpu_level()


def set_cpu_limit(level=0):
    """Hold the DLL to SSE2, SSE41 or AVX2 at most; 0 lifts the limit. For tests and for
    ruling a fast path out when chasing a bug. Returns the level now in use."""
    return _need().dfv_set_cpu_limit(int(level))


def pool_threads():
    """Threads in the DLL's shared pool (one per logical CPU); `threads` above that changes nothing."""
    return _need().dfv_threads()


# ---------------------------------------------------------------------------
# Zoom pyramid
# ---------------------------------------------------------------------------

def half(a):
    """Half-size copy of an (h, w, 3) uint8 array: each pixel the rounded mean of a 2x2 block,
    (a + b + c + d + 2) >> 2. An odd last row or column is left out."""
    lib = _need()
    a = np.asarray(a)
    if a.ndim != 3 or a.shape[2] != 3:
        raise ValueError(f"half() needs a (height, width, 3) array, not {a.shape}")
    h, w = a.shape[0] // 2, a.shape[1] // 2
    out = np.empty((h, w, 3), np.uint8)
    if h == 0 or w == 0:
        return out
    a = _rgb8(a)
    code = lib.dfv_half_rgb8(a.ctypes.data, a.strides[0], out.ctypes.data, out.strides[0], w, h)
    if code != 0:
        raise ValueError(_last_error())
    return out


# ---------------------------------------------------------------------------
# PNG
# ---------------------------------------------------------------------------

def png_write(path, arr, icc=None, ppi=None, threads=8, effort=5, cancel=None, on_progress=None,
              sub_only=False):
    """Write (h, w, 3) uint8 pixels as a PNG on `threads` cores. Any program opens the file;
    this app reads it back in parallel (png_read_slabs).

    effort    1 (fastest) to 9 (smallest) for the parts that need zlib; noise-like parts are
              Huffman-coded whatever it is. 5 is never slower than the old Python writer.
    icc, ppi  colour profile (bytes) and resolution to record; without a profile the file says sRGB.
    sub_only  write the older layout (every row filtered with "Sub"), which app versions
              before this DLL also read in parallel. Files are about 8% bigger.
    A file that could not be finished (cancelled, disk full) is deleted.
    Returns {'bytes': file size, 'lz_slabs': how many slabs zlib took}.
    """
    lib = _need()
    arr = _rgb8(arr)
    h, w = arr.shape[:2]
    icc = bytes(icc) if icc else None
    size, lz = ctypes.c_uint64(0), ctypes.c_uint32(0)
    name = os.fspath(path).encode("utf-8")
    try:
        ppi = float(ppi) if ppi else 0.0
    except (TypeError, ValueError, OverflowError):
        ppi = 0.0

    def call(callback):
        return lib.dfv_png_write(name, arr.ctypes.data, arr.strides[0], w, h, icc, len(icc) if icc else 0,
                                 ppi, 1 if sub_only else 5, 0, max(1, min(9, int(effort))), 0, max(1, int(threads)),
                                 None, callback, None, ctypes.byref(size), ctypes.byref(lz))

    code = _run(call, cancel, on_progress)
    if code == -1:
        raise OSError(f"The PNG file could not be written: {_last_error()}")
    if code != 0:
        raise ValueError(_last_error())
    return {"bytes": size.value, "lz_slabs": lz.value}


def png_read_slabs(path):
    """If the PNG at `path` was written slab by slab (by png_write, or by the app's older
    Python writer), where its slabs are; otherwise None, and the file should be opened the
    ordinary way. None also covers a slab file that ends early or whose chunks don't add up.

    Returns {'width', 'height', 'rows_per', 'version', 'icc', 'ppi', 'slabs': [(offset, length), ...]}.
    Only the chunk headers are read, so this is quick for a file of any size.
    """
    lib = _need()
    try:
        fh = open(path, "rb")
    except OSError:
        return None
    with fh:
        try:
            mm = mmap.mmap(fh.fileno(), 0, access=mmap.ACCESS_READ)
        except (ValueError, OSError):     # an empty file can't be mapped
            return None
        with mm:
            view = np.frombuffer(mm, np.uint8)
            try:
                found = _PngInfo()
                if lib.dfv_png_scan(view.ctypes.data, view.size, ctypes.byref(found), None, 0) != 0:
                    return None
                pairs = (ctypes.c_uint64 * (2 * found.n_slabs))()
                if lib.dfv_png_scan(view.ctypes.data, view.size, ctypes.byref(found), pairs, found.n_slabs) != 0:
                    return None
            finally:
                del view                  # or the mapping can't be closed
            icc = None
            if 0 < found.icc_len <= PNG_ICC_MAX:
                # A profile that claims to unpack to more than any profile is, is not unpacked.
                inflate = zlib.decompressobj()
                try:
                    icc = inflate.decompress(mm[found.icc_offset:found.icc_offset + found.icc_len], PNG_ICC_MAX)
                except zlib.error:
                    icc = None
                if not inflate.eof:
                    icc = None
    ppi = found.phys_x * 0.0254 if found.phys_unit == 1 else None
    if ppi is not None and not 1 <= ppi <= 100_000:   # nonsense in the file is not passed on
        ppi = None
    return {"width": found.width, "height": found.height, "rows_per": found.rows_per,
            "version": found.version, "icc": icc, "ppi": ppi,
            "slabs": [(pairs[2 * i], pairs[2 * i + 1]) for i in range(found.n_slabs)]}


def png_read_slab(buffer, info, index, out):
    """Decode slab `index` of a PNG into out, a (rows, width, 3) uint8 array (a view is fine).

    buffer  the whole file: an mmap, bytes, or anything else with the buffer interface
    info    what png_read_slabs returned for it
    Safe to call from many threads at once. A slab that is damaged (its checksum fails, it
    unpacks to the wrong size, a filter is impossible) raises ValueError with a message for
    the user; it never comes back as wrong pixels, and it can't unpack to more than its rows.
    """
    lib = _need()
    width, rows_per = info["width"], info["rows_per"]
    rows = min(rows_per, info["height"] - index * rows_per)
    offset, length = info["slabs"][index]
    _writable(out, (rows, width, 3))
    src = np.frombuffer(buffer, np.uint8)
    try:
        code = lib.dfv_png_read_slab(src.ctypes.data, src.size, offset, length, 1 if index == 0 else 0,
                                     rows, width, out.ctypes.data, out.strides[0])
    finally:
        del src       # a traceback must not keep the caller's memory map open
    if code != 0:
        raise ValueError(_last_error())


def png_release_scratch():
    """Free the calling thread's decode buffer (one slab's worth; kept until the thread ends otherwise)."""
    _need().dfv_png_release_scratch()


# ---------------------------------------------------------------------------
# Resize and turned crops
# ---------------------------------------------------------------------------

def resize(src, out_w, out_h, linear=False, threads=8, cancel=None, on_progress=None, box=None, out=None,
           _span=(0.0, 100.0)):
    """Lanczos3 resize of `src` to out_w x out_h; returns a new (out_h, out_w, 3) uint8 array.

    linear  average in linear light (sRGB curve) instead of on the stored values
    box     (x, y, w, h) in pixels of `src`, fractions allowed: only that part becomes the
            output, and the kernels still read the real pixels around it. None = all of it.
            To treat a crop's edge as the picture's edge, pass the slice src[y:y+h, x:x+w].
    out     write into this array instead of making one
    """
    lib = _need()
    src = _rgb8(src)
    h, w = src.shape[:2]
    out_w, out_h = int(out_w), int(out_h)
    if out_w < 1 or out_h < 1:
        raise ValueError(f"can't resize to {out_w} x {out_h} pixels")
    x, y, bw, bh = (0.0, 0.0, float(w), float(h)) if box is None else map(float, box)
    out = np.empty((out_h, out_w, 3), np.uint8) if out is None else _writable(out, (out_h, out_w, 3))

    def call(callback):
        return lib.dfv_resize_rgb8(src.ctypes.data, src.strides[0], w, h, x, y, bw, bh,
                                   out.ctypes.data, out.strides[0], out_w, out_h,
                                   0, 1 if linear else 0, max(1, int(threads)), 0, 0, None, callback, None)

    if _run(call, cancel, on_progress, _span) != 0:
        raise ValueError(_last_error())
    return out


def affine(src, out_w, out_h, matrix, threads=8, cancel=None, on_progress=None, black_outside=True, out=None,
           _span=(0.0, 100.0)):
    """Bicubic (Catmull-Rom) affine resample; returns a new (out_h, out_w, 3) uint8 array.

    matrix  (m0 .. m5) maps an output pixel index to a source pixel index (pixel k is centred
            on k): sx = m0*x + m1*y + m2, sy = m3*x + m4*y + m5. It should not shrink the
            picture (nothing is averaged): resize first, then turn.
    black_outside  output pixels centred off the source are black, as libvips' affine leaves
            them; False repeats the edge colour instead.
    """
    lib = _need()
    src = _rgb8(src)
    h, w = src.shape[:2]
    out_w, out_h = int(out_w), int(out_h)
    if out_w < 1 or out_h < 1:
        raise ValueError(f"can't make a picture of {out_w} x {out_h} pixels")
    out = np.empty((out_h, out_w, 3), np.uint8) if out is None else _writable(out, (out_h, out_w, 3))
    m = (ctypes.c_double * 6)(*matrix)

    def call(callback):
        return lib.dfv_affine_rgb8(src.ctypes.data, src.strides[0], w, h, out.ctypes.data, out.strides[0],
                                   out_w, out_h, m, 2 if black_outside else 0, max(1, int(threads)),
                                   None, callback, None)

    if _run(call, cancel, on_progress, _span) != 0:
        raise ValueError(_last_error())
    return out


def _turn_plan(sw, sh, box, angle, out_w):
    """The upright area of the source around a turned box, and its size at the output scale."""
    cx, cy, w, h = box
    scale = out_w / w
    t = math.radians(angle)
    c, s = abs(math.cos(t)), abs(math.sin(t))
    ex, ey = (w * c + h * s) / 2, (w * s + h * c) / 2
    margin = max(8, math.ceil(4 / scale))      # room for the resampling kernels
    x0 = max(0, math.floor(cx - ex - margin))
    y0 = max(0, math.floor(cy - ey - margin))
    x1 = min(sw, math.ceil(cx + ex + margin))
    y1 = min(sh, math.ceil(cy + ey + margin))
    if x1 <= x0 or y1 <= y0:
        raise ValueError("The crop box lies outside the picture.")
    if abs(scale - 1) > 1e-9:
        # Whole output pixels only, at exactly `scale`: the sliver of source left over
        # on the right and bottom lies inside the margin.
        mw = max(1, math.floor((x1 - x0) * scale + 1e-9))
        mh = max(1, math.floor((y1 - y0) * scale + 1e-9))
    else:
        scale, mw, mh = 1.0, x1 - x0, y1 - y0
    return x0, y0, x1, y1, scale, mw, mh


def turned_crop_bytes(shape, box, angle, out_w, out_h):
    """Memory turned_crop needs for the same arguments, in bytes: its working copy of the
    area around the box at the output scale, plus the result. `shape` is full.shape."""
    x0, y0, x1, y1, scale, mw, mh = _turn_plan(shape[1], shape[0], box, angle, out_w)
    return (0 if scale == 1.0 else mw * mh * 3) + int(out_w) * int(out_h) * 3


def turned_crop(full, box, angle, out_w, out_h, linear=False, threads=8, cancel=None, on_progress=None):
    """Straightened, resampled copy of a turned box; returns (out_h, out_w, 3) uint8.

    box     (cx, cy, w, h): centre and size of the box in pixels of `full`
    angle   degrees the box is turned, positive = clockwise; the box's top edge becomes
            the result's top edge
    linear  average in linear light when the box is being made smaller
    The same two steps, with the same meaning of box and angle, as imaging._turned_crop: the
    upright area around the box is resized to the output scale (Lanczos), then turned (bicubic).
    The output scale is out_w / w in both directions. Outside the picture the result is black.
    """
    full = _rgb8(full)
    out_w, out_h = int(out_w), int(out_h)
    cx, cy = box[0], box[1]
    x0, y0, x1, y1, scale, mw, mh = _turn_plan(full.shape[1], full.shape[0], box, angle, out_w)
    region = full[y0:y1, x0:x1]
    if scale != 1.0:
        mid = resize(region, mw, mh, linear=linear and scale < 1, threads=threads, cancel=cancel,
                     on_progress=on_progress, _span=(0.0, 50.0),
                     box=(0.0, 0.0, min(mw / scale, x1 - x0), min(mh / scale, y1 - y0)))
        span = (50.0, 100.0)
    else:
        mid, span = region, (0.0, 100.0)
    # Box centre in the resized area, as a pixel index (pixel k is centred on k).
    mx = (cx - x0) * scale - 0.5
    my = (cy - y0) * scale - 0.5
    t = math.radians(angle)
    c, s = math.cos(t), math.sin(t)
    # Output index -> index in `mid`: a turn about the box centre, which lands mid-output.
    ox, oy = out_w / 2 - 0.5, out_h / 2 - 0.5
    matrix = (c, -s, mx - c * ox + s * oy,
              s, c, my - s * ox - c * oy)
    return affine(mid, out_w, out_h, matrix, threads=threads, cancel=cancel, on_progress=on_progress,
                  _span=span)
