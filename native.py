"""The Python side of dfv_core.dll, the app's native routines (Rust, in native/).

    available                       False when the DLL is missing or too old: use the slower paths
    half(a)                         half-size copy for the zoom pyramid
    png_write(path, arr, ...)       PNG written on every core
    png_read_slabs(path)            where such a PNG's slabs are, or None for any other file
    png_read_slab(buffer, info, index, out)   decode one slab (from any thread)
    png_probe(path)                 any PNG's header: size, pixel format, profile, resolution
    png_decode(path, out, ...)      any PNG decoded to RGB on many cores
    jpeg_count / jpeg_optimal_table / jpeg_strip   the pieces jpeg_parallel.py builds a JPEG from
    jpeg_check(head, data, restart, mcus)   are these restart intervals of a JPEG whole?
    resize(src, out_w, out_h, ...)  Lanczos resize, optionally in linear light
    turned_crop(full, box, angle, out_w, out_h, ...)   straightened copy of a turned box

`extras` says whether the DLL has the functions added after its first release (png_probe,
png_decode and the jpeg_ functions): False with an older DLL, where they raise RuntimeError
and everything else works as before.

Pixels are (height, width, 3) uint8 numpy arrays. Views into a bigger array
(a crop) go in without being copied: the DLL reads them through a pointer and
the distance between rows. ctypes lets go of Python's lock for every call, so
other threads keep running.

`cancel` is a threading.Event and `on_progress` takes 0..100; both are served
on the calling thread, about every 20 ms. A cancelled call raises
formats.Cancelled (this module's own Cancelled when formats isn't there).

A callback (on_progress, on_band) may itself call any function of this module.
The call it is inside of is waiting for it, perhaps with threads of the DLL's
pool in hand, so what the callback calls does its work on the calling thread
alone: it is right, but it is not fast. Keep callbacks short.

Pixels going in must already be uint8: an array of any other type (floats
from 0 to 1, 16-bit samples, booleans) is refused with ValueError instead of
being cut down to bytes. Paths are str, bytes or os.PathLike; a name with a
NUL character in it is refused with ValueError. Where the DLL cannot get the
working memory a call needs (its buffers for pixel rows, slabs, tables and
compressed output, which grow with the picture or the file) it raises
MemoryError and nothing else is lost: DLLs before 2.2 ended the process, and
before 2.3 png_write still did. A small allocation of a few bytes that fails
(or a thread the system will not start) still ends it, as it would anywhere.

DFV_POOL_THREADS in the environment, read when the DLL first needs its pool,
sets the number of pool threads (for tests; the default is one per core).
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
extras = False                # the DLL also has png_probe, png_decode and the jpeg_ functions
checks = False                # ... and jpeg_check (2.2)
_lib = None

_PROGRESS = ctypes.CFUNCTYPE(ctypes.c_int, ctypes.c_void_p, ctypes.c_double)
_BAND = ctypes.CFUNCTYPE(ctypes.c_int, ctypes.c_void_p, ctypes.c_int32, ctypes.c_int32)


class _PngInfo(ctypes.Structure):
    _fields_ = [("width", ctypes.c_uint32), ("height", ctypes.c_uint32),
                ("rows_per", ctypes.c_uint32), ("version", ctypes.c_uint32),
                ("n_slabs", ctypes.c_uint32),
                ("phys_x", ctypes.c_uint32), ("phys_y", ctypes.c_uint32), ("phys_unit", ctypes.c_uint32),
                ("icc_offset", ctypes.c_uint64), ("icc_len", ctypes.c_uint64)]


class _PngProbe(ctypes.Structure):
    _fields_ = [(name, ctypes.c_uint32) for name in (
                    "width", "height", "bit_depth", "color_type", "interlace", "has_trns",
                    "has_phys", "phys_x", "phys_y", "phys_unit", "srgb", "gamma")
                ] + [("icc_offset", ctypes.c_uint64), ("icc_len", ctypes.c_uint64)]


def _load():
    global extras, checks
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
    if version & 0xFFFF >= 1:     # added in 2.1; a 2.0 DLL still does all of the above
        decode_tail = (p, ss, i32, i32, u32, i32, i32, p, _BAND, p, ctypes.POINTER(u32))
        declare("dfv_png_probe", ctypes.c_char_p, ctypes.POINTER(_PngProbe))
        declare("dfv_png_probe_mem", p, size, ctypes.POINTER(_PngProbe))
        declare("dfv_png_decode", ctypes.c_char_p, *decode_tail)
        declare("dfv_png_decode_mem", p, size, *decode_tail)
        declare("dfv_png_tune", i32, size, restype=None)
        declare("dfv_png_decode_units", restype=u64)
        declare("dfv_jpeg_strip", p, ss, i32, i32, i32, i32, i32, p, p, i32, i32, p, size, ctypes.POINTER(size))
        declare("dfv_jpeg_count", p, ss, i32, i32, i32, i32, i32, p, i32, p)
        declare("dfv_jpeg_optimal_table", p, i32, p, ctypes.POINTER(i32))
        extras = True
    if version & 0xFFFF >= 2:     # added in 2.2
        declare("dfv_jpeg_check", p, size, p, size, u32, u64, ctypes.POINTER(u32))
        checks = True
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


def _need_extras():
    lib = _need()
    if not extras:
        raise RuntimeError("this dfv_core.dll is too old for this function; check native.extras first")
    return lib


def _last_error():
    buf = ctypes.create_string_buffer(600)
    _lib.dfv_last_error(buf, len(buf))
    return buf.value.decode("utf-8", "replace")


def _error(code):
    """The exception for a call the DLL refused with `code`: MemoryError when it could not
    get the memory (-5), ValueError otherwise, with the DLL's sentence."""
    return MemoryError(_last_error()) if code == -5 else ValueError(_last_error())


def _c_path(path):
    """A file name as the DLL takes it (UTF-8, ended by a NUL). str, bytes and os.PathLike
    are taken; a name with a NUL in it would be cut short there, so it is refused."""
    name = os.fsdecode(os.fspath(path))
    if "\0" in name:
        raise ValueError("embedded null character in path")
    return name.encode("utf-8")


def _cancelled():
    """The exception for a cancelled call: formats.Cancelled whenever that module is loaded."""
    global Cancelled
    cls = getattr(sys.modules.get("formats"), "Cancelled", None)
    if isinstance(cls, type) and issubclass(cls, BaseException):
        Cancelled = cls       # formats was still loading when this module was imported
    return Cancelled()


def _rgb8(a, what="the image"):
    """The array as the DLL wants it: (h, w, 3) uint8, 3-byte pixels, rows any distance apart.
    Copies only when the layout can't be passed as it is (mirrored, every other pixel).
    Pixels of another type are refused, not converted: a cast would wrap 16-bit samples
    around and turn floats from 0 to 1 into black without a word."""
    a = np.asarray(a)
    if a.ndim != 3 or a.shape[2] != 3 or a.shape[0] < 1 or a.shape[1] < 1:
        raise ValueError(f"{what} must be a (height, width, 3) array with at least one pixel, not {a.shape}")
    if a.dtype != np.uint8:
        raise ValueError(f"{what} must be 8-bit pixels (uint8), not {a.dtype}")
    if a.strides[1] != 3 or a.strides[2] != 1 or a.strides[0] < a.shape[1] * 3:
        a = np.ascontiguousarray(a)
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
        raise _error(code)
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
    A file that could not be finished (cancelled, disk full, MemoryError) is deleted.
    The workers hold at most about 1 GB at once (a picture tens of thousands of pixels
    wide is written by fewer of them at a time); MemoryError when even that can't be had.
    `path` is a str, bytes or os.PathLike; `arr` must be uint8 (ValueError otherwise,
    before anything is written).
    Returns {'bytes': file size, 'lz_slabs': how many slabs zlib took}.
    """
    lib = _need()
    arr = _rgb8(arr)
    h, w = arr.shape[:2]
    icc = bytes(icc) if icc else None
    size, lz = ctypes.c_uint64(0), ctypes.c_uint32(0)
    name = _c_path(path)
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
        raise _error(code)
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
    A slab too small to hold the rows `info` promises is refused before memory is set aside
    for them; MemoryError if a real slab's working memory can't be had.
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
        raise _error(code)


def png_release_scratch():
    """Free the calling thread's decode buffer (one slab's worth; kept until the thread ends otherwise)."""
    _need().dfv_png_release_scratch()


# -- any PNG ------------------------------------------------------------------

class PngError(ValueError):
    """A PNG that png_decode could not read (to its end). str() is a sentence for the user;
    `rows` says how many rows from the top of `out` were decoded before it went wrong, so
    the top of a damaged or cut-off picture can still be shown."""

    def __init__(self, message, rows=0):
        super().__init__(message)
        self.rows = rows


def _png_source(source):
    """(file name for the DLL, None) or (None, the file's bytes as a numpy view)."""
    if isinstance(source, (bytes, bytearray, memoryview, mmap.mmap, np.ndarray)):
        return None, np.frombuffer(source, np.uint8)
    return _c_path(source), None


def png_probe(path):
    """Look at any PNG's header. Returns None when the file is not a PNG, its header is
    damaged or cut short, or it can't be read; otherwise a dict:

      width, height   in pixels
      bit_depth       1, 2, 4, 8 or 16
      color_type      0 grey, 2 RGB, 3 palette, 4 grey + alpha, 6 RGBA
      interlace       True for an Adam7 file
      alpha           True if it has an alpha channel or a tRNS chunk (png_decode lays
                      what is transparent over its `page` colour)
      ppi             resolution from the pHYs chunk, or None (also for nonsense values)
      phys            the pHYs chunk as it is: (x, y, unit), unit 1 = per metre; or None
      srgb            the sRGB chunk's rendering intent (0-3), or None when there is none
      gamma           the gAMA chunk's value (0.45455 for an ordinary file), or None
      icc             the embedded colour profile (bytes), or None; a profile that is
                      damaged or claims to be bigger than any profile is, is None

    `path` may also be the file's bytes (bytes, a memoryview, an mmap). Only the chunks
    before the pixel data are read, so this is quick for a file of any size.
    """
    lib = _need_extras()
    found = _PngProbe()
    try:
        name, data = _png_source(path)
    except (TypeError, ValueError):     # not a path at all, or one with a NUL in it
        return None
    if data is not None:
        try:
            if data.size == 0 or lib.dfv_png_probe_mem(data.ctypes.data, data.size, ctypes.byref(found)) != 0:
                return None
        finally:
            del data          # nothing here may keep the caller's memory map open
    elif lib.dfv_png_probe(name, ctypes.byref(found)) != 0:
        return None
    icc = None
    if 0 < found.icc_len <= PNG_ICC_MAX:
        try:
            if name is None:
                packed = bytes(memoryview(path).cast("B")[found.icc_offset:found.icc_offset + found.icc_len])
            else:
                with open(path, "rb") as fh:
                    fh.seek(found.icc_offset)
                    packed = fh.read(found.icc_len)
            # A profile that claims to unpack to more than any profile is, is not unpacked.
            inflate = zlib.decompressobj()
            icc = inflate.decompress(packed, PNG_ICC_MAX)
            if not inflate.eof or not icc:
                icc = None
        except (OSError, zlib.error, ValueError, TypeError):
            icc = None
    ppi = found.phys_x * 0.0254 if found.has_phys and found.phys_unit == 1 else None
    if ppi is not None and not 1 <= ppi <= 100_000:   # nonsense in the file is not passed on
        ppi = None
    return {"width": found.width, "height": found.height, "bit_depth": found.bit_depth,
            "color_type": found.color_type, "interlace": bool(found.interlace),
            "alpha": found.color_type in (4, 6) or bool(found.has_trns), "ppi": ppi,
            "phys": (found.phys_x, found.phys_y, found.phys_unit) if found.has_phys else None,
            "srgb": found.srgb - 1 if found.srgb else None,
            "gamma": found.gamma / 100000.0 if found.gamma else None, "icc": icc}


def png_decode(path, out, page=(255, 255, 255), threads=0, band_rows=128, on_band=None, cancel=None):
    """Decode any PNG into out, a writable (height, width, 3) uint8 array of the file's size
    (png_probe gives it; a view with rows any distance apart is fine).

    Every colour type and bit depth, tRNS and Adam7 files. Grey becomes R = G = B, 16-bit
    samples keep their high byte, and what is transparent is laid over `page` (R, G, B), so
    a picture with alpha looks as it would on paper of that colour. Colour management is
    the caller's business (png_probe has the profile).

    path       the file's name, or its bytes (bytes, a memoryview, an mmap)
    threads    cores that unpack the file's one zlib stream in pieces; 0 = up to 16, 1 = do
               everything on the calling thread. Small pictures are done on one in any case.
    band_rows  how many rows on_band gets at a time (0: all of them, at the end)
    on_band    called as on_band(y0, y1) on the calling thread whenever rows y0..y1 of `out`
               are final: top to bottom, each row once. An interlaced file's rows only become
               final in its last pass.
    cancel     a threading.Event, looked at every band and at least every 20 ms

    Returns {'rows': height, 'warning': None}; 'warning' is a sentence for the user when
    every row was decoded but the file is damaged, so some pixels may be wrong: a chunk's
    checksum does not match, the end is missing, a chunk before the pixels has a name that
    is no name or is one a reader must know and this one does not, or (from DLL 2.2) the
    pixel data's own checksum, the Adler-32 that closes its zlib stream, is wrong or missing.

    A file that can't be decoded to its end (not a PNG, damaged, cut short, unreadable)
    raises PngError, a ValueError whose message is for the user and whose `rows` says how
    many rows at the top of `out` are good. A file whose size is not out's, or other
    arguments that cannot be right (a path with a NUL in it among them), raise a plain
    ValueError before anything is written. MemoryError when the working memory can't be
    had. A header that promises rows wider than the whole file could unpack to is a file
    cut short (PngError, no rows), found before any memory is set aside for such rows.
    Cancelling raises formats.Cancelled (with a `rows` attribute too).
    """
    lib = _need_extras()
    if not isinstance(out, np.ndarray) or out.ndim != 3:
        raise ValueError("out must be a writable (height, width, 3) uint8 array of packed RGB rows")
    _writable(out, (out.shape[0], out.shape[1], 3))
    height, width = out.shape[:2]
    if height < 1 or width < 1:
        raise ValueError("out must hold at least one pixel")
    r, g, b = (int(v) for v in page)
    if not all(0 <= v <= 255 for v in (r, g, b)):
        raise ValueError(f"page must be three values from 0 to 255, not {page!r}")
    name, data = _png_source(path)
    failure = []

    def band(_user, y0, y1):
        try:
            if on_band is not None and y1 > y0:     # an empty band only asks "go on?"
                on_band(y0, y1)
            return 1 if cancel is not None and cancel.is_set() else 0
        except BaseException as exc:      # nothing may be raised through native code
            failure.append(exc)
            return 1

    if cancel is not None and cancel.is_set():
        raise _cancelled()
    callback = _BAND() if on_band is None and cancel is None else _BAND(band)
    rows = ctypes.c_uint32(0)
    tail = (out.ctypes.data, out.strides[0], width, height, (r << 16) | (g << 8) | b, max(0, int(threads)),
            max(0, int(band_rows)), None, callback, None, ctypes.byref(rows))
    try:
        if data is None:
            code = lib.dfv_png_decode(name, *tail)
        else:
            code = lib.dfv_png_decode_mem(data.ctypes.data, data.size, *tail)
    finally:
        del data              # a traceback must not keep the caller's memory map open
    if failure:
        raise failure[0]
    if code == 0:
        return {"rows": rows.value, "warning": None}
    if code == 3:
        return {"rows": rows.value, "warning": _last_error()}
    if code == 1:
        stopped = _cancelled()
        stopped.rows = rows.value
        raise stopped
    if code == -2:
        raise ValueError(_last_error())
    if code == -5:
        raise MemoryError(_last_error())
    raise PngError(_last_error(), rows.value)


def _png_tune(key, value):
    """For tests: the decoder's sizing knobs (see dfv_png_tune in native/src/png/read/mod.rs);
    value 0 puts a knob back to automatic. They apply to every decode in the process."""
    _need_extras().dfv_png_tune(int(key), int(value))


def _png_decode_units():
    """For tests: how many pieces of the zlib stream the pool's workers unpacked ahead in
    this thread's last png_decode (0 when it ran on one thread)."""
    return _need_extras().dfv_png_decode_units()


# ---------------------------------------------------------------------------
# JPEG strips (jpeg_parallel.py turns them into files)
# ---------------------------------------------------------------------------

def _jpeg_pixels(strip):
    """(pointer, row distance, width, rows, bands) of a strip: (rows, width, 3) RGB or
    (rows, width) grey, uint8, pixels side by side, rows any distance apart."""
    if not isinstance(strip, np.ndarray) or strip.dtype != np.uint8 or strip.ndim not in (2, 3):
        raise ValueError("a JPEG strip is a (rows, width, 3) or (rows, width) uint8 array")
    bands = 1 if strip.ndim == 2 else strip.shape[2]
    if (bands not in (1, 3) or strip.strides[1:] != ((3, 1) if strip.ndim == 3 else (1,))
            or strip.strides[0] < strip.shape[1] * bands or strip.shape[0] < 1 or strip.shape[1] < 1):
        raise ValueError("a JPEG strip's pixels must lie side by side (copy the strip first)")
    return strip.ctypes.data, strip.strides[0], strip.shape[1], strip.shape[0], bands


def _jpeg_table(a, shape, what):
    if not isinstance(a, np.ndarray) or a.dtype != np.uint8 or a.shape != shape or not a.flags.c_contiguous:
        raise ValueError(f"{what} must be a contiguous {shape} uint8 array")
    return a.ctypes.data


def jpeg_count(strip, hs, vs, quant, freq, restart_rows=1):
    """Count the Huffman symbols jpeg_strip would write for a strip.

    strip         (rows, width, 3) RGB or (rows, width) grey, uint8; a view into a bigger
                  picture is read in place. `rows` is a multiple of the MCU height (8 * vs)
                  except for a picture's last strip.
    hs, vs        luma sampling: 1,1 (4:4:4) 2,1 (4:2:2) 2,2 (4:2:0); grey takes 1,1
    quant         (2, 64) uint8: the luma and chroma quantisation tables in zigzag order,
                  as a DQT segment stores them
    freq          (4, 256) uint64 counters that are added to: DC luma, AC luma, DC chroma,
                  AC chroma, by symbol
    restart_rows  as for jpeg_strip (the counts depend on it)
    """
    lib = _need_extras()
    if not isinstance(freq, np.ndarray) or freq.dtype != np.uint64 or freq.shape != (4, 256) \
            or not freq.flags.c_contiguous or not freq.flags.writeable:
        raise ValueError("freq must be a writable contiguous (4, 256) uint64 array")
    data, stride, width, rows, bands = _jpeg_pixels(strip)
    code = lib.dfv_jpeg_count(data, stride, width, rows, bands, int(hs), int(vs),
                              _jpeg_table(quant, (2, 64), "quant"), int(restart_rows), freq.ctypes.data)
    if code != 0:
        raise _error(code)


def jpeg_optimal_table(freq, ensure=0):
    """The Huffman table libjpeg would build from 256 symbol counts (no code longer than
    16 bits, none all ones).

    ensure   0: only symbols that were counted get a code; 1: every DC symbol gets one;
             2: every AC symbol gets one (for counts taken from a sample of the picture,
             so that nothing in the rest of it is without a code).
    Returns (table, used): 272 uint8 (16 counts, then the symbols, zero padded: a DHT
    segment's payload after its first byte is table[:16 + used]) and the number of symbols.
    """
    lib = _need_extras()
    counts = np.ascontiguousarray(freq, np.uint64)
    if counts.shape != (256,):
        raise ValueError("a Huffman table is built from 256 counts")
    table = np.zeros(272, np.uint8)
    used = ctypes.c_int32(0)
    if lib.dfv_jpeg_optimal_table(counts.ctypes.data, int(ensure), table.ctypes.data, ctypes.byref(used)) != 0:
        raise ValueError(_last_error())
    return table, used.value


def jpeg_strip(strip, hs, vs, quant, tables, out, restart_rows=1, first_marker=0):
    """Compress a strip of pixels to JPEG entropy-coded bytes: no header, ending on a whole
    byte, exactly what libjpeg-turbo writes for the same pixels and tables. Strips written
    one after another with a restart marker between them are one JPEG scan.

    strip, hs, vs, quant   as for jpeg_count
    tables        (4, 272) uint8: the Huffman tables for DC luma, AC luma, DC chroma, AC
                  chroma, each as jpeg_optimal_table returns it (or the standard ones)
    out           a writable uint8 array for the bytes; strip.size + 64 KiB is nearly always
                  enough, padded width * padded rows * bands * 7 + 4096 always
    restart_rows  put a restart marker after every so many MCU rows inside the strip (0: none)
    first_marker  the number of the first of those markers (they count on from it, modulo 8)

    Returns the number of bytes written, or -1 if `out` is too small (nothing in it is of use).
    Tables without a code for a value the strip needs (a table built from another picture's
    counts, or from counts taken with a different restart_rows) raise ValueError: nothing
    is written then, where a 2.1 DLL wrote a strip no decoder can read.
    Safe to call from many threads at once, each with its own `out`.
    """
    lib = _need_extras()
    if not isinstance(out, np.ndarray) or out.dtype != np.uint8 or out.ndim != 1 \
            or not out.flags.c_contiguous or not out.flags.writeable:
        raise ValueError("out must be a writable contiguous 1-D uint8 array")
    data, stride, width, rows, bands = _jpeg_pixels(strip)
    written = ctypes.c_size_t(0)
    code = lib.dfv_jpeg_strip(data, stride, width, rows, bands, int(hs), int(vs),
                              _jpeg_table(quant, (2, 64), "quant"), _jpeg_table(tables, (4, 272), "tables"),
                              int(restart_rows), int(first_marker), out.ctypes.data, out.size,
                              ctypes.byref(written))
    if code == 4:
        return -1
    if code != 0:
        raise _error(code)
    return written.value


def jpeg_check(head, data, restart, mcus):
    """Look at a run of a JPEG's restart intervals without decoding them: how many are not
    what they must be? An interval is whole when its Huffman codes, read with the file's own
    tables, give exactly its MCUs and use exactly its bytes. A decoder draws a damaged
    interval as best it can and says nothing; this finds what libjpeg would warn about if it
    were asked, and a little more: most damage of dozens of bytes, about one flipped bit in
    five (the codes fall back into step, and a bit that only changes a coefficient's value
    leaves no trace: a JPEG has no checksums). Costs a few percent of decoding.

    head     the file's header up to and including the scan header (bytes)
    data     the compressed bytes of whole intervals, restart markers between them, nothing
             after the last: bytes or a contiguous uint8 array (not copied)
    restart  MCUs in an interval (the DRI value); mcus: MCUs in all of `data`

    Returns the number of intervals found wanting (0: none). ValueError for a header that
    is not a one-scan Huffman JPEG's. Safe to call from many threads at once.
    Needs native.checks (a 2.2 DLL): RuntimeError otherwise.
    """
    lib = _need()
    if not checks:
        raise RuntimeError("this dfv_core.dll is too old for jpeg_check; check native.checks first")
    head = bytes(head)
    view = np.frombuffer(data, np.uint8) if not isinstance(data, np.ndarray) else data
    if view.dtype != np.uint8 or view.ndim != 1 or not view.flags.c_contiguous:
        raise ValueError("data must be bytes or a contiguous 1-D uint8 array")
    bad = ctypes.c_uint32(0)
    try:
        code = lib.dfv_jpeg_check(head, len(head), view.ctypes.data if view.size else None, view.size,
                                  int(restart), int(mcus), ctypes.byref(bad))
    finally:
        del view
    if code != 0:
        raise _error(code)
    return bad.value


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

    code = _run(call, cancel, on_progress, _span)
    if code != 0:
        raise _error(code)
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

    code = _run(call, cancel, on_progress, _span)
    if code != 0:
        raise _error(code)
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
    The output scale is out_w / w in both directions. A pixel centred off the picture takes
    the colour of the edge, as in imaging._native_turned: a box that reaches the edge, with
    a size rounded up (533 x 400 of an 800 x 600 picture), has its last row a hair past it,
    and that row came out black. Keep the box inside the picture; one wholly outside it is
    refused (ValueError).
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
                  black_outside=False, _span=span)
