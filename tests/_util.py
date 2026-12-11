"""Shared by the tests: the engine on sys.path, a scratch folder that is removed
at exit, and builders for small test files (ICC profiles, FITS, PNG chunks)."""
import atexit
import ctypes
import os
import shutil
import struct
import sys
import tempfile
import zlib
from ctypes import wintypes

# The engine under test: this repository, or another copy named in DFV_ENGINE
# (handy for checking that a test really fails on an older version).
REPO = os.environ.get("DFV_ENGINE") or os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, REPO)

import numpy as np          # noqa: E402

import formats              # noqa: E402
import imaging as im        # noqa: E402

TMP = tempfile.mkdtemp(prefix="dfv-test-")
atexit.register(shutil.rmtree, TMP, True)


def tmp(name):
    return os.path.join(TMP, name)


def load(path, timeout=30, **kw):
    """Open a file and wait for loading to end. The store comes back whether the
    load worked or not (look at store.error); a load that never ends fails here."""
    store = im.ImageStore.open(path, **kw)
    assert store.done.wait(timeout), f"{os.path.basename(path)}: loading never finished"
    return store


def opened(path, timeout=30, **kw):
    """Open a file that must load without error."""
    store = load(path, timeout, **kw)
    assert store.error is None, f"{os.path.basename(path)}: {store.error!r}"
    return store


def raises(kind, work, *args, **kw):
    """Run work(*args, **kw), which must raise `kind`; the exception comes back."""
    try:
        work(*args, **kw)
    except kind as exc:
        return exc
    raise AssertionError(f"{getattr(work, '__name__', work)} did not raise {kind.__name__}")


def can_delete(path):
    """True when Windows lets the file go, i.e. nothing holds it open or mapped."""
    try:
        os.remove(path)
        return True
    except OSError:
        return False


def photo(h, w, seed=1):
    """A smooth colourful (h, w, 3) uint8 picture with a little noise: compresses
    like a photograph and has no two rows alike."""
    rng = np.random.default_rng(seed)
    yy, xx = np.mgrid[:h, :w]
    base = np.dstack([xx * 255 // max(1, w - 1), yy * 255 // max(1, h - 1), (xx + yy) * 255 // max(1, w + h - 2)])
    return np.clip(base + rng.integers(-6, 7, (h, w, 3)), 0, 255).astype(np.uint8)


def halved(a, times):
    for _ in range(times):
        a = im._half(a)
    return a


def pyramid_ok(store):
    """Every level held is the half-size copy of the one above."""
    return all((store.levels[k] == im._half(store.levels[k - 1])[:store.levels[k].shape[0],
                                                                 :store.levels[k].shape[1]]).all()
               for k in range(max(1, store.top + 1), len(store.levels)))


# -- memory -------------------------------------------------------------------

class _Counters(ctypes.Structure):
    _fields_ = [("cb", wintypes.DWORD), ("PageFaultCount", wintypes.DWORD),
                ("PeakWorkingSetSize", ctypes.c_size_t), ("WorkingSetSize", ctypes.c_size_t),
                ("QuotaPeakPagedPoolUsage", ctypes.c_size_t), ("QuotaPagedPoolUsage", ctypes.c_size_t),
                ("QuotaPeakNonPagedPoolUsage", ctypes.c_size_t), ("QuotaNonPagedPoolUsage", ctypes.c_size_t),
                ("PagefileUsage", ctypes.c_size_t), ("PeakPagefileUsage", ctypes.c_size_t)]


def peak_mb():
    """The most memory this process has had in use (peak working set), in MB."""
    k32 = ctypes.WinDLL("kernel32")
    k32.GetCurrentProcess.restype = wintypes.HANDLE
    k32.K32GetProcessMemoryInfo.argtypes = [wintypes.HANDLE, ctypes.c_void_p, wintypes.DWORD]
    counters = _Counters()
    counters.cb = ctypes.sizeof(counters)
    k32.K32GetProcessMemoryInfo(k32.GetCurrentProcess(), ctypes.byref(counters), counters.cb)
    return counters.PeakWorkingSetSize / 2**20


def limit_memory(gb):
    """Cap what this process may commit, so a test file that asks for the moon
    gets a MemoryError instead of dragging the whole PC down."""
    class Basic(ctypes.Structure):
        _fields_ = [("PerProcessUserTimeLimit", ctypes.c_longlong), ("PerJobUserTimeLimit", ctypes.c_longlong),
                    ("LimitFlags", wintypes.DWORD), ("MinimumWorkingSetSize", ctypes.c_size_t),
                    ("MaximumWorkingSetSize", ctypes.c_size_t), ("ActiveProcessLimit", wintypes.DWORD),
                    ("Affinity", ctypes.c_size_t), ("PriorityClass", wintypes.DWORD),
                    ("SchedulingClass", wintypes.DWORD)]

    class Extended(ctypes.Structure):
        _fields_ = [("Basic", Basic), ("Io", ctypes.c_ulonglong * 6), ("ProcessMemoryLimit", ctypes.c_size_t),
                    ("JobMemoryLimit", ctypes.c_size_t), ("PeakProcessMemoryUsed", ctypes.c_size_t),
                    ("PeakJobMemoryUsed", ctypes.c_size_t)]

    k32 = ctypes.WinDLL("kernel32", use_last_error=True)
    k32.GetCurrentProcess.restype = wintypes.HANDLE
    k32.CreateJobObjectW.restype = wintypes.HANDLE
    k32.CreateJobObjectW.argtypes = [ctypes.c_void_p, ctypes.c_wchar_p]
    k32.SetInformationJobObject.argtypes = [wintypes.HANDLE, ctypes.c_int, ctypes.c_void_p, wintypes.DWORD]
    k32.AssignProcessToJobObject.argtypes = [wintypes.HANDLE, wintypes.HANDLE]
    job = k32.CreateJobObjectW(None, None)
    info = Extended()
    info.Basic.LimitFlags = 0x100          # JOB_OBJECT_LIMIT_PROCESS_MEMORY
    info.ProcessMemoryLimit = int(gb * 1024**3)
    assert k32.SetInformationJobObject(job, 9, ctypes.byref(info), ctypes.sizeof(info)), ctypes.get_last_error()
    assert k32.AssignProcessToJobObject(job, k32.GetCurrentProcess()), ctypes.get_last_error()


def deflated_zeros(count, raw=False):
    """`count` zero bytes, deflated, without ever holding them all in memory."""
    squeeze = zlib.compressobj(9, zlib.DEFLATED, -15 if raw else 15)
    block = bytes(1 << 20)
    parts = []
    while count > 0:
        parts.append(squeeze.compress(block[:min(count, len(block))]))
        count -= len(block)
    return b"".join(parts) + squeeze.flush()


# -- PNG ----------------------------------------------------------------------

def png_chunk(tag, data):
    return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(data, zlib.crc32(tag)))


def png_file(width, height, chunks, pixels=None):
    """An ordinary 8-bit RGB PNG with extra chunks placed before the image data."""
    if pixels is None:
        pixels = np.zeros((height, width, 3), np.uint8)
    lines = b"".join(b"\0" + pixels[y].tobytes() for y in range(height))
    return (b"\x89PNG\r\n\x1a\n" + png_chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
            + b"".join(chunks) + png_chunk(b"IDAT", zlib.compress(lines)) + png_chunk(b"IEND", b""))


def png_slab_file(pixels, rows_per=128, version=1, icc=None, ppi=None):
    """The bytes of a PNG in the layout the app's own writers make, built by hand:
    one IDAT chunk per slab of rows, each ending on a byte boundary, a dfSL chunk
    with the slab height, and the zlib stream's checksum in a last IDAT of its own.

    version 1: every row filtered with "Sub" (what the Python writer makes).
    version 2: any filter, but a slab's first row never looks at the row above
               (what dfv_core.dll makes; here "Sub" on those rows and "Up" on the rest).
    """
    h, w = pixels.shape[:2]
    out = [b"\x89PNG\r\n\x1a\n", png_chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0))]
    out.append(png_chunk(b"iCCP", b"ICC Profile\0\0" + zlib.compress(icc, 9)) if icc else png_chunk(b"sRGB", b"\0"))
    if ppi:
        out.append(png_chunk(b"pHYs", struct.pack(">IIB", round(ppi / 0.0254), round(ppi / 0.0254), 1)))
    out.append(png_chunk(b"dfSL", struct.pack(">BI", version, rows_per)))
    adler, prefix = 1, b"\x78\x9c"
    for y0 in range(0, h, rows_per):
        flat = pixels[y0:y0 + rows_per].reshape(-1, w * 3)
        lines = np.empty((flat.shape[0], 1 + w * 3), np.uint8)
        lines[:, 0] = 1
        lines[:, 1:4] = flat[:, :3]
        np.subtract(flat[:, 3:], flat[:, :-3], out=lines[:, 4:])
        if version == 2 and flat.shape[0] > 1:
            lines[1:, 0] = 2
            np.subtract(flat[1:], flat[:-1], out=lines[1:, 1:])
        deflate = zlib.compressobj(6, zlib.DEFLATED, -15)
        data = deflate.compress(lines.tobytes())
        data += deflate.flush(zlib.Z_FINISH if y0 + rows_per >= h else zlib.Z_FULL_FLUSH)
        adler = zlib.adler32(lines.tobytes(), adler)
        out.append(png_chunk(b"IDAT", prefix + data))
        prefix = b""
    return b"".join(out + [png_chunk(b"IDAT", struct.pack(">I", adler)), png_chunk(b"IEND", b"")])


# -- FITS ---------------------------------------------------------------------

def fits_header(cards):
    text = "".join(f"{key:<8}= {('T' if value is True else value)!s:>20}".ljust(80) for key, value in cards)
    text += "END".ljust(80)
    return (text + " " * (-len(text) % 2880)).encode("ascii")


def write_fits(path, data, extra=()):
    """data: (planes, h, w) or (h, w) array in FITS row order (the first row is the bottom one)."""
    bitpix = {"u1": 8, "i2": 16, "i4": 32, "i8": 64, "f4": -32, "f8": -64}[data.dtype.str[1:]]
    cards = [("SIMPLE", True), ("BITPIX", bitpix), ("NAXIS", data.ndim)]
    cards += [(f"NAXIS{i + 1}", n) for i, n in enumerate(data.shape[::-1])]
    raw = data.astype(data.dtype.newbyteorder(">")).tobytes()
    with open(path, "wb") as fh:
        fh.write(fits_header(cards + list(extra)))
        fh.write(raw)
        fh.write(b"\0" * (-len(raw) % 2880))


def write_fits_tiles(path, data, method="RICE_1", tile=None, scale=None, extra=()):
    """A tile-compressed FITS image (what fpack and astropy's CompImageHDU write),
    built by hand from the FITS standard: an empty primary header, then a table
    in which each row points at one packed tile.

    data: (h, w) or (planes, h, w), FITS row order. Whole numbers are packed as
    they are. Floats need `scale`: each tile is stored as whole numbers of
    round((value - tile minimum) / scale), with its ZSCALE and ZZERO in the row.
    tile: (columns, rows) of a tile; the default is one image row a tile.
    """
    import math
    import zlib as _zlib

    import imagecodecs
    bitpix = {"u1": 8, "i2": 16, "i4": 32, "f4": -32, "f8": -64}[data.dtype.str[1:]]
    dims = list(data.shape[::-1])
    tile = list(tile or (dims[0], 1)) + [1] * (len(dims) - 2)
    grid = [-(-d // t) for d, t in zip(dims, tile)]
    quantised = data.dtype.kind == "f" and scale is not None
    bytepix = 4 if quantised else data.dtype.itemsize
    rows, heap = [], b""
    for n in range(math.prod(grid)):
        region, rest = [], n
        for d, t, g in zip(dims, tile, grid):
            region.insert(0, slice(rest % g * t, min(d, (rest % g + 1) * t)))
            rest //= g
        values = np.ascontiguousarray(data[tuple(region)]).ravel()
        zero = 0.0
        if quantised:
            values = values.astype(np.float64)         # float32 can't hold the "no value" mark exactly
            zero = float(np.nanmin(values))
            whole = np.round((values - zero) / scale)
            values = np.where(np.isnan(values), -2147483647, whole).astype(np.int32)
        if method == "RICE_1":
            packed = imagecodecs.rcomp_encode(values.astype(f"i{bytepix}"), nblock=32)
        else:
            raw = values.astype(values.dtype.newbyteorder(">")).tobytes()
            if method == "GZIP_2":      # every first byte, then every second ...
                raw = np.frombuffer(raw, np.uint8).reshape(-1, values.dtype.itemsize).T.tobytes()
            packed = _zlib.compress(raw)
        row = struct.pack(">ii", len(packed), len(heap))
        if quantised:
            row += struct.pack(">dd", scale, zero)
        rows.append(row)
        heap += packed
    cards = [("XTENSION", "'BINTABLE'"), ("BITPIX", 8), ("NAXIS", 2), ("NAXIS1", len(rows[0])),
             ("NAXIS2", len(rows)), ("PCOUNT", len(heap)), ("GCOUNT", 1), ("TFIELDS", 3 if quantised else 1),
             ("TTYPE1", "'COMPRESSED_DATA'"), ("TFORM1", "'1PB(%d)'" % len(heap))]
    if quantised:
        cards += [("TTYPE2", "'ZSCALE'"), ("TFORM2", "'1D'"), ("TTYPE3", "'ZZERO'"), ("TFORM3", "'1D'"),
                  ("ZBLANK", -2147483647)]
    cards += [("ZIMAGE", True), ("ZCMPTYPE", f"'{method}'"), ("ZBITPIX", bitpix), ("ZNAXIS", len(dims))]
    cards += [(f"ZNAXIS{i + 1}", d) for i, d in enumerate(dims)] + [(f"ZTILE{i + 1}", t) for i, t in enumerate(tile)]
    if method == "RICE_1":
        cards += [("ZNAME1", "'BLOCKSIZE'"), ("ZVAL1", 32), ("ZNAME2", "'BYTEPIX'"), ("ZVAL2", bytepix)]
    body = b"".join(rows) + heap
    with open(path, "wb") as fh:
        fh.write(fits_header([("SIMPLE", True), ("BITPIX", 8), ("NAXIS", 0), ("EXTEND", True)]))
        fh.write(fits_header(cards + list(extra)))
        fh.write(body + b"\0" * (-len(body) % 2880))


def star_field(h, w, seed=4, sky=200.0, noise=20.0, peak=60000.0):
    """A linear astronomy frame in counts: a dim noisy sky, a faint glow in the
    middle, a few dozen stars up to `peak`. Returns float64 (h, w)."""
    rng = np.random.default_rng(seed)
    yy, xx = np.mgrid[:h, :w]
    frame = sky + rng.normal(0, noise, (h, w))
    frame += 2.5 * noise * np.exp(-(((xx - w / 2) / (w / 6)) ** 2 + ((yy - h / 2) / (h / 6)) ** 2))
    for _ in range(40):
        cy, cx, top = rng.uniform(0, h), rng.uniform(0, w), np.exp(rng.uniform(np.log(4 * noise), np.log(peak)))
        frame += top * np.exp(-((yy - cy) ** 2 + (xx - cx) ** 2) / 4.0)
    return np.clip(frame, 0, peak)


# -- ICC profiles (version 2, matrix/curve), built by hand ---------------------

def _s15(v):
    return struct.pack(">i", int(round(v * 65536)))


def _xyz(x, y, z):
    return b"XYZ \0\0\0\0" + _s15(x) + _s15(y) + _s15(z)


def _curve(gamma):
    if gamma == 1:
        return b"curv\0\0\0\0" + struct.pack(">I", 0)
    return b"curv\0\0\0\0" + struct.pack(">IH", 1, int(round(gamma * 256))) + b"\0\0"


def _desc(name):
    text = name.encode("ascii") + b"\0"
    return b"desc\0\0\0\0" + struct.pack(">I", len(text)) + text + b"\0" * (4 + 4 + 2 + 1 + 67)


def _profile(space, tags):
    table, body, offset = b"", b"", 128 + 4 + 12 * len(tags)
    for sig, data in tags:
        data += b"\0" * (-len(data) % 4)
        table += sig + struct.pack(">II", offset + len(body), len(data))
        body += data
    size = 128 + 4 + len(table) + len(body)
    head = struct.pack(">I4sI4s4s4s", size, b"lcms", 0x02100000, b"mntr", space, b"XYZ ")
    head += struct.pack(">6H", 2024, 1, 1, 0, 0, 0) + b"acsp" + b"MSFT" + b"\0" * 20
    head += struct.pack(">I", 0) + _s15(0.9642) + _s15(1.0) + _s15(0.8249) + b"lcms" + b"\0" * 44
    assert len(head) == 128
    return head + struct.pack(">I", len(tags)) + table + body


PRIMARIES = {   # colourants adapted to D50, as ICC profiles store them
    "srgb": ((0.4361, 0.2225, 0.0139), (0.3851, 0.7169, 0.0971), (0.1431, 0.0606, 0.7141)),
    "adobe": ((0.6097, 0.3111, 0.0195), (0.2053, 0.6257, 0.0609), (0.1492, 0.0632, 0.7446)),
    "prophoto": ((0.7977, 0.2880, 0.0), (0.1352, 0.7119, 0.0), (0.0313, 0.0001, 0.8249)),
    "p3": ((0.51512, 0.24120, -0.00105), (0.29198, 0.69225, 0.04189), (0.15710, 0.06657, 0.78407)),
}


def rgb_profile(name, primaries, gamma):
    r, g, b = PRIMARIES[primaries]
    return _profile(b"RGB ", [(b"desc", _desc(name)), (b"cprt", b"text\0\0\0\0test\0"),
                              (b"wtpt", _xyz(0.9642, 1.0, 0.8249)),
                              (b"rXYZ", _xyz(*r)), (b"gXYZ", _xyz(*g)), (b"bXYZ", _xyz(*b)),
                              (b"rTRC", _curve(gamma)), (b"gTRC", _curve(gamma)), (b"bTRC", _curve(gamma))])


def grey_profile(name, gamma):
    return _profile(b"GRAY", [(b"desc", _desc(name)), (b"cprt", b"text\0\0\0\0test\0"),
                              (b"wtpt", _xyz(0.9642, 1.0, 0.8249)), (b"kTRC", _curve(gamma))])


def table_profile(name, perceptual, colorimetric=None, grid=17):
    """An RGB profile made of tables instead of primaries and a curve (ICC lut8,
    into Lab), as scanner and printer-proofing profiles are. Its perceptual
    table (A2B0) is filled with what the profile `perceptual` makes of each
    colour; `colorimetric`, when given, fills a different table for exact
    colour matching (A2B1), which is the one LittleCMS and a save use."""
    import io
    from PIL import Image, ImageCms

    def table(icc):
        steps = np.linspace(0, 255, grid).round().astype(np.uint8)
        colours = np.ascontiguousarray(np.stack(np.meshgrid(steps, steps, steps, indexing="ij"), -1).reshape(1, -1, 3))
        to_lab = ImageCms.buildTransform(ImageCms.ImageCmsProfile(io.BytesIO(icc)), ImageCms.createProfile("LAB"),
                                         "RGB", "LAB", ImageCms.Intent.RELATIVE_COLORIMETRIC)
        lab = np.asarray(ImageCms.applyTransform(Image.fromarray(colours), to_lab))
        # Pillow's Lab bytes are L, then a and b as signed numbers; the profile wants a and b + 128.
        lab = np.stack([lab[..., 0], (lab[..., 1].astype(np.int8).astype(np.int16) + 128).astype(np.uint8),
                        (lab[..., 2].astype(np.int8).astype(np.int16) + 128).astype(np.uint8)], -1)
        ramp = bytes(range(256)) * 3
        unit = b"".join(struct.pack(">i", v * 65536) for v in (1, 0, 0, 0, 1, 0, 0, 0, 1))
        return b"mft1\0\0\0\0" + bytes([3, 3, grid, 0]) + unit + ramp + lab.tobytes() + ramp

    tags = [(b"desc", _desc(name)), (b"cprt", b"text\0\0\0\0test\0"), (b"wtpt", _xyz(0.9642, 1.0, 0.8249)),
            (b"A2B0", table(perceptual))]
    if colorimetric is not None:
        tags.append((b"A2B1", table(colorimetric)))
    blob = bytearray(_profile(b"RGB ", tags))
    blob[20:24] = b"Lab "       # what the tables lead to
    return bytes(blob)


def to_srgb(icc, pixel, mode="RGB"):
    """What LittleCMS (through Pillow) makes of one pixel in the given profile."""
    import io
    from PIL import Image, ImageCms
    transform = ImageCms.buildTransform(ImageCms.ImageCmsProfile(io.BytesIO(icc)),
                                        ImageCms.createProfile("sRGB"), mode, "RGB",
                                        ImageCms.Intent.RELATIVE_COLORIMETRIC)
    one = Image.new(mode, (1, 1), pixel if mode == "L" else tuple(pixel))
    return np.asarray(ImageCms.applyTransform(one, transform))[0, 0].astype(int)
